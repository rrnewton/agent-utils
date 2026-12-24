//! Recovery is a recorded launch followed by two pinned directory publications.
//! A durable journal reserves both generations until the old presentation is closed.

use super::*;

#[path = "revive/coordination.rs"]
mod coordination;
use coordination::{
    debt_recheck, judge_exit, read_revive_debt, remove_revive_debt, replace_severs,
    rerun_departure, revive_debts, token_place, write_revive_debt, DebtRecheck, ExitFacts,
    ExitJudgement, JournalActive, NextRound, RerunDeparture, ReviveDebt, RoundForm, RoundLoop,
    RoundOutcome, TokenPlace,
};

const SCHEMA: &str = "agentctl-revive/v1";

#[cfg(test)]
thread_local! {
    static FAILURE_POINT: Cell<Option<&'static str>> = const { Cell::new(None) };
    /// The Claude Code configuration directories a test pretends exist.
    pub(super) static CLAUDE_CONFIG_ROOTS: std::cell::RefCell<Option<Vec<PathBuf>>> =
        const { std::cell::RefCell::new(None) };
    /// The files a test pretends an agent's processes hold open.
    pub(super) static HELD_FILES: std::cell::RefCell<Option<Vec<PathBuf>>> =
        const { std::cell::RefCell::new(None) };
    /// The Muse data root a test pretends the runtime writes under (#948).
    pub(super) static MUSE_STORE_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    /// The Codex sessions directory a test pretends the runtime writes under (#2731).
    pub(super) static CODEX_SESSIONS_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

/// Where a record says why its native conversation is unknown (#916 muse-native-session-id).
pub(super) const NATIVE_SESSION_UNKNOWN: &str = "native_session_unknown";

/// Pretend the files an agent's processes hold open (#2731 stop-capture tests).
#[cfg(test)]
pub(super) fn pretend_held_files(files: Option<Vec<PathBuf>>) {
    HELD_FILES.with(|cell| *cell.borrow_mut() = files);
}

/// Pretend the Codex sessions directory (#2731 back-fill tests).
#[cfg(test)]
pub(super) fn pretend_codex_sessions_root(root: Option<PathBuf>) {
    CODEX_SESSIONS_ROOT.with(|cell| *cell.borrow_mut() = root);
}

/// The files the pinned process of `record`, and its descendants, hold open: none when the
/// record pins no process or the process is no longer the one pinned.
fn held_files(record: &AgentRecord) -> Vec<PathBuf> {
    // Tests never read the host's own processes: only what a test pretends.
    #[cfg(test)]
    return {
        let _ = record;
        HELD_FILES
            .with(|files| files.borrow().clone())
            .unwrap_or_default()
    };
    #[cfg(not(test))]
    {
        let Some(identity) = record
            .harness_anchor()
            .or(record.custom_process_identity.as_ref())
        else {
            return Vec::new();
        };
        let same = || {
            crate::client::live_custom_process(identity.pid)
                .is_ok_and(|observed| observed.identity == *identity)
        };
        let Ok(pid) = u32::try_from(identity.pid) else {
            return Vec::new();
        };
        if !same() {
            return Vec::new();
        }
        let files = crate::harness::transcript::Hints {
            session: None,
            cwd: None,
            home: None,
            pid: Some(pid),
            proc: Some(&crate::work_state::LinuxProc),
        }
        .open_files();
        // A pid reused while the descriptors were read would name another program's files.
        if same() {
            files
        } else {
            Vec::new()
        }
    }
}

/// The Muse data root (`<data>/muse`): tests pretend one, production uses
/// `$XDG_DATA_HOME/muse` or `~/.local/share/muse`.
fn muse_store_root() -> Option<PathBuf> {
    #[cfg(test)]
    return MUSE_STORE_ROOT.with(|root| root.borrow().clone());
    #[cfg(not(test))]
    {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| crate::harness::home().map(|home| home.join(".local/share")))?;
        Some(data.join("muse"))
    }
}

/// The pids that may be the record's runtime: the pinned process and, outside
/// tests, its descendants. A Muse runtime need not sit under the pinned
/// process in the fd walk, so capture also asks the store about these pids.
fn record_runtime_pids(record: &AgentRecord) -> Vec<u64> {
    let Some(identity) = record
        .harness_anchor()
        .or(record.custom_process_identity.as_ref())
    else {
        return Vec::new();
    };
    #[cfg(test)]
    return vec![identity.pid];
    #[cfg(not(test))]
    {
        let processes = crate::work_state::ProcView::processes(&crate::work_state::LinuxProc);
        let mut pids = vec![identity.pid];
        let mut index = 0;
        while index < pids.len() {
            let parent = pids[index];
            pids.extend(
                processes
                    .iter()
                    .filter(|row| u64::from(row.ppid) == parent && u64::from(row.pid) != parent)
                    .map(|row| u64::from(row.pid)),
            );
            index += 1;
        }
        pids
    }
}

/// Whether `pid` is still the runtime process it was recorded as
/// (#1934 D1): the pinned pid must match its full recorded identity
/// (pid plus start time, so a reused pid never qualifies), and any
/// other runtime pid must still be a Muse runtime executable. A lock
/// or store report naming a bare pid is never trusted on the number
/// alone, because most locks on a busy host name dead pids whose
/// numbers a reboot can hand to another program.
fn verified_runtime_pid(record: &AgentRecord, pid: u64) -> bool {
    let member = record_runtime_pids(record).contains(&pid);
    #[cfg(test)]
    {
        member
    }
    #[cfg(not(test))]
    {
        if !member {
            return false;
        }
        let Some(pinned) = record
            .harness_anchor()
            .or(record.custom_process_identity.as_ref())
        else {
            return false;
        };
        let Ok(observed) = crate::client::live_custom_process(pid) else {
            return false;
        };
        if pid == pinned.pid {
            return observed.identity == *pinned;
        }
        std::fs::read_link(format!("/proc/{pid}/exe")).is_ok_and(|path| {
            path.file_name()
                .is_some_and(|name| name == "muse" || name == "muse.real")
        })
    }
}

/// A process's real start time (#1945): field 22 (starttime, in clock
/// ticks) of `/proc/<pid>/stat` plus `btime` from `/proc/stat`, the same
/// derivation the ownership code uses for start ticks. The `/proc/<pid>`
/// directory's mtime is NOT this: the kernel stamps it when the proc
/// entry is first instantiated, which can be long after the process
/// started, so a lock Muse wrote at startup would look older than its
/// own process.
fn process_start_time(pid: u64) -> Option<std::time::SystemTime> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let close = stat.rfind(')')?;
    let fields: Vec<&str> = stat[close + 2..].split_whitespace().collect();
    let ticks: u64 = fields.get(19)?.parse().ok()?;
    let btime: u64 = fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // USER_HZ is 100 on the mainstream Linux architectures; the
    // freshness comparison carries a tolerance that absorbs it.
    const TICKS_PER_SECOND: u64 = 100;
    Some(
        std::time::SystemTime::UNIX_EPOCH
            + std::time::Duration::from_secs(btime + ticks / TICKS_PER_SECOND)
            + std::time::Duration::from_millis(
                (ticks % TICKS_PER_SECOND) * 1000 / TICKS_PER_SECOND,
            ),
    )
}

/// When the runtime process `pid` started, as far as this lane can prove
/// it (#1945): its real start time (above). A session lock older than
/// that cannot belong to this process, however well its pid line matches
/// after a pid reuse.
fn runtime_start_time(record: &AgentRecord, pid: u64) -> Option<std::time::SystemTime> {
    #[cfg(not(test))]
    {
        let _ = record;
        process_start_time(pid)
    }
    #[cfg(test)]
    {
        let pinned = record
            .harness_anchor()
            .or(record.custom_process_identity.as_ref())?;
        let _ = pid;
        Some(
            std::time::SystemTime::UNIX_EPOCH
                + std::time::Duration::from_secs(pinned.starttime_ticks / 100),
        )
    }
}

/// Sessions the Muse runtime names for itself under `root` (#948): the
/// runtime session json whose `process_generation_hint` is one of the
/// record's verified runtime pids, and any dated `.session.lock` whose
/// content names one. Neither needs the fd walk that misses a runtime
/// outside the pinned process's descendants.
fn muse_sessions_for_runtime(root: &Path, record: &AgentRecord) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for pid in record_runtime_pids(record) {
        if verified_runtime_pid(record, pid) {
            for id in muse_sessions_for_pid(root, record, pid) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

fn muse_sessions_for_pid(root: &Path, record: &AgentRecord, pid: u64) -> Vec<String> {
    let started = runtime_start_time(record, pid);
    let mut ids: Vec<String> = Vec::new();
    let hint = format!("pid={pid}");
    if let Ok(entries) = fs::read_dir(root.join("runtime/muse/sessions")) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_none_or(|ext| ext != "json") {
                continue;
            }
            let Ok(value) = fs::read_to_string(&path)
                .map_err(|_| ())
                .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| ()))
            else {
                continue;
            };
            if value["process_generation_hint"].as_str() == Some(hint.as_str()) {
                if let Some(id) = value["session_id"].as_str() {
                    if !ids.iter().any(|seen| seen == id) {
                        ids.push(id.to_owned());
                    }
                }
            }
        }
    }
    let sessions = root.join("sessions");
    if let Ok(years) = fs::read_dir(&sessions) {
        for year in years.flatten() {
            for month in fs::read_dir(year.path()).into_iter().flatten().flatten() {
                for day in fs::read_dir(month.path()).into_iter().flatten().flatten() {
                    for session in fs::read_dir(day.path()).into_iter().flatten().flatten() {
                        let lock = session.path().join(".session.lock");
                        let Ok(text) = fs::read_to_string(&lock) else {
                            continue;
                        };
                        let names_pid = lock_names_this_host(&text)
                            && text.lines().any(|line| line.trim() == hint);
                        // A lock older than the runtime process itself
                        // names a previous owner of the reused pid
                        // (#1945): never attribute it. Unknown freshness
                        // fails closed the same way.
                        let fresh = started.is_some_and(|start| {
                            fs::metadata(&lock)
                                .and_then(|metadata| metadata.modified())
                                .is_ok_and(|modified| {
                                    modified + std::time::Duration::from_secs(2) >= start
                                })
                        });
                        if names_pid && fresh {
                            if let Some(id) = session.file_name().to_str() {
                                if !ids.iter().any(|seen| seen == id) {
                                    ids.push(id.to_owned());
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    ids
}

/// Record the native conversation a just-started or just-adopted agent holds open, when the
/// record names none (#916 muse-native-session-id). Muse and Codex name their conversation by
/// the session files their runtime holds (Claude Code's is assigned at launch). One held
/// session is recorded as observed; several are never guessed between: the record keeps no
/// id and says why under [`NATIVE_SESSION_UNKNOWN`]. Returns what to tell the operator then.
/// The host names a session lock may carry to be this host's (#2013):
/// the full local host name or its short label. A lock carrying a
/// DIFFERENT host's name is a copied lock (dotsync mirrors session
/// directories between hosts) and attributes nothing, however well
/// its pid line matches a local process. A lock with no host line
/// was written before the field existed and keeps the pid-only attribution.
fn expected_lock_hosts() -> Vec<String> {
    #[cfg(test)]
    {
        // Fixtures write the loopback name, as the fake locks always have.
        vec!["localhost".to_owned()]
    }
    #[cfg(not(test))]
    {
        let mut names = Vec::new();
        if let Some(host) = crate::subagents::local_hostname() {
            names.push(host.clone());
            if let Some(short) = host.split('.').next() {
                if short != host {
                    names.push(short.to_owned());
                }
            }
        }
        names
    }
}

/// Whether the lock text may attribute a session on this host: a
/// `host=` line, when present, must name this host. A lock with no
/// host line at all was written before the field existed (about a third of the live
/// locks on a real host) and falls back to the pid evidence alone,
/// exactly as before #2013 - refusing those would break attribution
/// for every lane whose lock was written before the field existed.
fn lock_names_this_host(text: &str) -> bool {
    let hosts = expected_lock_hosts();
    if hosts.is_empty() {
        return false;
    }
    let mut present = false;
    for line in text.lines() {
        if let Some(host) = line.trim().strip_prefix("host=") {
            present = true;
            if hosts.iter().any(|name| name == host.trim()) {
                return true;
            }
        }
    }
    !present
}

/// The Muse sessions attributable to this lane from the files its
/// runtime holds open (#1934 D1): a held path counts only inside the
/// store's own sessions tree, and a held `.session.lock` counts only
/// when the pid it names is one of this lane's runtime pids — a Muse
/// process transiently holds other lanes' locks, so an unattributed
/// lock is another lane's session, never this one's. A held journal or
/// session directory is the runtime's own working session.
fn muse_held_ids(record: &AgentRecord, held: &[PathBuf]) -> Vec<String> {
    let pids = record_runtime_pids(record);
    let root = muse_store_root();
    let mut ids: Vec<String> = Vec::new();
    for path in held {
        let Some(id) = crate::harness::muse::held_session_id(path) else {
            continue;
        };
        if let Some(root) = root.as_ref() {
            if !path.starts_with(root.join("sessions")) {
                continue;
            }
        }
        // Every held form attributes by the session's own lock, not
        // by the open fd: a Muse process keeps other lanes' lock
        // files (and can hold their journals) open, while the held
        // kernel lock and its pid= line name only its own lane
        // (kernel-lock evidence, 2026-11-20). The lock in the held path's own
        // session directory, or the nearest ancestor's, must name one
        // of this lane's runtime pids.
        let lock = if path.file_name().is_some_and(|name| name == ".session.lock") {
            Some(path.clone())
        } else {
            path.ancestors()
                .map(|ancestor| ancestor.join(".session.lock"))
                .find(|candidate| candidate.is_file())
        };
        let Some(lock) = lock else { continue };
        let Ok(text) = fs::read_to_string(&lock) else {
            continue;
        };
        let names_own = lock_names_this_host(&text)
            && text.lines().any(|line| {
                line.trim()
                    .strip_prefix("pid=")
                    .and_then(|pid| pid.trim().parse::<u64>().ok())
                    .is_some_and(|pid| pids.contains(&pid))
            });
        if !names_own {
            continue;
        }
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    ids
}

pub(super) fn capture_held_session(record: &mut AgentRecord) -> Option<String> {
    // A runtime opens its session within a second or so of starting; a just-started one is
    // given a few seconds to (tests pretend, so they never wait).
    capture_held_session_tries(record, if cfg!(test) { 1 } else { 6 })
}

/// One immediate held-file look, with no waiting (#2731 stop-time capture): the harness
/// has had its whole life to open its session, so a stop never sleeps for one.
pub(super) fn capture_held_session_immediate(record: &mut AgentRecord) -> Option<String> {
    capture_held_session_tries(record, 1)
}

fn capture_held_session_tries(record: &mut AgentRecord, tries: usize) -> Option<String> {
    if record.native_session.is_some()
        || !matches!(record.harness.as_str(), "muse" | "codex" | "agy" | "pi")
    {
        return None;
    }
    let adapter = crate::harness::adapter(&record.harness)?;
    let mut ids = Vec::new();
    for attempt in 0..tries {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        if record.harness == "muse" {
            // Muse's own report for this lane's verified runtime pids
            // is preferred (#1934 D1): it names the session itself, so
            // a peer lock the fd walk happens to hold can never win.
            // Only with no report do held files attribute a session.
            let reported = muse_store_root()
                .map(|root| muse_sessions_for_runtime(&root, record))
                .unwrap_or_default();
            ids = if reported.is_empty() {
                muse_held_ids(record, &held_files(record))
            } else {
                reported
            };
        } else {
            ids = adapter.held_sessions(&held_files(record));
        }
        ids.retain(|id| valid_metadata_text(id));
        if !ids.is_empty() {
            break;
        }
    }
    match ids.as_slice() {
        [] => None,
        [id] => {
            // #2731: fill the top level and a still-null launch spec,
            // but never the observed pair. That pair is the pane's
            // routing anchor, and a held file does not prove the pane
            // reports this session; pinning it here breaks a live
            // start whose pane reports none. Stop capture fills the
            // pair only as the record is archived.
            let native = NativeSession::new(&record.harness, id, "observed");
            // Every recorded selector binds (#1603
            // agentctl-orphaned-harness), and `valid_for` counts only
            // the flat fields: a held session contradicting a goal pin
            // or the launch spec's session is recorded no more than
            // one contradicting those.
            if native.valid_for(record) && record.differing_session_selectors(id).is_empty() {
                record.native_session = Some(native);
                record.extra.remove(NATIVE_SESSION_UNKNOWN);
                record.sync_launch_spec_native_session();
            }
            None
        }
        _ => {
            let reason = format!(
                "its processes hold {} {} sessions ({}), and agentctl does not guess which one is its own",
                ids.len(),
                record.harness,
                ids.join(", ")
            );
            record.extra.insert(
                NATIVE_SESSION_UNKNOWN.to_owned(),
                json!({"reason": reason, "candidates": ids}),
            );
            Some(format!(
                "native conversation of {} is unknown: {reason}; name it with `agentctl bind-session {} <id>`",
                record.name, record.name
            ))
        }
    }
}

/// Where Claude Code may keep transcripts: `$CLAUDE_CONFIG_DIR`, then `~/.claude`.
fn claude_config_roots() -> Vec<PathBuf> {
    // Tests never read the host's own configuration: only what a test pretends.
    #[cfg(test)]
    return CLAUDE_CONFIG_ROOTS
        .with(|roots| roots.borrow().clone())
        .unwrap_or_default();
    #[cfg(not(test))]
    crate::harness::claude::config_roots()
}

/// Whether Claude already trusts `cwd`, from its own config. Exact
/// cwd or its git root; doubt is untrusted, because the dialog would
/// strand a switched pane with nobody to answer it.
fn claude_workspace_trusted(cwd: &str) -> bool {
    let mut candidates = vec![cwd.to_owned()];
    if let Ok(out) = std::process::Command::new("git")
        .args(["-C", cwd, "rev-parse", "--show-toplevel"])
        .output()
    {
        if out.status.success() {
            candidates.push(String::from_utf8_lossy(&out.stdout).trim().to_owned());
        }
    }
    for root in claude_config_roots() {
        for file in [
            root.join(".claude.json"),
            root.parent()
                .map(|p| p.join(".claude.json"))
                .unwrap_or_default(),
        ] {
            let Some(doc) = fs::read(&file)
                .ok()
                .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            else {
                continue;
            };
            if candidates
                .iter()
                .any(|c| doc["projects"][c]["hasTrustDialogAccepted"] == true)
            {
                return true;
            }
        }
    }
    false
}

/// Whether a Claude Code transcript of `session` begun in `cwd` exists under any of `roots`:
/// `Some(true)` found, `Some(false)` missing from every root that has a `projects` directory,
/// `None` when no root has one (nowhere to look, so no verdict).
pub(super) fn claude_transcript_verdict(
    roots: &[PathBuf],
    cwd: &str,
    session: &str,
) -> Option<bool> {
    let encoded: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let mut looked = false;
    for root in roots {
        let projects = root.join("projects");
        if !projects.is_dir() {
            continue;
        }
        looked = true;
        if projects
            .join(&encoded)
            .join(format!("{session}.jsonl"))
            .is_file()
            || crate::inbox::watch::transcript_of_session(&projects, session).is_some()
        {
            return Some(true);
        }
    }
    looked.then_some(false)
}

/// At most this many newest store files one *manifest* candidate scan
/// reads. The stores hold every session the host has ever run, so an
/// unbounded evidence scan is minutes of I/O for the newest few. Revive
/// discovery is never capped this way: it walks the whole store (heads
/// only) until its first match — or second, to prove ambiguity.
const MAX_MANIFEST_CANDIDATE_FILES_SCANNED: usize = 512;

/// The most store-head bytes candidate evidence reads from one file.
const SESSION_HEAD_BYTES: u64 = 64 * 1024;

/// Read only the bounded head of a regular file. A FIFO or other special
/// file named like a session journal is refused without opening it, so a
/// candidate scan can never block on one.
fn read_head(path: &Path) -> Option<String> {
    use std::io::Read;
    let metadata = fs::symlink_metadata(path).ok()?;
    let regular = if metadata.file_type().is_symlink() {
        fs::metadata(path).is_ok_and(|target| target.is_file())
    } else {
        metadata.is_file()
    };
    if !regular {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(SESSION_HEAD_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The comparison key for a working directory: canonical when it exists,
/// lexical without a trailing slash when it does not (a slot can be
/// unmounted at manifest time).
fn cwd_key(cwd: &str) -> String {
    if let Ok(canonical) = fs::canonicalize(cwd) {
        return canonical.display().to_string();
    }
    let trimmed = cwd.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// The first structured cwd a journal head names (`cwd` or
/// `workspace_root`, nested `record_json` frames included).
fn first_cwd(head: &str) -> Option<String> {
    fn search(value: &Value) -> Option<String> {
        match value {
            Value::Object(map) => {
                for key in ["cwd", "workspace_root"] {
                    if let Some(found) = map
                        .get(key)
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                    {
                        return Some(found.to_owned());
                    }
                }
                for (key, item) in map {
                    if key == "record_json" {
                        if let Some(found) = item
                            .as_str()
                            .and_then(|text| serde_json::from_str::<Value>(text).ok())
                            .and_then(|inner| search(&inner))
                        {
                            return Some(found);
                        }
                    }
                    if let Some(found) = search(item) {
                        return Some(found);
                    }
                }
                None
            }
            Value::Array(items) => items.iter().find_map(search),
            _ => None,
        }
    }
    head.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|value| search(&value))
}

/// Prompt evidence safe to print: controls and bidi override/isolate
/// marks stripped, whitespace flattened, at most 120 chars.
fn sanitized_prompt(text: &str) -> Option<String> {
    let cleaned: String = text
        .chars()
        .filter(|ch| {
            !matches!(ch, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                && (ch.is_whitespace() || !ch.is_control())
        })
        .collect();
    let flat: String = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    (!flat.is_empty()).then(|| flat.chars().take(120).collect())
}

/// The first real user prompt in a Claude transcript head: only
/// `type == "user"` records with a user message count, meta records and
/// tag-wrapped system/command content never do.
fn claude_first_prompt(head: &str) -> Option<String> {
    fn prompt_text(text: &str) -> Option<String> {
        if text.trim_start().starts_with('<') {
            return None;
        }
        sanitized_prompt(text)
    }
    for line in head.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value["type"] != "user" || value["isMeta"] == json!(true) {
            continue;
        }
        let message = &value["message"];
        if message["role"] != "user" {
            continue;
        }
        match &message["content"] {
            Value::String(text) => {
                if let Some(found) = prompt_text(text) {
                    return Some(found);
                }
            }
            Value::Array(blocks) => {
                for block in blocks {
                    if block["type"] != "text" {
                        continue;
                    }
                    if let Some(found) = block["text"].as_str().and_then(prompt_text) {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

/// One Claude transcript as a candidate when its structured cwd names
/// the record's cwd (canonicalized); a substring mention anywhere in the
/// head is never a match.
fn claude_candidate(
    transcript: crate::harness::claude::ProjectTranscript,
    record_key: &str,
) -> Option<SessionCandidate> {
    let head = read_head(&transcript.path)?;
    let cwd = first_cwd(&head)?;
    (cwd_key(&cwd) == record_key).then(|| SessionCandidate {
        id: transcript.session,
        cwd,
        last_activity: Some(transcript.modified),
        started_at: head_timestamp(&head).or_else(|| file_birth(&transcript.path)),
        first_prompt: claude_first_prompt(&head),
    })
}

/// The Claude sessions under `roots` naming the record's cwd, newest
/// first, scanning at most [`MAX_MANIFEST_CANDIDATE_FILES_SCANNED`] transcripts:
/// the report-only enumeration behind the manifest's candidates.
fn claude_candidates_in(roots: &[PathBuf], record: &AgentRecord) -> Vec<SessionCandidate> {
    claude_candidates_limited(roots, record, MAX_MANIFEST_CANDIDATE_FILES_SCANNED)
}

fn claude_candidates_limited(
    roots: &[PathBuf],
    record: &AgentRecord,
    max_files: usize,
) -> Vec<SessionCandidate> {
    if record.harness != "claude" {
        return Vec::new();
    }
    let record_key = cwd_key(&record.cwd);
    crate::harness::claude::project_transcripts(roots, Path::new(&record.cwd), &valid_metadata_text)
        .into_iter()
        .take(max_files)
        .filter_map(|transcript| claude_candidate(transcript, &record_key))
        .collect()
}

/// Discover a Claude session for `record` from transcripts on disk (#741 restore-native-sessions):
/// `<session>.jsonl` files in the encoded project directory for the record's cwd whose
/// structured cwd matches. Exactly one match is a discovery; several are
/// `Many` and never guessed between (#2124: the newest transcript in a
/// shared cwd is as likely a neighbour seat's as this record's).
pub(super) fn discover_claude_session(roots: &[PathBuf], record: &AgentRecord) -> SessionDiscovery {
    if record.harness != "claude" {
        return SessionDiscovery::None;
    }
    let record_key = cwd_key(&record.cwd);
    let mut candidates: Vec<SessionCandidate> = Vec::new();
    for transcript in crate::harness::claude::project_transcripts(
        roots,
        Path::new(&record.cwd),
        &valid_metadata_text,
    ) {
        let Some(candidate) = claude_candidate(transcript, &record_key) else {
            continue;
        };
        if candidates.iter().any(|seen| seen.id == candidate.id) {
            continue;
        }
        candidates.push(candidate);
        if candidates.len() >= 2 {
            break;
        }
    }
    match candidates.as_slice() {
        [] => SessionDiscovery::None,
        [only] => SessionDiscovery::One(NativeSession::new("claude", &only.id, "observed")),
        _ => SessionDiscovery::Many(candidates),
    }
}

/// The Codex sessions directory: `$CODEX_HOME/sessions`, else `~/.codex/sessions`.
/// Tests use only the root they pretend, never the host's own Codex home.
fn codex_sessions_dir() -> Option<PathBuf> {
    #[cfg(test)]
    return CODEX_SESSIONS_ROOT.with(|root| root.borrow().clone());
    #[cfg(not(test))]
    {
        let home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| crate::harness::home().map(|h| h.join(".codex")))?;
        Some(home.join("sessions"))
    }
}

/// Discover a Codex session for `record` (#741): `rollout-*-<thread>.jsonl` under
/// `$CODEX_HOME/sessions` (default `~/.codex/sessions`) whose head names the record's cwd.
/// Several matches are `Many`, never the newest (#2124).
pub(super) fn discover_codex_session(record: &AgentRecord) -> SessionDiscovery {
    if record.harness != "codex" {
        return SessionDiscovery::None;
    }
    let Some(sessions) = codex_sessions_dir() else {
        return SessionDiscovery::None;
    };
    discover_codex_in(&sessions, record)
}

/// Seconds before a record's creation a store session may start and still be its own
/// (#2731 back-fill): a session cannot precede the lane that owns it, beyond clock skew.
const ARCHIVED_SESSION_EARLIEST_SECS: f64 = 300.0;

/// An ISO-8601 store timestamp as unix seconds, when it parses.
fn store_timestamp_seconds(text: &str) -> Option<f64> {
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|parsed| parsed.timestamp() as f64 + f64::from(parsed.timestamp_subsec_micros()) / 1e6)
}

/// The first `timestamp` a journal/transcript head names, as a time (#2731):
/// a top-level or nested RFC 3339 string, or a numeric epoch, in the head's
/// first JSON records (nested `record_json` frames included).
fn head_timestamp(head: &str) -> Option<std::time::SystemTime> {
    fn search(value: &Value) -> Option<f64> {
        match value {
            Value::Object(map) => {
                for key in ["timestamp", "ts"] {
                    match map.get(key) {
                        Some(Value::String(text)) => {
                            if let Some(seconds) = store_timestamp_seconds(text) {
                                return Some(seconds);
                            }
                        }
                        Some(Value::Number(number)) => {
                            if let Some(seconds) = number.as_f64() {
                                // Epoch seconds, or milliseconds for a plausible range.
                                let seconds = if seconds > 1e11 {
                                    seconds / 1000.0
                                } else {
                                    seconds
                                };
                                if (1e9..4e9).contains(&seconds) {
                                    return Some(seconds);
                                }
                            }
                        }
                        _ => {}
                    }
                }
                for (key, item) in map {
                    if key == "record_json" {
                        if let Some(found) = item
                            .as_str()
                            .and_then(|text| serde_json::from_str::<Value>(text).ok())
                            .and_then(|inner| search(&inner))
                        {
                            return Some(found);
                        }
                    }
                    if let Some(found) = search(item) {
                        return Some(found);
                    }
                }
                None
            }
            Value::Array(items) => items.iter().find_map(search),
            _ => None,
        }
    }
    head.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|value| search(&value))
        .map(|seconds| std::time::UNIX_EPOCH + Duration::from_secs_f64(seconds.max(0.0)))
}

/// A file's birth time, when the filesystem reports one (#2731 start evidence).
fn file_birth(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|meta| meta.created()).ok()
}

/// When one Codex rollout started: its session-meta timestamp, else its file activity.
fn codex_started_at(head: &str, activity: std::time::SystemTime) -> std::time::SystemTime {
    let started = head
        .lines()
        .next()
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .and_then(|first| {
            ["/payload/timestamp", "/timestamp"]
                .iter()
                .find_map(|pointer| {
                    first
                        .pointer(pointer)
                        .and_then(Value::as_str)
                        .and_then(store_timestamp_seconds)
                })
        });
    match started {
        Some(seconds) => std::time::UNIX_EPOCH + Duration::from_secs_f64(seconds.max(0.0)),
        None => activity,
    }
}

/// One explicit back-fill run's store evidence (#2731): the full Codex
/// and Muse stores in one heads-only pass each, and each distinct
/// Claude project directory once. There is no file cap here, unlike
/// the manifest scan: a cap can hide an old match, or hide a second
/// candidate and make a false exactly-one.
pub(super) struct ArchivedStoreScan {
    claude: BTreeMap<String, Vec<SessionCandidate>>,
    codex: BTreeMap<String, Vec<SessionCandidate>>,
    muse: BTreeMap<String, Vec<SessionCandidate>>,
}

impl ArchivedStoreScan {
    pub(super) fn new<'a>(records: impl IntoIterator<Item = &'a AgentRecord>) -> Self {
        let mut claude_records: Vec<&AgentRecord> = Vec::new();
        let mut codex_wanted = BTreeSet::new();
        let mut muse_wanted = BTreeSet::new();
        for record in records {
            match record.harness.as_str() {
                "claude" => {
                    if !claude_records.iter().any(|seen| seen.cwd == record.cwd) {
                        claude_records.push(record);
                    }
                }
                "codex" => {
                    codex_wanted.insert(cwd_key(&record.cwd));
                }
                "muse" => {
                    muse_wanted.insert(cwd_key(&record.cwd));
                }
                _ => {}
            }
        }
        let mut claude = BTreeMap::new();
        if !claude_records.is_empty() {
            let roots = claude_config_roots();
            for record in claude_records {
                let mut candidates: Vec<SessionCandidate> = Vec::new();
                for candidate in claude_candidates_limited(&roots, record, usize::MAX) {
                    if !candidates.iter().any(|seen| seen.id == candidate.id) {
                        candidates.push(candidate);
                    }
                }
                claude.insert(record.cwd.clone(), candidates);
            }
        }
        let codex = if codex_wanted.is_empty() {
            BTreeMap::new()
        } else {
            codex_sessions_dir()
                .map(|sessions| codex_candidate_index(&sessions, &codex_wanted, usize::MAX))
                .unwrap_or_default()
        };
        let muse = if muse_wanted.is_empty() {
            BTreeMap::new()
        } else {
            muse_store_root()
                .map(|root| muse_candidate_index(&root.join("sessions"), &muse_wanted, usize::MAX))
                .unwrap_or_default()
        };
        Self {
            claude,
            codex,
            muse,
        }
    }

    /// The store candidates for one archived sessionless record: sessions
    /// naming its cwd that started inside its own lifetime — no earlier
    /// than its creation and no later than its archive/stop time, each
    /// within [`ARCHIVED_SESSION_EARLIEST_SECS`] of clock skew. Start
    /// evidence is the store's own start time (never last activity
    /// alone, so an older still-active session is refused), falling
    /// back to last activity only when no start time exists and that
    /// activity itself lies inside the window. A session the record
    /// itself names in any form (pair, goal, resume, spec, or wrapper)
    /// is its own whatever its start; conflicting forms name none.
    /// Several are reported, never guessed.
    pub(super) fn candidates(&self, record: &AgentRecord, ended_at: f64) -> Vec<SessionCandidate> {
        let earliest = record.created_at - ARCHIVED_SESSION_EARLIEST_SECS;
        let latest = ended_at + ARCHIVED_SESSION_EARLIEST_SECS;
        let own = record.recorded_session_values();
        let in_window = |candidate: &SessionCandidate| {
            if !own.is_empty() {
                // The record names its conversation; another session in
                // the window is a neighbour's, never its back-fill.
                return own == [candidate.id.as_str()];
            }
            let seconds = |when: Option<std::time::SystemTime>| {
                when.and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|age| age.as_secs_f64())
            };
            match seconds(candidate.started_at) {
                Some(started) => (earliest..=latest).contains(&started),
                None => seconds(candidate.last_activity)
                    .is_some_and(|activity| (earliest..=latest).contains(&activity)),
            }
        };
        let bucket = match record.harness.as_str() {
            "claude" => self.claude.get(&record.cwd),
            "codex" => self.codex.get(&cwd_key(&record.cwd)),
            "muse" => self.muse.get(&cwd_key(&record.cwd)),
            // Agy, cloud, and unknown records get no store match (#2731).
            _ => None,
        };
        bucket
            .map(|candidates| {
                candidates
                    .iter()
                    .filter(|candidate| in_window(candidate))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// One record's archived store candidates, scanning for it alone.
#[cfg(test)]
pub(super) fn archived_session_candidates(
    record: &AgentRecord,
    ended_at: f64,
) -> Vec<SessionCandidate> {
    ArchivedStoreScan::new([record]).candidates(record, ended_at)
}

impl SessionCandidate {
    fn describe(&self) -> String {
        let activity = self
            .last_activity
            .and_then(|activity| activity.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or_default();
        let prompt = self
            .first_prompt
            .as_deref()
            .map(|text| format!(", first prompt {text:?}"))
            .unwrap_or_default();
        format!(
            "{} (cwd {}, last activity {activity} unix seconds{prompt})",
            self.id, self.cwd
        )
    }
}

/// What a session store says about a record that names no session (#948, #2124).
pub(super) enum SessionDiscovery {
    /// No session file under the store names the record's cwd.
    None,
    /// Exactly one does; revive may record and resume it.
    One(NativeSession),
    /// Several do; revive must not guess, and the caller names them.
    Many(Vec<SessionCandidate>),
}

/// The Muse spelling of [`SessionDiscovery`].
pub(super) type MuseDiscovery = SessionDiscovery;

/// The first prompt-like text in a session journal's head, if cheap to find:
/// the first nonempty `text` or `prompt` string in its JSON records (nested
/// `record_json` frames included), flattened and truncated.
fn first_prompt_line(head: &str) -> Option<String> {
    fn search(value: &Value) -> Option<String> {
        match value {
            Value::Object(map) => {
                for (key, item) in map {
                    if matches!(key.as_str(), "text" | "prompt") {
                        if let Some(found) = item.as_str().and_then(sanitized_prompt) {
                            return Some(found);
                        }
                    }
                    if key == "record_json" {
                        if let Some(text) = item.as_str() {
                            if let Ok(inner) = serde_json::from_str::<Value>(text) {
                                if let Some(found) = search(&inner) {
                                    return Some(found);
                                }
                            }
                        }
                    }
                    if let Some(found) = search(item) {
                        return Some(found);
                    }
                }
                None
            }
            Value::Array(items) => items.iter().find_map(search),
            _ => None,
        }
    }
    head.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|value| search(&value))
}

/// Discover a Muse session for `record` from the session store: dated session
/// journals whose head mentions the record's cwd, exactly as the Claude and
/// Codex discoveries confirm theirs. Like them this reports several matches,
/// because a shared cwd is exactly how a wrong session gets bound.
pub(super) fn discover_muse_session(record: &AgentRecord) -> MuseDiscovery {
    if record.harness != "muse" {
        return MuseDiscovery::None;
    }
    let Some(root) = muse_store_root() else {
        return MuseDiscovery::None;
    };
    discover_muse_in(&root.join("sessions"), record)
}

fn discover_muse_in(sessions: &Path, record: &AgentRecord) -> MuseDiscovery {
    // Two matches already prove Many; revive walks the whole store
    // (heads only) until then, never the manifest file cap.
    let mut candidates = muse_candidates_limited(sessions, record, usize::MAX, 2);
    candidates.sort_by(|a, b| a.id.cmp(&b.id));
    match candidates.as_slice() {
        [] => MuseDiscovery::None,
        [only] => MuseDiscovery::One(NativeSession::new("muse", &only.id, "observed")),
        _ => MuseDiscovery::Many(candidates),
    }
}

/// Muse journal files under a dated store, newest first, gathered from
/// directory metadata only — no journal is read to build this list.
fn muse_journal_paths(sessions: &Path) -> Vec<(std::time::SystemTime, String, PathBuf)> {
    let mut journals = Vec::new();
    if let Ok(years) = fs::read_dir(sessions) {
        for year in years.flatten() {
            for month in fs::read_dir(year.path()).into_iter().flatten().flatten() {
                for day in fs::read_dir(month.path()).into_iter().flatten().flatten() {
                    for session in fs::read_dir(day.path()).into_iter().flatten().flatten() {
                        let Some(id) = session.file_name().to_str().map(str::to_owned) else {
                            continue;
                        };
                        if !valid_metadata_text(&id) {
                            continue;
                        }
                        let journal = session.path().join("session.jsonl");
                        let Ok(activity) =
                            fs::symlink_metadata(&journal).and_then(|meta| meta.modified())
                        else {
                            continue;
                        };
                        journals.push((activity, id, journal));
                    }
                }
            }
        }
    }
    journals.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    journals
}

/// One Muse journal as a candidate carrying the store's own structured
/// cwd; `None` when the head names none.
fn muse_candidate_from_journal(
    id: String,
    journal: &Path,
    activity: std::time::SystemTime,
) -> Option<SessionCandidate> {
    let head = read_head(journal)?;
    let cwd = first_cwd(&head)?;
    Some(SessionCandidate {
        id,
        cwd,
        last_activity: Some(activity),
        started_at: head_timestamp(&head).or_else(|| file_birth(journal)),
        first_prompt: first_prompt_line(&head),
    })
}

fn muse_candidates_limited(
    sessions: &Path,
    record: &AgentRecord,
    max_files: usize,
    max_matches: usize,
) -> Vec<SessionCandidate> {
    let record_key = cwd_key(&record.cwd);
    let mut candidates: Vec<SessionCandidate> = Vec::new();
    for (activity, id, journal) in muse_journal_paths(sessions).into_iter().take(max_files) {
        if candidates.iter().any(|seen| seen.id == id) {
            continue;
        }
        let Some(candidate) = muse_candidate_from_journal(id, &journal, activity) else {
            continue;
        };
        if cwd_key(&candidate.cwd) != record_key {
            continue;
        }
        candidates.push(candidate);
        if candidates.len() >= max_matches {
            break;
        }
    }
    candidates
}

/// The first user prompt in a Codex rollout head: the first user
/// `response_item` message's text, flattened and truncated. Session-meta
/// instructions and wrapped instruction/context messages are never a
/// prompt, so this is `None` when those fill the bounded head.
fn codex_first_prompt(head: &str) -> Option<String> {
    for line in head.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if value["type"] != "response_item" {
            continue;
        }
        let payload = &value["payload"];
        if payload["type"] != "message" || payload["role"] != "user" {
            continue;
        }
        let Some(blocks) = payload["content"].as_array() else {
            continue;
        };
        for block in blocks {
            if !matches!(block["type"].as_str(), Some("input_text" | "text")) {
                continue;
            }
            let Some(text) = block["text"].as_str() else {
                continue;
            };
            // Wrapped instructions/context arrive as user messages too:
            // a tag-led or AGENTS.md-led block is never the typed prompt.
            if text.trim_start().starts_with('<')
                || text.trim_start().starts_with("# AGENTS.md instructions")
            {
                continue;
            }
            if let Some(found) = sanitized_prompt(text) {
                return Some(found);
            }
        }
    }
    None
}

/// Codex rollout files under `sessions`, newest first, gathered from
/// directory metadata only. Symlinks are never followed, so a linked
/// cycle cannot make the walk loop.
fn codex_rollout_paths(sessions: &Path) -> Vec<(std::time::SystemTime, PathBuf)> {
    let mut rollouts = Vec::new();
    let mut stack = vec![sessions.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_symlink() {
                continue;
            }
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
                continue;
            }
            if !kind.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if !(name.starts_with("rollout-") && name.ends_with(".jsonl")) {
                continue;
            }
            let Ok(activity) = fs::symlink_metadata(&path).and_then(|meta| meta.modified()) else {
                continue;
            };
            rollouts.push((activity, path));
        }
    }
    rollouts.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    rollouts
}

/// One Codex rollout as a candidate carrying the cwd its session meta
/// names; `None` when the head names no session id or cwd.
fn codex_candidate_from_rollout(
    path: &Path,
    activity: std::time::SystemTime,
) -> Option<SessionCandidate> {
    let head = read_head(path)?;
    // The session id comes from the first entry's session_meta; no id, no bind.
    let meta = head
        .lines()
        .next()
        .and_then(|line| serde_json::from_str::<Value>(line).ok())?;
    let id = meta
        .pointer("/payload/id")
        .or_else(|| meta.pointer("/id"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())?;
    let cwd = meta
        .pointer("/payload/cwd")
        .and_then(Value::as_str)
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_owned)
        .or_else(|| first_cwd(&head))?;
    Some(SessionCandidate {
        id: id.to_owned(),
        cwd,
        last_activity: Some(activity),
        started_at: Some(codex_started_at(&head, activity)),
        first_prompt: codex_first_prompt(&head),
    })
}

fn codex_candidates_limited(
    sessions: &Path,
    record: &AgentRecord,
    max_files: usize,
    max_matches: usize,
) -> Vec<SessionCandidate> {
    let record_key = cwd_key(&record.cwd);
    let mut candidates: Vec<SessionCandidate> = Vec::new();
    for (activity, path) in codex_rollout_paths(sessions).into_iter().take(max_files) {
        let Some(candidate) = codex_candidate_from_rollout(&path, activity) else {
            continue;
        };
        if cwd_key(&candidate.cwd) != record_key
            || candidates.iter().any(|seen| seen.id == candidate.id)
        {
            continue;
        }
        candidates.push(candidate);
        if candidates.len() >= max_matches {
            break;
        }
    }
    candidates
}

/// Every Codex rollout naming the record's cwd within the scan cap,
/// newest first: the report-only enumeration behind the manifest's
/// candidates.
#[cfg(test)]
fn codex_candidates_in(sessions: &Path, record: &AgentRecord) -> Vec<SessionCandidate> {
    codex_candidates_limited(
        sessions,
        record,
        MAX_MANIFEST_CANDIDATE_FILES_SCANNED,
        usize::MAX,
    )
}

fn discover_codex_in(sessions: &Path, record: &AgentRecord) -> SessionDiscovery {
    // Two matches already prove Many; walk the whole store (heads only)
    // until then, never the manifest file cap, and never pick the newest
    // of several (#2124).
    let candidates = codex_candidates_limited(sessions, record, usize::MAX, 2);
    match candidates.as_slice() {
        [] => SessionDiscovery::None,
        [only] => SessionDiscovery::One(NativeSession::new("codex", &only.id, "observed")),
        _ => SessionDiscovery::Many(candidates),
    }
}

/// Muse candidates for several cwds from one newest-first store pass,
/// bucketed by canonical cwd key.
fn muse_candidate_index(
    sessions: &Path,
    wanted: &std::collections::BTreeSet<String>,
    max_files: usize,
) -> std::collections::BTreeMap<String, Vec<SessionCandidate>> {
    let mut by_key: std::collections::BTreeMap<String, Vec<SessionCandidate>> =
        std::collections::BTreeMap::new();
    for (activity, id, journal) in muse_journal_paths(sessions).into_iter().take(max_files) {
        let Some(candidate) = muse_candidate_from_journal(id, &journal, activity) else {
            continue;
        };
        let key = cwd_key(&candidate.cwd);
        if !wanted.contains(&key) {
            continue;
        }
        let bucket = by_key.entry(key).or_default();
        if !bucket.iter().any(|seen| seen.id == candidate.id) {
            bucket.push(candidate);
        }
    }
    by_key
}

/// Codex candidates for several cwds from one newest-first store pass,
/// bucketed by canonical cwd key.
fn codex_candidate_index(
    sessions: &Path,
    wanted: &std::collections::BTreeSet<String>,
    max_files: usize,
) -> std::collections::BTreeMap<String, Vec<SessionCandidate>> {
    let mut by_key: std::collections::BTreeMap<String, Vec<SessionCandidate>> =
        std::collections::BTreeMap::new();
    for (activity, path) in codex_rollout_paths(sessions).into_iter().take(max_files) {
        let Some(candidate) = codex_candidate_from_rollout(&path, activity) else {
            continue;
        };
        let key = cwd_key(&candidate.cwd);
        if !wanted.contains(&key) {
            continue;
        }
        let bucket = by_key.entry(key).or_default();
        if !bucket.iter().any(|seen| seen.id == candidate.id) {
            bucket.push(candidate);
        }
    }
    by_key
}

/// Newest `archive/<name>-<token>` directory for `name`, by modification time (#741).
pub(super) fn newest_archive(archive: &Path, name: &str) -> Option<PathBuf> {
    let prefix = format!("{name}-");
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in fs::read_dir(archive).ok()?.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file_name.starts_with(&prefix) {
            continue;
        }
        let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) else {
            continue;
        };
        if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
            best = Some((mtime, path));
        }
    }
    best.map(|(_, path)| path)
}

#[cfg(test)]
pub(super) fn fail_once(point: &'static str) {
    FAILURE_POINT.set(Some(point));
}

fn checkpoint(_point: &str) -> Result<()> {
    #[cfg(test)]
    if FAILURE_POINT.get() == Some(_point) {
        FAILURE_POINT.set(None);
        return Err(fail(format!("injected interruption after revive {_point}")));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Proof {
    kind: String,
    pane_id: String,
    tab_id: String,
    workspace_id: String,
    cwd: String,
    terminal_id: Option<String>,
    reported_agent: Option<String>,
    reported_session_agent: Option<String>,
    reported_session_value: Option<String>,
    shell: Option<CustomProcessIdentity>,
    shell_executable: Option<String>,
    /// The recorded pane is a Herdr entry restored with no process behind it
    /// (#2662), proved at preflight while the name still pointed at it. After
    /// launch the name sits on the candidate and the entry can no longer
    /// prove itself by name; this recorded fact is what later proofs re-check
    /// by pane alone.
    #[serde(default)]
    gone_entry: bool,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

/// Authority to exclude exactly one dead presentation from this recovery's session census.
pub(super) struct CensusExclusion {
    old: AgentRecord,
    proof: Proof,
}

impl CensusExclusion {
    fn new(old: &AgentRecord, proof: &Proof) -> Self {
        Self {
            old: old.clone(),
            proof: proof.clone(),
        }
    }
}

struct RecoveryRouting<'m, 'a, A: ManagedApi + ?Sized, D: AgentApi + ?Sized> {
    manager: &'m ManagedAgents<'a, A>,
    delegate: &'m D,
    exclusion: &'m CensusExclusion,
    workspace_scope: Option<&'m str>,
}

impl<A: ManagedApi + ?Sized, D: AgentApi + ?Sized> RecoveryRouting<'_, '_, A, D> {
    fn verify_exclusion(&self) -> crate::error::Result<()> {
        let proof = self
            .manager
            .revive_proof(
                &self.exclusion.old,
                validated_proof_session(&self.exclusion.old, &self.exclusion.proof),
            )
            .map_err(|error| AdapterError::unavailable(error.to_string()))?;
        if proof != self.exclusion.proof {
            return Err(AdapterError::unavailable(
                "dead presentation proof changed during revive session census",
            ));
        }
        Ok(())
    }
}

impl<A: ManagedApi + ?Sized, D: AgentApi + ?Sized> AgentApi for RecoveryRouting<'_, '_, A, D> {
    fn panes(&self) -> crate::error::Result<Vec<Pane>> {
        self.verify_exclusion()?;
        let panes = self.delegate.panes()?;
        validate_census(&panes).map_err(|error| AdapterError::unavailable(error.to_string()))?;
        let old_present = panes
            .iter()
            .any(|pane| pane.pane_id == self.exclusion.proof.pane_id);
        // A restored entry proved gone (#2662) stays present as a dead object:
        // its presence is the proven state, not a change. The changed-check
        // below still pins its tab and workspace.
        if (self.exclusion.proof.kind == "missing"
            && old_present
            && !self.exclusion.proof.gone_entry)
            || (self.exclusion.proof.kind == "idle_shell"
                && self
                    .workspace_scope
                    .is_none_or(|workspace| workspace == self.exclusion.proof.workspace_id)
                && !old_present)
        {
            return Err(AdapterError::unavailable(
                "dead presentation presence changed in revive session census",
            ));
        }
        if panes.iter().any(|pane| {
            pane.pane_id == self.exclusion.proof.pane_id
                && (pane.tab_id != self.exclusion.proof.tab_id
                    || pane.workspace_id != self.exclusion.proof.workspace_id)
        }) {
            return Err(AdapterError::unavailable(
                "dead presentation changed in revive session census",
            ));
        }
        self.verify_exclusion()?;
        Ok(panes
            .into_iter()
            .filter(|pane| pane.pane_id != self.exclusion.proof.pane_id)
            .collect())
    }

    fn pane_info(&self, pane: &str) -> crate::error::Result<AgentPaneInfo> {
        if pane == self.exclusion.proof.pane_id {
            return Err(AdapterError::unavailable(
                "recovery cannot target the retired presentation",
            ));
        }
        self.verify_exclusion()?;
        let info = self.delegate.pane_info(pane)?;
        self.verify_exclusion()?;
        Ok(info)
    }

    fn workspace_label(&self, workspace: &str) -> crate::error::Result<String> {
        self.verify_exclusion()?;
        let label = self.delegate.workspace_label(workspace)?;
        self.verify_exclusion()?;
        Ok(label)
    }

    fn run(&self, _pane: &str, _text: &str) -> crate::error::Result<()> {
        Err(AdapterError::unavailable(
            "revive session census cannot submit input",
        ))
    }

    fn wait_agent_status(
        &self,
        _pane: &str,
        _status: &str,
        _timeout: u64,
    ) -> crate::error::Result<()> {
        Err(AdapterError::unavailable(
            "revive session census cannot wait for input effects",
        ))
    }

    fn read(
        &self,
        _pane: &str,
        _source: &str,
        _lines: Option<usize>,
    ) -> crate::error::Result<String> {
        Err(AdapterError::unavailable(
            "revive session census cannot read terminal output",
        ))
    }
}

/// Whether an orphan-reuse candidate failed its proof by the time
/// revive re-derives it (#2882): the journal proved an idle shell in
/// a pane other than the recorded one, and the fresh proof is the
/// missing proof. The candidate already launched in a fresh tab (or
/// is about to), so revive proceeds on the missing proof and
/// restore's tidy closes the failed candidate as a duplicate when it
/// still proves one. A changed recorded-pane proof never falls back.
fn orphan_proof_fell_back(journal: &Proof, old: &AgentRecord, current: &Proof) -> bool {
    journal.kind == "idle_shell"
        && old.pane_id.as_deref() != Some(journal.pane_id.as_str())
        && current.kind == "missing"
}

/// The stale session a proof may pin a conversation with (#1603
/// agentctl-orphaned-harness): only the recorded pane's, whose
/// snapshot agreed the report with the record's conversation. An
/// orphan candidate is classified by label, directory and idle
/// shell alone, so its report is unvalidated: it neither supplies
/// nor vetoes a conversation, and re-proving it needs no pin, as
/// the orphan search reads the report itself.
fn validated_proof_session<'a>(record: &AgentRecord, proof: &'a Proof) -> Option<&'a str> {
    (record.pane_id.as_deref() == Some(proof.pane_id.as_str()))
        .then_some(proof.reported_session_value.as_deref())
        .flatten()
}

/// The pin for re-proving `proof` before launch (#1603
/// agentctl-orphaned-harness): the recorded pane's proved report
/// when it made one, else the plan's session. A fresh plan's id is
/// not the report the snapshot agreed with, so it must not replace
/// that report; with no proved report, the plan still keeps a
/// changed presentation from discovering the cwd again.
fn reproof_session<'a>(record: &AgentRecord, proof: &'a Proof, planned: &'a str) -> &'a str {
    validated_proof_session(record, proof).unwrap_or(planned)
}

impl Proof {
    fn valid(&self) -> bool {
        [
            self.pane_id.as_str(),
            self.tab_id.as_str(),
            self.workspace_id.as_str(),
            self.cwd.as_str(),
        ]
        .into_iter()
        .all(valid_metadata_text)
            && Path::new(&self.cwd).is_absolute()
            && match self.kind.as_str() {
                "missing" => {
                    self.terminal_id.is_none()
                        && self.reported_agent.is_none()
                        && self.reported_session_agent.is_none()
                        && self.reported_session_value.is_none()
                        && self.shell.is_none()
                        && self.shell_executable.is_none()
                }
                "idle_shell" => {
                    !self.gone_entry
                        && self
                            .shell
                            .as_ref()
                            .is_some_and(CustomProcessIdentity::valid)
                        && self.shell_executable.as_deref().is_some_and(|path| {
                            valid_metadata_text(path) && Path::new(path).is_absolute()
                        })
                        && self.terminal_id.as_deref().is_none_or(valid_metadata_text)
                        && self
                            .reported_agent
                            .as_deref()
                            .is_none_or(valid_metadata_text)
                        && self
                            .reported_session_agent
                            .as_deref()
                            .is_none_or(valid_metadata_text)
                        && self
                            .reported_session_value
                            .as_deref()
                            .is_none_or(valid_metadata_text)
                }
                _ => false,
            }
    }
}

/// A fresh conversation one revive starts, carried from the plan
/// through the journal to the finished result (owner 358). The
/// candidate drops the fresh mark and `StartOptions.resume` names a
/// session either way, so without this an interrupted auto-fresh
/// revive couldn't be recognised on the rerun, and its notice —
/// the brief the old plan set and nothing ever sent — stayed lost.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct FreshStart {
    /// The fresh conversation's session, as the plan chose it.
    session: String,
    /// Why it's fresh, as the mark or the auto-fresh plan said.
    reason: String,
    /// The auto-fresh Muse notice, when this plan minted the
    /// session itself; an explicit mark has none, since whoever
    /// marked it owns the explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<String>,
    /// The replace brief that carries this conversation's teaching,
    /// when the reason is a replace (owner 358). The journal, not
    /// whichever caller finishes it, decides the teaching from
    /// these fields; a bare revive or a restore that publishes a
    /// replace candidate must neither teach it a second time under
    /// its old name nor supersede the brief as an old ordering
    /// item. Journals written before this field fall back to the
    /// standing switch journal, which names the same id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    brief_id: Option<String>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Journal {
    #[serde(skip)]
    expected_bytes: Vec<u8>,
    schema: String,
    pub(super) name: String,
    old_token: String,
    pub(super) new_token: String,
    phase: String,
    started_at: f64,
    old_directory_device: u64,
    old_directory_inode: u64,
    new_directory_device: u64,
    new_directory_inode: u64,
    old_record_sha256: String,
    stopped_record_sha256: String,
    ready_record_sha256: Option<String>,
    proof: Proof,
    /// The fresh conversation this revive starts, when it starts
    /// one (owner 358). Absent in a resumed revive and in every
    /// journal an older build wrote; the stopped record's own mark
    /// still answers for an explicit fresh one of those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fresh: Option<FreshStart>,
    /// Keys a newer agentctl added, kept when this record is written back (#809
    /// chat-bridge-json-forward-compat).
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

/// The outcome of carrying one archived queue into its new generation (#1413).
#[derive(Clone, Default)]
struct QueueCarry {
    carried: Vec<Value>,
    archived: Vec<Value>,
    uncertain: Vec<Value>,
}

/// What a finished revive queue work left in the new queue, durable before
/// its journal went (owner 358): the fresh start it recognised, the
/// teaching and notice it queued as barriers, and the carry it made. The
/// caller drains once and judges all of it from the queue's actual state,
/// so nothing here claims a delivery.
struct FinishedQueue {
    fresh: Option<FreshStart>,
    orientation: Option<(String, Option<String>)>,
    /// A legacy replace whose brief had already been delivered
    /// untaught, named in the result rather than papered over.
    orientation_gap: Option<String>,
    /// The replace brief this journal ordered, when it ordered one.
    brief_id: Option<String>,
    carry: QueueCarry,
}

/// What a result says when a replace that began under an older
/// agentctl can't be given a barrier any more, because its brief —
/// which carried no orientation — has already been delivered.
/// The Python edition carries the same words, and the harness
/// matrix has to say the same thing in prose.
pub(super) const LEGACY_REPLACE_ORIENTATION_GAP: &str = "this replace began under an older \
    agentctl whose first prompt carried no orientation, and that brief had already been \
    delivered when its journal was finished, so the fresh conversation finished untaught; \
    no barrier can be put in front of a delivered prompt, and the lane should run \
    `agentctl orientation` itself before its verdicts are relied on";

fn orientation_message_id(session: &str) -> String {
    format!("orientation-{}", &digest(session.as_bytes())[..16])
}

fn fresh_notice_message_id(session: &str) -> String {
    format!("fresh-notice-{}", &digest(session.as_bytes())[..16])
}

/// Whether a journalled replace first prompt carries the
/// orientation its composition puts before the handoff and task
/// headings. A prompt an older build composed goes straight from
/// the preamble to a heading, so the head's closing line decides;
/// the brief's own text sits below a heading and can't fake it.
fn brief_carries_orientation(prompt: &str) -> bool {
    prompt
        .split("\n\n## ")
        .next()
        .is_some_and(|head| head.ends_with("Run agentctl orientation to read this again."))
}

type StandingItem = (agent::QueueMessageState, serde_json::Map<String, Value>);

/// Where one queue id actually stands, with its document. An
/// acknowledged failure lives in a dated archive the phase scan
/// doesn't read, but the receipt finds it, and treating it as
/// absent would queue a second copy of a prompt an operator has
/// already judged.
fn standing_queue_item(queue: &Path, id: &str) -> Result<Option<StandingItem>> {
    if let Some(item) = agent_queue::queue::settled_message(queue, id)
        .map_err(|error| fail(format!("queue prompt {id} can't be judged: {error}")))?
    {
        return Ok(Some(item));
    }
    let Ok((receipt, _)) = agent::receipt(queue, id) else {
        return Ok(None);
    };
    if receipt["state"] != "failed" {
        return Ok(None);
    }
    let Some(path) = receipt["record"].as_str() else {
        return Ok(None);
    };
    Ok(agent_queue::queue::load_message(Path::new(path))
        .ok()
        .map(|document| (agent::QueueMessageState::Failed, document)))
}

/// Whether a standing item is the prompt this journal names. The
/// queue stores a shown form beside the exact original, so the
/// original decides, with the freshly stored form beside it for
/// a prompt whose deferred opening the enqueue resolved.
fn queue_item_matches(document: &serde_json::Map<String, Value>, id: &str, prompt: &str) -> bool {
    if agent_queue::text::original(document) == Some(prompt) {
        return true;
    }
    let expected = agent::enqueued_item(id, prompt, false);
    expected.as_object().is_some_and(|expected| {
        agent_queue::text::original(document) == agent_queue::text::original(expected)
    })
}

fn queue_state_name(state: agent::QueueMessageState) -> &'static str {
    match state {
        agent::QueueMessageState::Pending => "pending",
        agent::QueueMessageState::Inflight => "inflight",
        agent::QueueMessageState::Processed => "delivered",
        agent::QueueMessageState::Failed => "failed",
        agent::QueueMessageState::Cancelled => "cancelled",
    }
}

/// The barrier sequence a document carries: absent for an
/// ordinary prompt, an error for a dependency or a malformed
/// order, because neither is a brief this journal can order by
/// rewriting a sequence over it.
fn barrier_sequence(
    document: &serde_json::Map<String, Value>,
) -> Option<std::result::Result<u32, String>> {
    match agent_queue::queue::delivery_order(document)? {
        Ok(agent_queue::queue::DeliveryOrder::Barrier { sequence }) => Some(Ok(sequence)),
        Ok(agent_queue::queue::DeliveryOrder::After { id }) => Some(Err(format!(
            "it waits after {id} instead of carrying a barrier"
        ))),
        Err(why) => Some(Err(why)),
    }
}

/// Put one standing prompt on a barrier in place, under the
/// queue's delivery lock. A brief an older build queued as an
/// ordinary prompt still has to type before the work that arrived
/// during the relaunch, and a failed barrier has to keep holding
/// that work until an operator answers it, so pending and failed
/// items take the stamp, an acknowledged archive copy included —
/// the gate ranks it, so the stamp has to reach it. A delivered or
/// cancelled prompt is an operator's or a harness's settled word
/// and keeps its
/// document whole. An item in `inbox.v2/` moves to `inbox/`,
/// where both editions can see its order.
fn stamp_queue_barrier(queue: &Path, id: &str, sequence: u32) -> Result<()> {
    let _lock = agent::lock_managed_queue(queue)?;
    let directories = agent_queue::queue::QueueDirectories::new(queue);
    let filename = format!("{id}.json");
    let mut places: Vec<(PathBuf, agent::QueueMessageState)> = directories
        .states()
        .into_iter()
        .map(|(directory, state)| (directory.to_owned(), state))
        .collect();
    if let Some((path, _)) = agent_queue::queue::archived_failed(&directories, id) {
        if let Some(directory) = path.parent() {
            places.push((directory.to_owned(), agent::QueueMessageState::Failed));
        }
    }
    for (directory, state) in &places {
        let directory = directory.as_path();
        let state = *state;
        let path = directory.join(&filename);
        if !path.is_file() {
            continue;
        }
        if !matches!(
            state,
            agent::QueueMessageState::Pending | agent::QueueMessageState::Failed
        ) {
            return Ok(());
        }
        let mut document = agent_queue::queue::load_message(&path)
            .map_err(|error| fail(format!("queue prompt {id} can't be ordered: {error}")))?;
        if barrier_sequence(&document).is_some_and(|held| held == Ok(sequence))
            && directory != directories.inbox_v2.as_path()
        {
            return Ok(());
        }
        document.insert(
            agent_queue::queue::DELIVERY_ORDER.to_owned(),
            json!({"kind": "barrier", "sequence": sequence}),
        );
        // An ordering item can't carry the deadline or pacing that
        // would end or space it; the writer's explicit word on a
        // brief is the journal, not the stamps it arrived with.
        for key in [
            agent_queue::queue::NOT_AFTER,
            "pacing_tier",
            "pacing_reason",
            "pacing_owed_since",
            "pacing_entry_count",
        ] {
            document.remove(key);
        }
        if directory == directories.inbox_v2.as_path() {
            agent::atomic_json(&directories.inbox.join(&filename), &Value::Object(document))?;
            fs::remove_file(&path)
                .map_err(|error| fail(format!("queue prompt {id} can't be moved: {error}")))?;
        } else {
            agent::atomic_json(&path, &Value::Object(document))?;
        }
        return Ok(());
    }
    Ok(())
}

/// Whether `id`'s barrier still holds `queue`: pending or in
/// flight, or filed failed without an operator's release. A
/// cancelled or released copy doesn't, whatever a note would like
/// to promise about the work behind it.
fn barrier_holds(queue: &Path, id: &str) -> bool {
    match standing_queue_item(queue, id) {
        Ok(Some((agent::QueueMessageState::Pending | agent::QueueMessageState::Inflight, _))) => {
            true
        }
        Ok(Some((agent::QueueMessageState::Failed, _))) => {
            agent_queue::queue::holding_failed_barriers(&agent_queue::queue::QueueDirectories::new(
                queue,
            ))
            .iter()
            .any(|barrier| barrier.id == id)
        }
        _ => false,
    }
}

/// Rejudge a reported orientation from the queue as it stands
/// now, clearing what an earlier drain said about it. Keeping a
/// stale reason, error or paused detail beside a delivered state
/// made one object claim both, and the notice had the same hole.
fn rejudge_orientation(orientation: &mut Value, queue: &Path, paused: bool) {
    let Some(object) = orientation.as_object_mut() else {
        return;
    };
    for (id_key, state_key, delivered_key, reason_key) in [
        ("message_id", "state", "delivered", "reason"),
        (
            "notice_message_id",
            "notice_state",
            "notice_delivered",
            "notice_reason",
        ),
    ] {
        let Some(id) = object
            .get(id_key)
            .and_then(Value::as_str)
            .map(str::to_owned)
        else {
            continue;
        };
        object.remove(reason_key);
        if id_key == "message_id" {
            object.remove("error");
            object.remove("detail");
        }
        let receipt = agent::receipt(queue, &id).ok().map(|(receipt, _)| receipt);
        let state = receipt
            .as_ref()
            .and_then(|receipt| receipt["state"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_owned());
        object.insert(state_key.to_owned(), json!(state));
        object.insert(delivered_key.to_owned(), json!(state == "delivered"));
        if state != "delivered" {
            if let Some(reason) = receipt
                .as_ref()
                .and_then(|receipt| receipt["reason"].as_str())
            {
                object.insert(reason_key.to_owned(), json!(reason));
            }
            if id_key == "message_id" && paused {
                object.insert(
                    "detail".to_owned(),
                    json!(
                        "queued as a barrier; the agent is paused, so it drains \
                         first whenever the lane resumes"
                    ),
                );
            }
        }
    }
}

pub(super) fn token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 80
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn digest(value: &[u8]) -> String {
    format!("{:x}", Sha256::digest(value))
}

pub(super) fn valid_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(super) fn artifact_name_allowed(pinned: &PinnedAgentDirectory, file_name: &str) -> bool {
    if matches!(
        pinned.path.file_name().and_then(|value| value.to_str()),
        Some(".revives" | ".restarts")
    ) {
        return file_name.strip_suffix(".json").is_some_and(token);
    }
    file_name == "stopped.json"
        && pinned
            .path
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(token)
        && pinned
            .path
            .parent()
            .and_then(Path::file_name)
            .and_then(|value| value.to_str())
            == Some(".revives")
}

fn document_bytes_with_limit(value: &impl Serialize, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)
        .map_err(|_| fail("cannot serialize revive recovery metadata"))?;
    bytes.push(b'\n');
    if bytes.len() > limit {
        return Err(fail(
            "revive recovery metadata exceeds the record size limit",
        ));
    }
    Ok(bytes)
}

fn document_bytes(value: &impl Serialize) -> Result<Vec<u8>> {
    document_bytes_with_limit(value, MAX_AGENT_RECORD_BYTES)
}

pub(super) fn record_document_bytes(record: &AgentRecord) -> Result<Vec<u8>> {
    document_bytes(record)
}

pub(super) fn pin_directory(path: &Path, name: &str) -> Result<PinnedAgentDirectory> {
    let pinned = ManagedAgents::<HerdrClient>::pinned_parent_directory(path, "revive directory")?;
    Ok(PinnedAgentDirectory {
        name: name.to_owned(),
        path: pinned.path,
        file: pinned.file,
        device: pinned.device,
        inode: pinned.inode,
    })
}

fn artifact_bytes(pinned: &PinnedAgentDirectory, file_name: &str) -> Result<Vec<u8>> {
    ManagedAgents::<HerdrClient>::verify_pinned_agent_directory(pinned)?;
    let mut file =
        ManagedAgents::<HerdrClient>::open_pinned_file(pinned, file_name, libc::O_RDONLY)?;
    let before = file.metadata().map_err(|error| fail(error.to_string()))?;
    let uid = unsafe { libc::getuid() };
    if !before.is_file()
        || before.uid() != uid
        || before.mode() & 0o077 != 0
        || before.nlink() != 1
        || before.len() > MAX_AGENT_RECORD_BYTES as u64
    {
        return Err(fail("unsafe revive recovery artifact"));
    }
    let mut content = Vec::new();
    Read::by_ref(&mut file)
        .take((MAX_AGENT_RECORD_BYTES + 1) as u64)
        .read_to_end(&mut content)
        .map_err(|error| fail(error.to_string()))?;
    let after = file.metadata().map_err(|error| fail(error.to_string()))?;
    if content.len() > MAX_AGENT_RECORD_BYTES
        || content.len() as u64 != before.len()
        || before.dev() != after.dev()
        || before.ino() != after.ino()
        || before.mode() != after.mode()
        || before.uid() != after.uid()
        || before.nlink() != after.nlink()
        || before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
        || before.ctime() != after.ctime()
        || before.ctime_nsec() != after.ctime_nsec()
    {
        return Err(fail("revive recovery artifact changed while being read"));
    }
    ManagedAgents::<HerdrClient>::verify_pinned_agent_directory(pinned)?;
    Ok(content)
}

pub(super) fn read_record_at(
    path: &Path,
    name: &str,
) -> Result<(PinnedAgentDirectory, AgentRecord, Vec<u8>)> {
    let pinned = pin_directory(path, name)?;
    let (record, bytes) = read_pinned_record(&pinned)?;
    Ok((pinned, record, bytes))
}

/// The record in a directory a caller already pinned, with its
/// exact bytes. Reading through the pin is what lets a later
/// transaction rejudge the same directory it judged before,
/// rather than whatever a path would name by then.
pub(super) fn read_pinned_record(pinned: &PinnedAgentDirectory) -> Result<(AgentRecord, Vec<u8>)> {
    let bytes = artifact_bytes(pinned, "agent.json")?;
    let path = pinned.path.join("agent.json");
    let record = match nested::decode_bytes(&bytes, &path) {
        Some(record) => record?,
        None => serde_json::from_slice(&bytes).map_err(|_| fail("invalid staged revive record"))?,
    };
    record.validate_loaded(&path, &pinned.name)?;
    Ok((record, bytes))
}

fn optional_record_at(
    path: &Path,
    name: &str,
) -> Result<Option<(PinnedAgentDirectory, AgentRecord, Vec<u8>)>> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(fail(error.to_string())),
        Ok(_) => read_record_at(path, name).map(Some),
    }
}

/// Where abandoned revive attempts are kept as evidence, one directory each (#899
/// revive-abandon-dead-candidate). Its leading dot keeps it out of the journal scan.
const ABANDONED: &str = ".abandoned";

/// The act a switch or replace journal fences when a bare revive
/// would abandon a pending candidate: the dry plan and the real
/// run name it in the same words.
const ABANDON_AND_RELAUNCH: &str =
    "abandoning the interrupted revive's candidate and launching again";

/// What an interrupted revive's candidate shows when checked independently (#899).
#[derive(Debug)]
enum CandidateCheck {
    /// No harness can be running for it; the evidence says why.
    Dead(String),
    /// A harness process runs for it; the evidence names it.
    Live(String),
    /// Neither can be proved.
    Unproven(String),
    /// The candidate pinned no runtime (no terminal, no harness process),
    /// and its pane provably holds a different harness or conversation
    /// (#1138): nothing of the candidate's runs there, so the attempt is
    /// abandoned like a dead one. A pane this revive opened itself is
    /// closed first; a foreign pane is never touched.
    NotOurs(String),
}

/// Whether `candidate` pinned no runtime a later revive could verify: no
/// usable terminal and no harness process identity — the failing half of
/// `verify_candidate`'s "no independently pinned runtime" gate.
fn candidate_unanchored(candidate: &AgentRecord) -> bool {
    let identity_missing = if candidate.anchors_with_harness_identity() {
        candidate.harness_anchor().is_none()
    } else {
        candidate.custom_process_identity.is_none()
    };
    candidate
        .terminal_id
        .as_deref()
        .is_none_or(|terminal| !valid_metadata_text(terminal))
        && identity_missing
}

/// Positive evidence that the harness Herdr reports in `pane` is not
/// `candidate`'s: a different harness kind (native adapters only, where
/// that vocabulary is the harness name), or a different native
/// conversation. Anything short of proof is `None` and stays Live.
fn foreign_pane_evidence(
    candidate: &AgentRecord,
    info: &AgentPaneInfo,
    pane: &str,
) -> Option<String> {
    if candidate.anchors_with_harness_identity() {
        if let Some(kind) = info.agent.as_deref() {
            if kind != candidate.harness {
                return Some(format!(
                    "Herdr reports {kind} running in its pane {pane}, not the candidate's \
                     {} harness, and the candidate pinned no runtime there",
                    candidate.harness
                ));
            }
        }
    }
    if let (Some(native), Some(agent), Some(value)) = (
        candidate.native_session.as_ref(),
        info.session_agent.as_ref(),
        info.session_value.as_ref(),
    ) {
        if native.agent != *agent || native.value != *value {
            return Some(format!(
                "its pane {pane} reports a different native conversation ({agent} session \
                 {value}) than the candidate's ({} session {}), and the candidate pinned no \
                 runtime there",
                native.agent, native.value
            ));
        }
    }
    None
}

fn operation_directory(registry: &Path, journal: &Journal) -> PathBuf {
    registry.join(".revives").join(&journal.old_token)
}

fn parse_journal(path: &Path) -> Result<Journal> {
    let invalid = || {
        fail(format!(
            "invalid revive journal: {}",
            display_token_shapes(&path.display().to_string())
        ))
    };
    let root = pin_directory(path.parent().ok_or_else(invalid)?, "revive")?;
    let file_name = path
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(invalid)?;
    let content = artifact_bytes(&root, file_name)?;
    let mut journal: Journal = serde_json::from_slice(&content).map_err(|_| invalid())?;
    journal.expected_bytes = content;
    if journal.schema != SCHEMA
        || !name_pattern(&journal.name)
        || !token(&journal.old_token)
        || !token(&journal.new_token)
        || journal.old_token == journal.new_token
        || path.file_name().and_then(|value| value.to_str())
            != Some(&format!("{}.json", journal.old_token))
        || !matches!(journal.phase.as_str(), "launching" | "ready" | "published")
        || !journal.started_at.is_finite()
        || journal.old_directory_device == 0
        || journal.old_directory_inode == 0
        || journal.new_directory_device == 0
        || journal.new_directory_inode == 0
        || !valid_digest(&journal.old_record_sha256)
        || !valid_digest(&journal.stopped_record_sha256)
        || journal
            .ready_record_sha256
            .as_deref()
            .is_some_and(|value| !valid_digest(value))
        || (journal.phase != "launching" && journal.ready_record_sha256.is_none())
        || journal.fresh.as_ref().is_some_and(|fresh| {
            !valid_metadata_text(&fresh.session)
                || fresh.notice.as_deref().is_some_and(str::is_empty)
        })
        || !journal.proof.valid()
    {
        return Err(invalid());
    }
    Ok(journal)
}

pub(super) fn journals(registry: &Path) -> Result<Vec<Journal>> {
    let directory = registry.join(".revives");
    match fs::symlink_metadata(&directory) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(fail(error.to_string())),
        Ok(_) => {}
    }
    agent::validate_private_directory(&directory, "revive journal directory", false)?;
    let mut paths = fs::read_dir(&directory)
        .map_err(|error| fail(error.to_string()))?
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|error| fail(error.to_string()))?;
    paths.sort();
    let mut names = BTreeSet::new();
    let mut result = Vec::new();
    for path in paths {
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("");
        if file_name.starts_with('.') {
            continue;
        }
        if token(file_name) && path.is_dir() {
            agent::validate_private_directory(&path, "revive operation directory", false)?;
            continue;
        }
        if !file_name.ends_with(".json") {
            return Err(fail("unexpected entry in revive journal directory"));
        }
        let journal = parse_journal(&path)?;
        if !names.insert(journal.name.clone()) {
            return Err(fail("multiple revive journals reserve the same name"));
        }
        result.push(journal);
    }
    Ok(result)
}

fn stopped_artifact(registry: &Path, journal: &Journal) -> Result<(AgentRecord, Vec<u8>)> {
    let operation = pin_directory(&operation_directory(registry, journal), &journal.name)?;
    let bytes = artifact_bytes(&operation, "stopped.json")?;
    if digest(&bytes) != journal.stopped_record_sha256 {
        return Err(fail("prepared stopped revive record changed"));
    }
    let record = match nested::decode_bytes(&bytes, &operation.path.join("stopped.json")) {
        Some(record) => record?,
        None => serde_json::from_slice(&bytes)
            .map_err(|_| fail("invalid prepared stopped revive record"))?,
    };
    record.validate_loaded(&operation.path.join("stopped.json"), &journal.name)?;
    // The stopped record is the old generation stopped: for a missing
    // proof its anchors are the proof's anchors, and the same holds
    // for an idle-shell proof naming the stopped record's own pane
    // (the recorded-pane proof). Only an idle-shell proof naming a
    // different pane may be an orphan candidate (#2882), which the
    // stopped record never held; there the token and the pinned
    // digest above bind the artifact to this journal.
    let binds_anchors = journal.proof.kind == "missing"
        || record.pane_id.as_deref() == Some(&journal.proof.pane_id);
    if record.token != journal.old_token
        || record.lifecycle != "stopped"
        || (binds_anchors
            && (record.pane_id.as_deref() != Some(&journal.proof.pane_id)
                || record.tab_id.as_deref() != Some(&journal.proof.tab_id)
                || record.workspace_id.as_deref() != Some(&journal.proof.workspace_id)
                || !same_directory(&record.cwd, &journal.proof.cwd)))
    {
        return Err(fail(
            "prepared stopped revive record does not match its journal",
        ));
    }
    Ok((record, bytes))
}

/// Whether a directory read now is the directory a revive journal pinned.
///
/// Only the inode is compared: `st_dev` is not stable for the same filesystem
/// across a reboot or remount (btrfs assigns anonymous device numbers per
/// mount), so a journal written before a reboot otherwise never matches the
/// directory it pinned and every revive in the registry is refused.
///
/// Dropping the device is safe against a different directory reusing the
/// inode because the inode only locates the directory; it does not identify
/// the generation. Every comparison through this helper also requires the
/// pinned generation token, and, where the journal recorded one, the exact
/// record bytes or their SHA-256 (the remaining sites check the digest in
/// the same refusal). A reused inode on another filesystem would therefore
/// also have to hold a record carrying the pinned token and digest, which
/// is the pinned generation itself, not a stand-in for it. Checks within a
/// single run keep comparing device and inode together, where the device
/// cannot have changed.
fn same_journal_directory(inode: u64, journal_inode: u64) -> bool {
    inode == journal_inode
}

/// Each pending revive's (old, staged) generations, digest-checked (#2731).
pub(super) fn pending_claim_record_pairs(
    registry: &Path,
) -> Result<Vec<(AgentRecord, AgentRecord)>> {
    let mut result = Vec::new();
    for journal in journals(registry)? {
        stopped_artifact(registry, &journal)?;
        let archive = registry
            .join("archive")
            .join(format!("{}-{}", journal.name, journal.old_token));
        let archived = match fs::symlink_metadata(&archive) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(fail(error.to_string())),
        };
        let old_path = if archived {
            archive
        } else {
            agent_queue::registry::directory(registry, &journal.name)
                .map_err(|error| fail(error.to_string()))?
        };
        let (old_directory, old, old_bytes) = read_record_at(&old_path, &journal.name)?;
        let old_digest = digest(&old_bytes);
        if old.token != journal.old_token
            || !same_journal_directory(old_directory.inode, journal.old_directory_inode)
            || ![
                journal.old_record_sha256.as_str(),
                journal.stopped_record_sha256.as_str(),
            ]
            .contains(&old_digest.as_str())
            || (archived && old_digest != journal.stopped_record_sha256)
        {
            return Err(fail(
                "old revive generation changed while reserving identities",
            ));
        }
        let candidate = operation_directory(registry, &journal).join("new");
        let candidate = match fs::symlink_metadata(&candidate) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                agent_queue::registry::directory(registry, &journal.name)
                    .map_err(|error| fail(error.to_string()))?
            }
            Err(error) => return Err(fail(error.to_string())),
            Ok(_) => candidate,
        };
        let (pinned, record, bytes) = read_record_at(&candidate, &journal.name)?;
        if !same_journal_directory(pinned.inode, journal.new_directory_inode)
            || record.token != journal.new_token
            || journal
                .ready_record_sha256
                .as_ref()
                .is_some_and(|expected| expected != &digest(&bytes))
        {
            return Err(fail("pending revive generation changed"));
        }
        result.push((old, record));
    }
    Ok(result)
}

/// Pending generations reserve their old and staged anchors even after a failed launch.
pub(super) fn pending_claim_records(registry: &Path) -> Result<Vec<AgentRecord>> {
    Ok(pending_claim_record_pairs(registry)?
        .into_iter()
        .flat_map(|(old, staged)| [old, staged])
        .collect())
}

struct LaunchPlan {
    options: StartOptions,
    arguments: Vec<String>,
    native: NativeSession,
    /// `native` was minted by this plan for a Muse record naming no
    /// usable conversation (#741), so a later plan mints another. Only a
    /// launched candidate makes such an id durable; a dry run must
    /// not name it (#1603 agentctl-orphaned-harness).
    ephemeral_native: bool,
    /// The fresh conversation this plan starts, when it starts one.
    fresh: Option<FreshStart>,
    project_workspace: Option<String>,
    slot_command: Option<String>,
    relay_command: Option<String>,
    relay_executable: Option<String>,
    /// The record rebuilt from its profile's current definition, when the
    /// revive refreshed one (#1928): the candidate takes its model, effort
    /// and environment names, and the new launch spec records its argv.
    refreshed: Option<AgentRecord>,
    /// The discovered project root replacing a self-referential recorded
    /// `slot_project` (#1140); written into the candidate and its spec.
    healed_slot_project: Option<String>,
}

/// The conversation the record itself names, with no discovery:
/// `None` when it names none a revive may resume. A plan document
/// names this, or a pin a plan or candidate already chose, never a
/// session it discovered for the document alone.
fn conversation_from_record(record: &AgentRecord) -> Result<Option<NativeSession>> {
    if !record.session_asserted()
        && (record.session_agent.is_some() != record.session_value.is_some()
            || record
                .session_agent
                .as_deref()
                .is_some_and(|agent| agent != record.harness))
    {
        return Err(fail(
            "recorded native conversation provider is incomplete or conflicts with the harness",
        ));
    }
    let native = record
        .native_session
        .clone()
        .or_else(|| {
            record
                .resume
                .as_deref()
                .map(|value| NativeSession::new(&record.harness, value, "asserted"))
        })
        .or_else(|| {
            record.observed_session_value().map(|value| {
                NativeSession::new(
                    record.session_agent.as_deref().unwrap_or(&record.harness),
                    value,
                    "observed",
                )
            })
        })
        .or_else(|| record.effective_native_session());
    if native
        .as_ref()
        .is_some_and(|native| !native.valid_for(record))
    {
        return Err(fail("record has contradictory native conversation IDs"));
    }
    Ok(native)
}

/// Whether a recorded-only revive has a session it may resume
/// (#2731 on #1603): a selectable recorded conversation, resume and
/// pair included, never a sole goal pin or wrapper session, so the
/// gate cannot pass a record into the discovery it refuses.
fn has_recorded_conversation(record: &AgentRecord) -> bool {
    conversation_from_record(record).is_ok_and(|native| native.is_some())
}

fn conversation(record: &AgentRecord, pinned: Option<&str>) -> Result<NativeSession> {
    if let Some(native) = conversation_from_record(record)? {
        return Ok(native);
    }
    // #2124: discovery on disk is the last resort, and several sessions
    // naming this cwd are never guessed between, for every harness: the
    // newest Codex rollout or Claude transcript in a shared cwd is as
    // likely another seat's as this record's.
    let mut many: Vec<SessionCandidate> = Vec::new();
    let mut discovered = |found: SessionDiscovery| match found {
        SessionDiscovery::One(native) => Some(native),
        SessionDiscovery::Many(candidates) => {
            many = candidates;
            None
        }
        SessionDiscovery::None => None,
    };
    // A plan or candidate pin (#1603 agentctl-orphaned-harness)
    // replaces discovery only here: a recorded conversation and
    // the provider check above still decide first.
    let native = pinned
        .map(|value| NativeSession::new(&record.harness, value, "observed"))
        .or_else(|| discovered(discover_claude_session(&claude_config_roots(), record)))
        .or_else(|| discovered(discover_codex_session(record)))
        .or_else(|| discovered(discover_muse_session(record)))
        .ok_or_else(|| {
            if !many.is_empty() {
                let described = many
                    .iter()
                    .map(SessionCandidate::describe)
                    .collect::<Vec<_>>()
                    .join("; ");
                return fail(format!(
                    "record has no native conversation ID: {} {} sessions name its cwd, and agentctl does not guess which one is its own: {described}; name yours with `agentctl bind-session {} <id>` or `agentctl anchor {} --replace --session-id <id>`",
                    many.len(),
                    record.harness,
                    record.name,
                    record.name
                ));
            }
            match record
                .extra
                .get(NATIVE_SESSION_UNKNOWN)
                .and_then(|note| note["reason"].as_str())
            {
                Some(reason) => fail(format!(
                    "record has no native conversation ID: {reason}; name it with `agentctl bind-session {} <id>`",
                    record.name
                )),
                None => fail("record has no native conversation ID"),
            }
        })?;
    if !native.valid_for(record) {
        return Err(fail("record has contradictory native conversation IDs"));
    }
    Ok(native)
}

/// Remove only the structured selector whose provenance is recorded.
fn policy_arguments(record: &AgentRecord, native: &NativeSession) -> Result<Vec<String>> {
    let mut arguments = record.arguments.clone();
    let selector = match record.harness.as_str() {
        "claude" if record.resume.is_some() => {
            Some(vec!["--resume".to_owned(), native.value.clone()])
        }
        "claude" if arguments.first().map(String::as_str) == Some("--session-id") => {
            Some(vec!["--session-id".to_owned(), native.value.clone()])
        }
        "codex" if record.resume.is_some() => Some(vec!["resume".to_owned(), native.value.clone()]),
        _ => None,
    };
    if let Some(selector) = selector {
        if !arguments.starts_with(&selector) {
            return Err(fail(
                "recorded conversation selector does not match launch arguments",
            ));
        }
        arguments.drain(..selector.len());
    }
    if record.harness == "muse" && record.resume.is_some() {
        let selector = ["resume".to_owned(), native.value.clone()];
        if !arguments.ends_with(&selector) {
            return Err(fail(
                "recorded Muse resume selector does not match launch arguments",
            ));
        }
        arguments.truncate(arguments.len() - selector.len());
    }
    if record.harness == "claude"
        && arguments
            .iter()
            .any(|argument| claude_conversation_selector(argument))
    {
        return Err(fail(
            "recorded Claude arguments contain an unstructured conversation selector",
        ));
    }
    Ok(arguments)
}

/// The record key that asks the next revive to start a fresh conversation instead of resuming
/// the recorded one (#686 agent-turnover): `{"schema", "session", "reason"}`. It lives in the
/// dead record, so a revive interrupted and finished later still starts the same fresh
/// conversation; the revived record does not carry it.
pub(super) const FRESH_REVIVE: &str = "fresh_revive";
const FRESH_REVIVE_SCHEMA: &str = "agentctl-fresh-revive/v1";

/// How long a restart waits, once the pane shows its shell, for the exited harness process to
/// end by itself before ending its tree (#1023).
#[cfg(not(test))]
const HARNESS_EXIT_GRACE: Duration = Duration::from_secs(10);
#[cfg(test)]
const HARNESS_EXIT_GRACE: Duration = Duration::from_millis(300);

/// The fresh conversation (session, reason) a record asks its next revive to start.
pub(super) fn fresh_revive(record: &AgentRecord) -> Option<(String, String)> {
    let marker = record
        .extra
        .get(FRESH_REVIVE)
        .filter(|marker| marker["schema"] == FRESH_REVIVE_SCHEMA)?;
    let session = marker["session"]
        .as_str()
        .filter(|session| valid_metadata_text(session))?;
    Some((
        session.to_owned(),
        marker["reason"].as_str().unwrap_or_default().to_owned(),
    ))
}

/// The replace brief a fresh mark names, when it names one. An
/// older mark hasn't got the field; the standing switch journal
/// answers for those, in `finish_revive`.
fn fresh_revive_brief_id(record: &AgentRecord) -> Option<String> {
    fresh_revive(record)?;
    record.extra.get(FRESH_REVIVE)?["brief_id"]
        .as_str()
        .filter(|id| agent_queue::queue::validate_message_id(id).is_ok())
        .map(str::to_owned)
}

fn fresh_start_from_mark(record: &AgentRecord) -> Option<FreshStart> {
    fresh_revive(record).map(|(session, reason)| FreshStart {
        session,
        reason,
        notice: None,
        brief_id: fresh_revive_brief_id(record),
        unknown: Default::default(),
    })
}

/// The mark's fresh start for a journal that carries no `fresh`
/// field, when the candidate doesn't prove itself resumed. An
/// older Rust journal needs this fallback, since its candidate
/// really did start on the mark; a journal the Python edition
/// wrote before it learned to refuse a mark doesn't, because
/// that candidate resumed the old conversation and teaching it
/// as fresh would supersede its queue. An asserted selector
/// naming another conversation is the proof either way. A fresh
/// harness that mints its own ids asserts nothing, so its
/// observed session or its silence still counts as fresh.
fn fresh_start_for_candidate(old: &AgentRecord, candidate: &AgentRecord) -> Option<FreshStart> {
    let fresh = fresh_start_from_mark(old)?;
    let asserted = candidate
        .native_session
        .as_ref()
        .filter(|native| native.source == "asserted")
        .map(|native| native.value.as_str())
        .or_else(|| {
            candidate
                .native_session
                .is_none()
                .then_some(candidate.resume.as_deref())
                .flatten()
        });
    asserted
        .is_none_or(|session| session == fresh.session)
        .then_some(fresh)
}

/// The conversation a revive starts: a requested fresh one, else the recorded one.
fn revive_conversation(record: &AgentRecord, pinned: Option<&str>) -> Result<NativeSession> {
    match fresh_revive(record) {
        Some((session, _)) => Ok(NativeSession::new(&record.harness, &session, "asserted")),
        None => recorded_conversation(record, pinned),
    }
}

/// Refuse an `action` whose record names more than one conversation
/// (#1603 agentctl-orphaned-harness), naming every field and id.
pub(super) fn refuse_recorded_session_disagreement(
    record: &AgentRecord,
    action: &str,
) -> Result<()> {
    match record.session_disagreement() {
        Some(recorded) => Err(fail(format!(
            "refusing to {action} {:?}: its recorded sessions disagree ({}), and agentctl \
             will not choose between them; correct the record so every field names the \
             intended conversation, then {action} again",
            record.name,
            recorded
                .iter()
                .map(|(field, value)| format!("{field} {value:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ))),
        None => Ok(()),
    }
}

/// Refuse a new revive, or a restart that relaunches through one,
/// whose record names more than one conversation (#1603
/// agentctl-orphaned-harness). An explicit fresh revive resumes none
/// of them, so it passes. This stays out of
/// [`recorded_conversation`]: candidate checking for a journal already
/// launched must keep verifying the conversation that launch chose.
fn refuse_session_disagreement(record: &AgentRecord, action: &str) -> Result<()> {
    if fresh_revive(record).is_some() {
        return Ok(());
    }
    refuse_recorded_session_disagreement(record, action)
}

/// The conversation a revive resumes: the launch spec's, else the
/// record's own. A top field naming the spec's conversation keeps
/// its own provenance. Otherwise, when the record fallback names
/// that conversation, the pin carries exactly an unpinned row's
/// provenance (#1603 agentctl-orphaned-harness); only when the
/// fallback names another conversation or none does the spec's
/// mapped source decide, so the spec's value still verifies a
/// journal already launched.
fn recorded_conversation(record: &AgentRecord, pinned: Option<&str>) -> Result<NativeSession> {
    match record.launch_spec_native_session() {
        Some(spec) => Ok(match &record.native_session {
            Some(native) if native.value == spec.value => native.clone(),
            _ => conversation_from_record(record)
                .ok()
                .flatten()
                .filter(|native| native.value == spec.value)
                .unwrap_or(spec),
        }),
        None => conversation(record, pinned),
    }
}

/// agentctl launches the replacement itself, so a revived adopted agent is owned.
fn revived_adapter(record: &AgentRecord) -> &str {
    match record.adapter.as_str() {
        "herdr-foreign" => "herdr",
        "tmux-foreign" => "tmux",
        _ => &record.adapter,
    }
}

/// The recorded spec's argument vector, if the record has a spec.
fn spec_arguments(record: &AgentRecord) -> Option<Vec<String>> {
    record.launch_spec.as_ref().map(|spec| {
        spec["argv"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect()
    })
}

/// `argv` (program first) with the record's declared model and effort
/// (#1396): a `set-model`/`set-effort` recorded after launch wins over the
/// arguments the launch spec captured.
fn with_declared_overrides(record: &AgentRecord, argv: Vec<String>) -> Result<Vec<String>> {
    // No override recorded after launch: replay the spec exactly.
    if record.model_override.is_none() && record.reasoning_effort.is_none() {
        return Ok(argv);
    }
    let declared_model = record.declared_model();
    let effort_args =
        crate::profiles::reasoning_arguments(&record.harness, record.reasoning_effort.as_deref())?;
    // Substitute in place, so a replay and its candidate keep one order.
    let mut out: Vec<String> = Vec::new();
    let mut model_seen = false;
    let mut effort_seen = false;
    let mut iter = argv.into_iter();
    while let Some(argument) = iter.next() {
        if argument == "--model" {
            let _ = iter.next();
            if let Some(model) = &declared_model {
                if !model_seen {
                    out.extend(["--model".to_owned(), model.clone()]);
                }
                model_seen = true;
            }
        } else if let Some(value) = argument.strip_prefix("--model=") {
            let _ = value;
            if let Some(model) = &declared_model {
                if !model_seen {
                    out.push(format!("--model={model}"));
                }
                model_seen = true;
            }
        } else if matches!(argument.as_str(), "--effort" | "--reasoning-effort") {
            let flag = argument.clone();
            let _ = iter.next();
            if !effort_seen && !effort_args.is_empty() {
                if effort_args.len() == 2 && effort_args[0].starts_with("--") {
                    out.extend([flag, effort_args[1].clone()]);
                } else {
                    out.extend(effort_args.iter().cloned());
                }
                effort_seen = true;
            }
        } else if argument.starts_with("--effort=") || argument.starts_with("--reasoning-effort=") {
            if !effort_seen && effort_args.len() == 2 {
                let flag = argument.split('=').next().unwrap_or("--effort");
                out.push(format!("{flag}={}", effort_args[1]));
                effort_seen = true;
            }
        } else if argument == "--config" {
            match iter.next() {
                Some(value) if value.starts_with("model_reasoning_effort=") => {
                    if !effort_seen && effort_args.len() == 2 {
                        out.extend(["--config".to_owned(), effort_args[1].clone()]);
                        effort_seen = true;
                    }
                }
                Some(value) => {
                    out.push(argument);
                    out.push(value);
                }
                None => out.push(argument),
            }
        } else {
            out.push(argument);
        }
    }
    if !model_seen {
        if let Some(model) = &declared_model {
            out.extend(["--model".to_owned(), model.clone()]);
        }
    }
    if !effort_seen {
        out.extend(effort_args);
    }
    Ok(out)
}

/// The exact harness arguments a revive of `record` launches, and
/// so the arguments its candidate must carry. `fresh` is the attempt's
/// fresh session from its journal (owner 358), which an auto-fresh
/// Muse revive needs here: no mark stands on its old record, so
/// reading only the mark expected a `resume` selector the fresh
/// launch never carried, and every auto-fresh candidate failed
/// verification as unpinned.
fn expected_arguments(
    record: &AgentRecord,
    pinned: Option<&str>,
    fresh: Option<&str>,
) -> Result<Vec<String>> {
    if let Some(session) = fresh
        .map(str::to_owned)
        .or_else(|| fresh_revive(record).map(|(session, _)| session))
    {
        if let Some(argv) = spec_arguments(record) {
            let argv = launch_spec::fresh_arguments(&record.harness, &argv, &session)?;
            return with_declared_overrides(record, argv);
        }
        // A fresh Muse with no recorded conversation has no selector to strip (#741).
        let recorded = match recorded_conversation(record, pinned) {
            Ok(native) => native,
            Err(_error) if record.harness == "muse" => {
                NativeSession::new("muse", &session, "asserted")
            }
            Err(error) => return Err(error),
        };
        let policy = policy_arguments(record, &recorded)?;
        return fresh_selector(&record.harness, policy, &session);
    }
    let native = recorded_conversation(record, pinned)?;
    if let Some(argv) = spec_arguments(record) {
        let argv = launch_spec::replay_arguments(&record.harness, &argv, &native.value)?;
        return with_declared_overrides(record, argv);
    }
    let policy = policy_arguments(record, &native)?;
    Ok(if record.harness == "muse" {
        policy
            .into_iter()
            .chain(["resume".to_owned(), native.value.clone()])
            .collect()
    } else {
        [
            if record.harness == "claude" {
                "--resume"
            } else {
                "resume"
            }
            .to_owned(),
            native.value.clone(),
        ]
        .into_iter()
        .chain(policy)
        .collect()
    })
}

/// `arguments` with the selector that starts the fresh conversation `session` in front.
fn fresh_selector(harness: &str, arguments: Vec<String>, session: &str) -> Result<Vec<String>> {
    crate::harness::adapter(harness)
        .and_then(|adapter| adapter.fresh_arguments(arguments, session))
        .ok_or_else(|| {
            fail(format!(
                "{harness} cannot be started on a conversation ID agentctl chooses, so it cannot be revived fresh"
            ))
        })
}

/// The project's configured wrkslots, unless `AGENTCTL_WRKSLOTS_BIN` already names one:
/// the `wrkslots` key of profiles.json, else the team folder's `bin/wrkslots` (#742).
/// PATH is never consulted: a non-login shell's PATH silently hung restore for 300 s.
///
/// A nonempty variable blocks this entirely, even one that resolves to
/// nothing. A bare `AGENTCTL_WRKSLOTS_BIN=wrkslots` is a caller naming a
/// slot manager agentctl won't look up, and answering with the team's
/// copy instead would run a manager nobody asked for while the warning
/// claimed the variable was ignored.
pub(super) fn configured_wrkslots(registry: &Path) -> Result<Option<PathBuf>> {
    if std::env::var_os(WRKSLOTS_BIN_ENV).is_some_and(|value| !value.is_empty()) {
        return Ok(None);
    }
    if let Some(configured) = crate::profiles::wrkslots_for_registry(registry)? {
        // profiles.json already requires an absolute path, so the
        // directory goes unused; the spelling still comes back through
        // the one helper, with `.` dropped and `..` kept.
        return Ok(Some(crate::units::absolute_from(
            Path::new("/"),
            Path::new(&configured),
        )));
    }
    // The team folder is only as absolute as the registry it came from,
    // and a registry is routinely spelled `.agentctl`. The slot manager
    // runs in the project directory, so a `bin/wrkslots` judged there
    // names the project's copy rather than the team's.
    let team = registry
        .parent()
        .map(|root| root.join("bin").join("wrkslots"))
        .and_then(|candidate| crate::units::absolute_from_current_dir(&candidate));
    Ok(team.filter(|candidate| fs::metadata(candidate).is_ok_and(|metadata| metadata.is_file())))
}

fn validate_census(panes: &[Pane]) -> Result<()> {
    let mut ids = BTreeSet::new();
    if panes.iter().any(|pane| {
        !valid_metadata_text(&pane.pane_id)
            || !valid_metadata_text(&pane.tab_id)
            || !valid_metadata_text(&pane.workspace_id)
            || !ids.insert(pane.pane_id.as_str())
    }) {
        return Err(fail("pane census is incomplete or ambiguous"));
    }
    Ok(())
}

/// An exit drops the harness's own queued UI inputs (Muse's `◆ Queued
/// input`, Codex's queued follow-ups, Claude Code's queued messages):
/// they live in the TUI, not in agentctl's queue, and no resume replays
/// them (#2045 agentctl-muse-phantom-background-send, traced on a live
/// lane whose restart silently dropped one). Before any exit, read the
/// pane and refuse while any are present, naming each entry's first
/// line; only an explicit discard proceeds, and the caller records
/// what was discarded. A screen that cannot be read, or that shows a
/// queued block this read cannot parse, refuses too (fail closed).
pub(super) fn check_queued_ui_input(
    agent_name: &str,
    harness: &str,
    screen: &str,
    discard: bool,
    discarded: &mut Vec<String>,
) -> Result<()> {
    if screen.trim().is_empty() {
        return Err(fail(format!(
            "'{agent_name}' pane screen could not be read before exit, so its queued UI input cannot be checked; nothing was exited"
        )));
    }
    if harness == "muse"
        && screen.contains("◆ Queued input")
        && crate::turn_state::read_screen(screen).queued == 0
    {
        return Err(fail(format!(
            "'{agent_name}' shows a Muse queued-input block this read cannot parse; refusing to exit and drop it unrecorded — inspect the pane with `agentctl read {agent_name}`"
        )));
    }
    let entries = crate::turn_state::queued_ui_entries(screen);
    if entries.is_empty() {
        return Ok(());
    }
    if discard {
        discarded.extend(entries);
        return Ok(());
    }
    let named = entries
        .iter()
        .map(|entry| format!("  - {entry}"))
        .collect::<Vec<_>>()
        .join("\n");
    Err(fail(format!(
        "'{agent_name}' has {} queued UI input(s) its harness has not submitted, and exiting drops them without replay:\n{named}\nLet them submit, or have the human or coordinator confirm each is stale and rerun with --discard-queued-input (what was discarded is then recorded)",
        entries.len()
    )))
}

/// A composer draft is not queued UI input, but `/exit` would be
/// glued onto it and Enter would submit both (#3090). The watcher
/// sweep's reader recognises Muse, Claude Code and Codex composers;
/// agy draws no composer this read knows, and an unrecognised screen
/// names no draft. A person's draft is described, never quoted.
fn check_composer_draft(agent_name: &str, harness: &str, screen: &str) -> Result<()> {
    let (_, draft, _) = crate::agent_watch::editor_draft(harness, screen);
    match draft {
        Some(draft) => Err(fail(format!(
            "'{agent_name}' has an unsubmitted composer draft ({}), and exiting would submit it with /exit attached; submit or clear the draft first; nothing was exited",
            draft.describe()
        ))),
        None => Ok(()),
    }
}

/// What an exit recorded before it typed `/exit`: queued UI inputs an
/// explicit discard dropped, and — for a restart, `Some` — the
/// background panel items an explicit `--stop-background-tasks`
/// stopped. The gentle shutdown passes `None`: it has no such flag
/// and its contract is unchanged (#2838 agentctl-model-failure-idle).
#[derive(Default)]
struct ExitNotes {
    discarded_queued_input: Vec<String>,
    stopped_background_items: Option<Vec<String>>,
}

/// What a caller does with the prompts queued at one exit poll,
/// each named by its queue id and queueing time (#3137).
type OnPending<'a> = &'a dyn Fn(&[(String, Option<u64>)]) -> Result<()>;

/// A severing replace's departure preparation, threaded through the
/// exit loop because its seam can't be the before-exit hook: that hook
/// runs under the lifecycle lock, while preparation wants binding
/// before any lifecycle lock. The loop therefore judges before it
/// moves anything, and these are the moments it offers.
struct ExitPreparation<'a> {
    /// After the wait, without the lifecycle lock: the pure judgement
    /// and, when it allows it, the preparation. `false` sends the
    /// attempt back to the wait before anything is prepared, which is
    /// what a `FinishFirst` arrival between the wait and the judgement
    /// means.
    before_lock: &'a dyn Fn() -> Result<bool>,
    /// The locked proof found work, with the lifecycle lock still held:
    /// remove only this attempt's marker before the re-wait, since a
    /// marker standing through a long wait would refuse delegates for a
    /// lane that's plainly working.
    locked_proof_failed: &'a dyn Fn() -> Result<()>,
    /// The final idle and queue proof stands, under the lock: require
    /// this attempt's nonce beside its token.
    final_proof: &'a dyn Fn() -> Result<()>,
    /// What a timeout names beside the last status: the reports every
    /// attempt moved, with each nonce kept straight.
    timeout_note: &'a dyn Fn() -> String,
}

/// A restart stops the items of Muse's terminals panel — running
/// shells, watching monitors, live sub-agents, and any unrecognised
/// non-finished row — and no resume re-arms them
/// (#2838 agentctl-model-failure-idle). Before any exit, capture the
/// panel's named items and refuse naming each; only
/// `--stop-background-tasks` proceeds, and the caller records what was
/// stopped in the restart journal, report, and re-arm notice. A
/// collapsed `+N` row is named as unnamed rather than dropped
/// silently. Claude Code's screen counts shells and agents without
/// naming them, so its own exit dialog stays the gate there; Codex and
/// agy draw no panel this read knows.
fn check_background_panel(
    agent_name: &str,
    harness: &str,
    screen: &str,
    stop: bool,
    stopped: &mut Vec<String>,
) -> Result<()> {
    if harness != "muse" {
        return Ok(());
    }
    let items: Vec<String> = crate::harness::muse::background_items(screen)
        .iter()
        .map(crate::harness::muse::BackgroundItem::label)
        .collect();
    if items.is_empty() {
        return Ok(());
    }
    if stop {
        stopped.extend(items);
        return Ok(());
    }
    let named = items
        .iter()
        .map(|item| format!("  - {item}"))
        .collect::<Vec<_>>()
        .join("\n");
    Err(fail(format!(
        "'{agent_name}' has background items in its Muse panel, and exiting stops them:\n{named}\nFinish or stop them, or rerun with --stop-background-tasks when the agent confirms they are stale (what was stopped is then recorded in the restart report and re-arm notice); nothing was exited"
    )))
}

/// What a replace does with prompts still queued for the old task
/// (#3137 agentctl-replace-new-task). The default refuses, because those
/// prompts must neither contaminate the new context nor vanish silently.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ReplacePending {
    /// Refuse while any prompt waits, listing each id and its age.
    #[default]
    Refuse,
    /// Set them aside untyped in `cancelled/`, with the reason recorded.
    Cancel,
    /// Wait while the old session drains its own queue, then goes idle.
    FinishFirst,
}

/// One `agentctl replace` (#3137): the brief a fresh session starts with,
/// and how that session should launch. The sender header rides beside the
/// brief, because the first prompt opens with it and the replace preamble
/// follows it.
#[derive(Clone, Debug)]
pub struct ReplaceOptions {
    /// The new task's brief, exactly as the caller wrote it.
    pub brief: String,
    /// The rendered sender header line the first prompt opens with.
    pub sender_header: String,
    /// A handoff the caller already has; discard is the default.
    pub handoff: Option<String>,
    /// A local interactive profile for the new session, same harness or
    /// not. Without one, the recorded profile and per-agent overrides stay.
    pub profile: Option<String>,
    /// A model override for the new session.
    pub model: Option<String>,
    /// A reasoning-effort override for the new session.
    pub effort: Option<String>,
    /// What the lane is for now; the brief's first line is the default.
    pub purpose: Option<String>,
    /// What happens to prompts queued for the old task.
    pub pending: ReplacePending,
    /// Wait for the running turn to end. Without it, and without
    /// `force`, a lane that isn't already idle refuses: replace is for
    /// finished lanes lying around, not for work in flight.
    pub when_idle: bool,
    /// Interrupt a running turn, stop its background items and discard
    /// its queued UI input. Prompts in agentctl's queue still need their
    /// own policy, because they're other senders' work.
    pub force: bool,
    /// How long that wait may run.
    pub wait_idle: Duration,
    /// The fresh harness's startup deadline.
    pub startup_timeout: Duration,
    /// Stop background items the exit would otherwise refuse on.
    pub stop_background_tasks: bool,
    /// Discard queued UI inputs the exit would drop without replay.
    pub discard_queued_input: bool,
    /// Keep the former tokens, so chat bindings and management edges
    /// still route to the new session. That's a deviation from deleting
    /// and starting new, which is why it isn't the default (#3137).
    pub keep_bindings: bool,
    /// The new lane's name. Unrelated work should always pass one, with
    /// the harness prefix the fresh session deserves.
    pub new_name: Option<String>,
    /// What the rename does with active chat bindings; refusing is the
    /// default, exactly as a plain rename does.
    pub bindings: RenameBindings,
    /// The caller inspected the pane after the teaching or the
    /// brief was cancelled, failed or lost, so the journal may
    /// close (#3137). One inspection covers the pair, since an
    /// older build's brief needed a separate teaching in front of
    /// it and either filing alone kept the journal owed.
    pub brief_inspected: bool,
    /// Keep the checkout as it is, rather than recycling the slot.
    pub keep_checkout: bool,
    /// The new task's slug, for the slot and its default branch.
    pub task: Option<String>,
    /// Per-repository base refs, as `REPO=REF`.
    pub bases: Vec<String>,
    /// Per-repository branch names, as `REPO=BRANCH`.
    pub branches: Vec<String>,
    /// An exact record generation, when the caller wants the guard.
    pub expected_token: Option<String>,
    /// A caller-supplied id for the brief; derived from the fresh session
    /// when absent, so a rerun queues nothing twice.
    pub message_id: Option<String>,
}

/// The harness a lane name's prefix claims, when it claims one. Fresh
/// lanes are harness-prefixed by convention, so a replace that changes
/// harness can leave a prefix that lies.
fn prefixed_harness(name: &str) -> Option<&'static str> {
    ["mu-", "cl-", "cx-", "agy-"]
        .iter()
        .zip(["muse", "claude", "codex", "agy"])
        .find(|(prefix, _)| name.starts_with(*prefix))
        .map(|(_, harness)| harness)
}

/// The warning a replace owes when the name's prefix no longer matches
/// the harness it starts, or `None` when it still tells the truth.
fn prefix_warning(name: &str, harness: &str) -> Option<String> {
    let claimed = prefixed_harness(name)?;
    (claimed != harness).then(|| {
        format!(
            "{name} now runs {harness}, so its harness prefix no longer matches; \
             pass --name with the right prefix next time, or rename it now"
        )
    })
}

// Whether a restart journal is `lane`'s own, by the claim's rule:
// it names the lane, or it's a handoff whose rename already
// happened and whose new name the lane now answers to. Nothing
// earlier may name another lane, so a planned replace targeting
// this lane as its `new_name` stays a stranger's however closely
// the caller's flags match the choices it recorded.
fn restart_journal_names_lane(doc: &Value, lane: &str) -> bool {
    doc["name"].as_str() == Some(lane)
        || (doc["phase"] == "handoff" && doc["replace"]["new_name"].as_str() == Some(lane))
}

// Exactly the restart journal one operation proved its own, byte
// for byte, which is the only journal a debt amendment may settle
// beside.
//
// A path alone proved nothing here. The loose switch reader also
// matches another lane's planned replace when this lane is its
// `new_name`, and the claim doesn't reject that stranger until it
// has built a target; exempting the path first let the debt
// amendment rejudge and save the pinned record as owner, and only
// then did the claim refuse the operation. This carries the bytes
// the caller judged, and the amendment exempts the path only
// while those exact bytes still stand there, rechecked under its
// own locks. A journal that finished, moved on, or was replaced
// in between therefore wins again as an ordinary standing
// journal.
struct OwnRestartJournal {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl OwnRestartJournal {
    /// The exemption for `bytes` at `path`, when they decode as a
    /// restart journal in a phase the strict reader knows and that
    /// journal is `lane`'s own. Anything else earns no exemption,
    /// so the strict reader in the amendment still gets to refuse
    /// a malformed journal by name.
    fn proved(path: &Path, lane: &str, bytes: Vec<u8>) -> Option<Self> {
        let doc: Value = serde_json::from_slice(&bytes).ok()?;
        (doc["schema"] == "agentctl-restart/v1"
            && matches!(
                doc["phase"].as_str(),
                Some("planned" | "exiting" | "exited" | "handoff")
            )
            && restart_journal_names_lane(&doc, lane))
        .then(|| Self {
            path: path.to_owned(),
            bytes,
        })
    }

    /// The journal standing at `own_restart` now, for a caller whose
    /// claim already proved or wrote it and whose own writes have
    /// since moved it on. The bytes are still captured here and
    /// still rechecked under the amendment's locks, so a journal a
    /// concurrent rerun advanced in between isn't exempted on the
    /// strength of the earlier claim alone.
    fn standing(own_restart: Option<&Path>, lane: &str) -> Option<Self> {
        let path = own_restart?;
        Self::proved(path, lane, fs::read(path).ok()?)
    }

    /// The path to exempt, while the proved bytes still stand there.
    fn standing_path(&self) -> Option<&Path> {
        (fs::read(&self.path).ok().as_deref() == Some(self.bytes.as_slice()))
            .then_some(self.path.as_path())
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    pub(super) fn resolve_recovery_target<D: AgentApi + ?Sized>(
        &self,
        client: &D,
        target: &Target,
        exclusion: Option<&CensusExclusion>,
        workspace_scope: Option<&str>,
    ) -> Result<AgentPaneInfo> {
        match exclusion.filter(|excluded| excluded.proof.reported_session_value.is_some()) {
            Some(exclusion) => agent::resolve_target(
                &RecoveryRouting {
                    manager: self,
                    delegate: client,
                    exclusion,
                    workspace_scope,
                },
                target,
            ),
            None => agent::resolve_target(client, target),
        }
    }

    pub(super) fn refuse_pending_revive_with_stop_advice(
        &self,
        names: &[&str],
        recovery: Option<&mut RecoveryAction>,
    ) -> Result<()> {
        if let Some(journal) = journals(&self.registry)?
            .into_iter()
            .find(|journal| names.contains(&journal.name.as_str()))
        {
            let for_stop = recovery.is_some();
            if let Some(recovery) = recovery {
                *recovery = RecoveryAction::Revive {
                    name: journal.name.clone(),
                    token: journal.old_token.clone(),
                };
            }
            return Err(fail(if for_stop {
                format!("revive of '{}' is incomplete", journal.name)
            } else {
                format!(
                    "revive of '{}' is incomplete; rerun `agentctl revive {} --expected-token {}`",
                    journal.name,
                    journal.name,
                    token_marker(&journal.old_token)
                )
            }));
        }
        Ok(())
    }

    /// Abandon a provably dead launching candidate so stop can retire
    /// the old generation (#3092). Live and unproven candidates remain.
    pub(super) fn abandon_dead_revive_for_stop(&self, agent_name: &str) -> Result<()> {
        let Some(journal) = journals(&self.registry)?
            .into_iter()
            .find(|journal| journal.name == agent_name)
        else {
            return Ok(());
        };
        if let Some(CandidateCheck::Dead(evidence)) = self.abandonable(&journal)? {
            self.abandon_revive(&journal, &evidence, true)?;
        }
        Ok(())
    }

    /// The environment a relaunch applies for `record` from its launch `profile`: the
    /// profile's entries, plus the Muse ultra gate agentctl synthesizes at start for an
    /// ultra effort (#1216), which the recorded names may carry without the profile's env.
    pub(super) fn relaunch_environment(
        record: &AgentRecord,
        profile: &crate::profiles::LaunchProfile,
    ) -> Vec<String> {
        let mut entries = profile.environment.clone();
        if record.harness == "muse"
            && record.reasoning_effort.as_deref() == Some("ultra")
            && !entries
                .iter()
                .any(|entry| entry.starts_with("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT="))
        {
            entries.push("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT=on".to_owned());
        }
        entries
    }

    /// Whether `entries` reconstruct `recorded` names: every recorded name is supplied,
    /// and the only extra name allowed is the synthesized Muse ultra gate.
    fn environment_reconstructs(
        record: &AgentRecord,
        entries: &[String],
        recorded: &[String],
    ) -> bool {
        let have: BTreeSet<String> = environment_names(entries).into_iter().collect();
        let want: BTreeSet<String> = recorded.iter().cloned().collect();
        want.is_subset(&have)
            && have.difference(&want).all(|name| {
                record.harness == "muse"
                    && record.reasoning_effort.as_deref() == Some("ultra")
                    && name == "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT"
            })
    }

    fn revive_launch_plan(
        &self,
        record: &AgentRecord,
        startup_timeout: Duration,
        reuse_pane: Option<String>,
        pinned: Option<&str>,
    ) -> Result<LaunchPlan> {
        if record.lifecycle != "running" {
            return Err(fail("record lifecycle is not running"));
        }
        if record.mode != "interactive"
            || record.backend != self.client.record_backend()
            || !matches!(
                record.adapter.as_str(),
                "herdr" | "herdr-pane" | "herdr-relay" | "herdr-foreign" | "tmux" | "tmux-foreign"
            )
            || !matches!(
                record.harness.as_str(),
                "claude" | "codex" | "muse" | "agy" | "pi"
            )
        {
            return Err(fail(
                "revive requires a local interactive Claude, Codex, Muse, agy, or Pi agent",
            ));
        }
        if record.is_foreign() && record.launch_spec.is_none() {
            return Err(fail(format!(
                "adopted record has no launch spec; while its harness runs, capture one with `agentctl anchor {} --replace`",
                record.name
            )));
        }
        if self.pending_move_destination(record)?.is_some() {
            return Err(fail("record has an incomplete move; finish the move first"));
        }
        if self
            .rename_journals()?
            .iter()
            .any(|journal| journal.names(&[&record.name]))
        {
            return Err(fail(
                "record has an incomplete rename; finish the rename first",
            ));
        }
        let cwd = fs::canonicalize(&record.cwd)
            .map_err(|_| fail("recorded starting directory is unavailable"))?;
        if !cwd.is_dir() || cwd != Path::new(&record.cwd) {
            return Err(fail("recorded starting directory changed"));
        }
        // Before this plan's profile refresh (#1603
        // agentctl-orphaned-harness): a refresh carries the spec's
        // session forward, so it can never resolve the disagreement.
        refuse_session_disagreement(record, "revive")?;
        if let Some(spec) = record.launch_spec.as_ref() {
            // Declared settings apply at the next natural restart or restore
            // (#1928, owner rule 319): a record started from a profile is
            // rebuilt from the profile's current definition, as
            // `start --resume` already is, instead of replaying the stored
            // arguments forever. A profile that can no longer be applied —
            // gone, or naming another harness, mode or a cloud launch —
            // refuses by name here rather than silently replaying stale
            // arguments; nothing about a running lane is restarted.
            if record.profile.is_some() {
                let (refreshed, _changed) = self.refreshed_from_profile(record)?;
                let refreshed_spec = refreshed
                    .launch_spec
                    .clone()
                    .ok_or_else(|| fail("refreshed launch profile has no launch spec"))?;
                let mut plan = self.spec_launch_plan(
                    &refreshed,
                    &refreshed_spec,
                    cwd,
                    startup_timeout,
                    reuse_pane,
                    pinned,
                )?;
                plan.refreshed = Some(refreshed);
                return Ok(plan);
            }
            return self.spec_launch_plan(record, spec, cwd, startup_timeout, reuse_pane, pinned);
        }
        // Muse with no recorded conversation starts fresh with a handoff brief (#741).
        // One choice (#1603 agentctl-orphaned-harness): a second
        // discovery could see a neighbour the first did not.
        let found = conversation(record, pinned);
        let auto_fresh_muse =
            record.harness == "muse" && fresh_revive(record).is_none() && found.is_err();
        let recorded = match found {
            Ok(native) => native,
            Err(_error) if auto_fresh_muse => {
                NativeSession::new("muse", &new_conversation_id()?, "asserted")
            }
            Err(error) => return Err(error),
        };
        let policy = policy_arguments(record, &recorded)?;
        let fresh = fresh_revive(record).or_else(|| {
            auto_fresh_muse.then(|| {
                (
                    recorded.value.clone(),
                    "Muse conversation was not recorded; restarted fresh".to_owned(),
                )
            })
        });
        let native = match &fresh {
            Some((session, _)) => NativeSession::new(&record.harness, session, "asserted"),
            None => recorded,
        };
        let mut options = StartOptions {
            harness: record.harness.clone(),
            profile: record.profile.clone(),
            model: record.model.clone(),
            resume: if auto_fresh_muse {
                None
            } else {
                Some(native.value.clone())
            },
            startup_timeout,
            skip_pretrust: true,
            ..StartOptions::default()
        };
        options.reuse_pane = reuse_pane;
        // The notice rides the plan, not `options.brief`: `launch`
        // never read a brief, so the old brief here reached nobody
        // and an auto-fresh lane started with no explanation at all.
        let fresh_start = fresh.as_ref().map(|(session, reason)| FreshStart {
            session: session.clone(),
            reason: reason.clone(),
            notice: auto_fresh_muse.then(|| {
                format!(
                    "You are {name}, restarted fresh after an outage because Muse cannot resume \
                     the previous conversation. Working directory: {cwd}. Check `agentctl status \
                     {name}` and your queued messages (`agentctl prompts {name}`), then continue \
                     your previous task from the repository state.",
                    name = record.name,
                    cwd = record.cwd
                )
            }),
            brief_id: fresh_revive_brief_id(record),
            unknown: Default::default(),
        });
        let base = harness_arguments(&record.harness, record.model.as_deref(), None, &[])?;
        if !policy.starts_with(&base) {
            return Err(fail("recorded harness policy arguments are inconsistent"));
        }
        let effort = crate::profiles::reasoning_arguments(
            &record.harness,
            record.reasoning_effort.as_deref(),
        )?;
        let mut extras = policy[base.len()..].to_vec();
        if !extras.starts_with(&effort) {
            return Err(fail(
                "recorded reasoning effort does not match launch arguments",
            ));
        }
        extras.drain(..effort.len());
        if let Some(profile_name) = record.profile.as_deref() {
            let root = self.configuration_root_for_record(record, false)?;
            let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
            let profile = profiles
                .get(profile_name)
                .ok_or_else(|| fail("recorded launch profile is unavailable"))?;
            let entries = Self::relaunch_environment(record, profile);
            if profile.harness != record.harness
                || profile.mode != record.mode
                || profile.model != record.model
                || profile.reasoning_effort != record.reasoning_effort
                || (record.args_override.is_none() && profile.argv != extras)
                || !Self::environment_reconstructs(record, &entries, &record.environment_names)
                || profile.cloud.is_some()
            {
                return Err(fail("recorded launch profile changed (harness, mode, model, effort, argv, or environment names)"));
            }
            options.environment = entries;
            // #2558: arguments changed with `agentctl set` win over the
            // profile's argv on this relaunch, as on every other.
            options.harness_args = record
                .args_override
                .clone()
                .unwrap_or_else(|| profile.argv.clone());
        } else {
            if !record.environment_names.is_empty() {
                return Err(fail(
                    "recorded environment cannot be replayed safely without its launch profile",
                ));
            }
            options.harness_args = extras;
        }
        crate::profiles::validate_structured_harness_argument_conflicts(
            "revive policy",
            &record.harness,
            &options.harness_args,
            record.model.is_some(),
            record.reasoning_effort.is_some(),
            true,
        )?;
        let mut structured = effort;
        structured.extend(options.harness_args.iter().cloned());
        // No-MCP rendering (#2163): re-derived from the current profile
        // on a policy relaunch (a spec relaunch already replays the
        // rendered arguments from the record).
        if let Some(profile_name) = record.profile.as_deref() {
            let root = self.configuration_root_for_record(record, false)?;
            let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
            if profiles
                .get(profile_name)
                .is_some_and(|profile| profile.no_mcp_servers)
            {
                structured = crate::profiles::strip_mcp_config(&structured);
                structured.extend(crate::profiles::no_mcp_arguments(
                    &record.harness,
                    &self.registry,
                )?);
            }
        }
        // Strict-MCP rendering (#2558): from the current profile, never doubled.
        if let Some(profile_name) = record.profile.as_deref() {
            let root = self.configuration_root_for_record(record, false)?;
            let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
            if let Some(path) = profiles
                .get(profile_name)
                .and_then(|profile| profile.strict_mcp_config.clone())
            {
                crate::profiles::check_strict_mcp_file(profile_name, &path)?;
                structured = crate::profiles::with_strict_mcp(&structured, &path);
            }
        }
        let declared_model = record.declared_model();
        let arguments = match &fresh {
            Some((session, _)) => fresh_selector(
                &record.harness,
                harness_arguments(
                    &record.harness,
                    declared_model.as_deref(),
                    None,
                    &structured,
                )?,
                session,
            )?,
            None => harness_arguments(
                &record.harness,
                declared_model.as_deref(),
                Some(&native.value),
                &structured,
            )?,
        };
        self.finish_launch_plan(
            record,
            options,
            arguments,
            native,
            auto_fresh_muse,
            fresh_start,
            cwd,
        )
    }

    /// Launch what the spec says: its arguments with one explicit resume, and the environment
    /// values its names select from the private profile. For a record started from a profile
    /// the caller passes the refreshed record and spec (#1928), so the arguments are the
    /// profile's current ones; without a profile the stored spec replays as recorded.
    fn spec_launch_plan(
        &self,
        record: &AgentRecord,
        spec: &Value,
        cwd: PathBuf,
        startup_timeout: Duration,
        reuse_pane: Option<String>,
        pinned: Option<&str>,
    ) -> Result<LaunchPlan> {
        let names = spec["environment_names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|name| name.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        if spec["cwd"] != record.cwd
            || spec["profile"].as_str() != record.profile.as_deref()
            || spec["slot"].as_str() != record.slot.as_deref()
            || spec["slot_project"].as_str() != record.slot_project.as_deref()
            || spec["slot_isolation"].as_str() != record.slot_isolation.as_deref()
            || (spec.get("slot_path").is_some()
                && spec["slot_path"].as_str() != record.slot_path.as_deref())
            || (spec.get("slot_checkout_alias").is_some()
                && spec["slot_checkout_alias"].as_str() != record.slot_checkout_alias.as_deref())
            || names
                != record
                    .environment_names
                    .iter()
                    .cloned()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>()
        {
            return Err(fail("recorded launch spec contradicts its record (cwd, profile, slot, or environment names)"));
        }
        let executable = spec["executable"].as_str();
        if !launch_spec::program_matches(&record.harness, executable) {
            return Err(fail(format!(
                "recorded program {:?} is not the {} harness, so it cannot be replayed",
                executable.unwrap_or_default(),
                record.harness
            )));
        }
        let native = revive_conversation(record, pinned)?;
        let mut options = StartOptions {
            harness: record.harness.clone(),
            profile: record.profile.clone(),
            model: record.model.clone(),
            resume: Some(native.value.clone()),
            startup_timeout,
            skip_pretrust: true,
            ..StartOptions::default()
        };
        options.reuse_pane = reuse_pane;
        if !names.is_empty() {
            let Some(profile_name) = record.profile.as_deref() else {
                return Err(fail(
                    "recorded environment cannot be replayed safely without its launch profile",
                ));
            };
            let root = self.configuration_root_for_record(record, false)?;
            let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
            let profile = profiles
                .get(profile_name)
                .ok_or_else(|| fail("recorded launch profile is unavailable"))?;
            let entries = Self::relaunch_environment(record, profile);
            if !Self::environment_reconstructs(record, &entries, &names) {
                return Err(fail(
                    "recorded environment names cannot be reconstructed from the private launch profile",
                ));
            }
            options.environment = entries;
        }
        let argv = spec_arguments(record).unwrap_or_default();
        let arguments = if fresh_revive(record).is_some() {
            launch_spec::fresh_arguments(&record.harness, &argv, &native.value)?
        } else {
            launch_spec::replay_arguments(&record.harness, &argv, &native.value)?
        };
        let arguments = with_declared_overrides(record, arguments)?;
        let fresh_start = fresh_start_from_mark(record);
        self.finish_launch_plan(record, options, arguments, native, false, fresh_start, cwd)
    }

    /// The slot boxing, workspace policy, and identity checks every revive plan shares.
    #[allow(clippy::too_many_arguments)]
    fn finish_launch_plan(
        &self,
        record: &AgentRecord,
        mut options: StartOptions,
        arguments: Vec<String>,
        native: NativeSession,
        ephemeral_native: bool,
        fresh: Option<FreshStart>,
        cwd: PathBuf,
    ) -> Result<LaunchPlan> {
        // A new plan's chosen conversation must agree with every
        // recorded selector (#1603 agentctl-orphaned-harness). The
        // disagreement refusal above cannot see a sole veto-only goal
        // pin or wrapper session (#2731, named by field below), so
        // discovery on disk or an auto-fresh Muse would
        // otherwise choose another conversation and the candidate
        // would clear the pin. An explicit fresh mark naming this
        // exact session is the authorised exception; a journal
        // already launched plans nothing here, so its chosen
        // conversation stands.
        let differing = record.differing_session_selectors(&native.value);
        if !differing.is_empty()
            && !fresh_revive(record).is_some_and(|(session, _)| session == native.value)
        {
            return Err(fail(format!(
                "refusing to revive {:?} on session {:?}: it contradicts the recorded \
                 session ({}), and agentctl will not choose between them; correct the \
                 record so every field names the intended conversation, then revive again",
                record.name,
                native.value,
                differing
                    .iter()
                    .map(|(field, value)| format!("{field} is {value:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            )));
        }
        // #2558: re-validate a stored override and re-render MCP/strict
        // on every relaunch; safety arguments end the vector.
        let arguments = self.render_relaunch_arguments(record, arguments, true)?;
        // #1822: a relaunch (revive, restore, restart in a fresh tab,
        // turnover) from arguments with no bypass flag refuses, as a start
        // would; headless records are exempt (wrapper-mediated approvals).
        if !record.is_headless() {
            let label = match record.profile.as_deref() {
                Some(profile) => format!("profile {profile:?}"),
                _ => format!("agent {:?} launch", record.name),
            };
            crate::profiles::require_permission_bypass(&label, &record.harness, &arguments)?;
        }
        {
            let root = self.configuration_root_for_record(record, true)?;
            let (registry_required, selected, profiles) =
                crate::profiles::required_env_at(&root, record.profile.as_deref())?;
            crate::profiles::check_required_env(
                &record.harness,
                &crate::profiles::effective_environment(&options.environment),
                &registry_required,
                selected.as_ref(),
                &profiles,
            )?;
        }
        let mut slot_command = None;
        let mut relay_command = None;
        let mut relay_executable = None;
        #[cfg(test)]
        let slot_executable = self.revive_wrkslots_executable.clone();
        #[cfg(not(test))]
        let slot_executable = configured_wrkslots(&self.registry)?;
        let mut slot = if let Some(slot) = record.slot.as_ref() {
            Some(SlotLaunch {
                slot: slot.clone(),
                isolation: Some(
                    record
                        .slot_isolation
                        .clone()
                        .ok_or_else(|| fail("recorded slot isolation is unknown"))?,
                ),
                project: Some(PathBuf::from(
                    record
                        .slot_project
                        .as_ref()
                        .ok_or_else(|| fail("recorded slot project is unknown"))?,
                )),
                executable: slot_executable.clone(),
                checkout_alias: record.slot_checkout_alias.clone().map(PathBuf::from),
                ..SlotLaunch::default()
            })
        } else if let Some(boxed) = record.extra.get("project_box") {
            let object = boxed
                .as_object()
                .ok_or_else(|| fail("recorded project box policy is invalid"))?;
            let text = |key| {
                object
                    .get(key)
                    .and_then(Value::as_str)
                    .filter(|value| valid_metadata_text(value))
            };
            let scope = text("writable")
                .filter(|scope| BOX_SCOPES.contains(scope))
                .ok_or_else(|| fail("recorded effective project box writable scope is unknown"))?;
            Some(SlotLaunch {
                slot: text("name")
                    .ok_or_else(|| fail("recorded project box name is unknown"))?
                    .to_owned(),
                isolation: Some(
                    text("isolation")
                        .ok_or_else(|| fail("recorded project box isolation is unknown"))?
                        .to_owned(),
                ),
                project: Some(PathBuf::from(
                    text("project")
                        .ok_or_else(|| fail("recorded project box project is unknown"))?,
                )),
                project_box: true,
                box_writable: Some(scope.to_owned()),
                box_cwd: Some(cwd.clone()),
                executable: slot_executable,
                write_sandbox: false,
                checkout_alias: None,
                derived_slot_path: None,
            })
        } else {
            None
        };
        let mut healed_slot_project = None;
        if let Some(slot) = slot.as_mut() {
            let recorded = slot.project.clone().expect("recorded project");
            // Heal a self-referential recording (#1140): the recorded root
            // is the slot directory itself, so forcing it reads the slot's
            // own config copy and double-nests. Retry unforced from the
            // slot, letting the slot manager discover the real root, and
            // record that root in the new generation. The exact cwd and
            // isolation checks below still decide acceptance.
            // #3195: an Eden cwd is its mount, so the slot directory is
            // the recorded slot path where one stands.
            let slot_dir = record
                .slot_path
                .as_deref()
                .and_then(|path| fs::canonicalize(path).ok())
                .unwrap_or_else(|| cwd.clone());
            let heal_root = if !slot.project_box
                && fs::canonicalize(&recorded).ok().as_ref() == Some(&slot_dir)
            {
                discovered_slot_project(&slot_dir)
            } else {
                None
            };
            let working;
            let project: &Path = if let Some(root) = &heal_root {
                slot.project = None;
                healed_slot_project = Some(root.display().to_string());
                working = slot_dir.clone();
                &working
            } else {
                let canonical = fs::canonicalize(&recorded)
                    .map_err(|_| fail("recorded slot project is unavailable"))?;
                if canonical != recorded {
                    return Err(fail("recorded slot project changed"));
                }
                &recorded
            };
            let shell = slot_shell_command(slot, project, &[])?;
            let (line, isolation) = (shell.line.clone(), shell.isolation.clone());
            // A project box's slot_path is its cwd, and an older Git
            // record's cwd is its slot; both land here unchanged. An
            // older Eden record also names its slot directory as the
            // cwd, which is exactly the landing #3195 stopped
            // recording, so the refusals below name the way out
            // instead of reporting a mapping that never moved.
            let recorded_slot = if slot.project_box { &cwd } else { &slot_dir };
            if shell.eden_checkout.is_some()
                && isolation == "root"
                && slot.isolation.as_deref() == Some("root")
            {
                return Err(fail(format!(
                    "the recorded slot is an Eden slot under root isolation, which can't enter one (#3195); stop it with `agentctl stop {} --keep-slot` and start the lane again with --slot {} and cgroup or userns isolation, naming its recorded session with --resume if the conversation should carry over",
                    record.name, slot.slot
                )));
            }
            if fs::canonicalize(&shell.slot_path).ok().as_ref() != Some(recorded_slot)
                || fs::canonicalize(&shell.cwd).ok().as_ref() != Some(&cwd)
                || Some(&isolation) != slot.isolation.as_ref()
            {
                if shell.eden_checkout.is_some()
                    && !slot.project_box
                    && record.slot_path.is_none()
                    && fs::canonicalize(&shell.slot_path).ok().as_ref() == Some(recorded_slot)
                    && Some(&isolation) == slot.isolation.as_ref()
                {
                    return Err(fail(format!(
                        "this record predates #3195, so its working directory is the Eden slot directory {} instead of the checkout at {}, and revive won't move a lane the record never named; stop it with `agentctl stop {} --keep-slot` and start the lane again with --slot {}, naming its recorded session with --resume if the conversation should carry over",
                        cwd.display(),
                        shell.cwd.display(),
                        record.name,
                        slot.slot
                    )));
                }
                return Err(fail(
                    "recorded slot directory, landing directory, or isolation changed",
                ));
            }
            if let Some(checkout) = shell.eden_checkout.as_deref() {
                // The recorded cwd already had to stand, but an alias
                // can stand empty while the mount behind it is dead
                // (#3195, as in Python). A regular file there refuses
                // too: canonicalisation alone would have taken it.
                existing_slot_directory(
                    checkout,
                    "the Eden checkout",
                    "; its mount is missing or dead, so restore the mount and retry",
                )?;
            }
            if isolation == "root" {
                if !RELAY_HARNESSES.contains(&record.harness.as_str())
                    || record.adapter != "herdr-relay"
                {
                    return Err(fail("recorded root slot adapter is inconsistent"));
                }
                let mut argv = vec![self
                    .client
                    .harness_executable(&record.harness)?
                    .display()
                    .to_string()];
                argv.extend(arguments.iter().cloned());
                let relay = slot_shell_command(slot, project, &argv)?;
                let line = relay.line.clone();
                if fs::canonicalize(&relay.cwd).ok().as_ref() != Some(&cwd)
                    || relay.isolation != isolation
                {
                    return Err(fail("recorded slot policy changed during preflight"));
                }
                relay_executable = Some(argv[0].clone());
                relay_command = Some(line);
            } else {
                if record.adapter == "herdr-relay" {
                    return Err(fail("recorded slot adapter changed"));
                }
                slot_command = Some(line);
            }
        } else if record.adapter == "herdr-relay" {
            return Err(fail("recorded relay has no recoverable slot policy"));
        }
        options.slot = slot;
        let project_workspace = self.start_workspace_policy(&options)?;
        // #2124: a session revive only discovered on disk (the record
        // itself names none, in any form) is never bound when another
        // seat, live or archived, shares this cwd: the one session found
        // there cannot be told apart from that seat's.
        let recorded = record
            .native_session
            .as_ref()
            .is_some_and(|session| session.value == native.value)
            || record.resume.as_deref() == Some(native.value.as_str())
            || record.session_value.as_deref() == Some(native.value.as_str())
            || record.goal_session_id.as_deref() == Some(native.value.as_str())
            || record
                .launch_spec
                .as_ref()
                .and_then(|spec| spec["native_session"]["value"].as_str())
                == Some(native.value.as_str())
            || fresh_revive(record).is_some_and(|(session, _)| session == native.value);
        if !recorded {
            let sharers = self.cwd_sharers(record);
            if !sharers.is_empty() {
                return Err(fail(format!(
                    "refusing to bind discovered {} session {} to {:?}: seat(s) {} share its cwd {:?}, so the session found there may be theirs, not {:?}'s (#2124). Name this record's own session with `agentctl bind-session {} <id>` and revive again",
                    native.agent,
                    native.value,
                    record.name,
                    sharers
                        .iter()
                        .map(|name| format!("{name:?}"))
                        .collect::<Vec<_>>()
                        .join(", "),
                    record.cwd,
                    record.name,
                    record.name
                )));
            }
        }
        if let Some(owner) =
            self.identity_owner(&native.agent, &native.value, Some(&record.name))?
        {
            return Err(fail(format!(
                "native session is already registered as {:?}; it was {} for {:?}, \
                 so revive will not bind it twice (#928). Name this record's own \
                 session with `agentctl bind-session {} <id>` and revive again",
                owner.name,
                if recorded {
                    "recorded"
                } else {
                    "discovered, not recorded"
                },
                record.name,
                record.name
            )));
        }
        Ok(LaunchPlan {
            options,
            arguments,
            native,
            ephemeral_native,
            fresh,
            project_workspace,
            slot_command,
            relay_command,
            relay_executable,
            refreshed: None,
            healed_slot_project,
        })
    }

    /// The recorded proof of the open revive journal for `name`, when one is open.
    fn journal_proof(&self, name: &str) -> Option<Proof> {
        journals(&self.registry)
            .ok()?
            .into_iter()
            .find(|journal| journal.name == name)
            .map(|journal| journal.proof)
    }

    /// Whether the open journal for this record recorded its pane gone at
    /// preflight (#2662).
    fn journal_recorded_gone_entry(&self, record: &AgentRecord) -> bool {
        self.journal_proof(&record.name)
            .is_some_and(|proof| proof.gone_entry)
    }

    /// This revive's own candidate pane while its journal is open: the staged
    /// new record's pane, or the already-published active record's.
    fn journal_candidate_pane(&self, record: &AgentRecord) -> Option<String> {
        journals(&self.registry).ok().and_then(|all| {
            let journal = all.iter().find(|journal| journal.name == record.name)?;
            let stage = operation_directory(&self.registry, journal).join("new");
            if let Ok((_, candidate, _)) = read_record_at(&stage, &journal.name) {
                return candidate.pane_id;
            }
            // The candidate may already be published as the active
            // record (its revived_from names the old token).
            let active = self.read_record(&journal.name).ok()?;
            (active.token != journal.old_token
                && active.extra.get("revived_from") == Some(&json!(journal.old_token)))
            .then_some(active.pane_id)
            .flatten()
        })
    }

    /// The journal recorded the old pane gone at preflight (#2662 review):
    /// after launch the name sits on this revive's candidate, so the entry
    /// can no longer prove itself by name. Re-prove by pane on every call:
    /// previous boot, the process lookup still answers pane_not_found, the
    /// old pane's census presentation is unchanged with no sibling in its
    /// tab, and the name now sits on this journal's candidate pane.
    fn journal_gone_entry_applies(&self, record: &AgentRecord) -> bool {
        let Some(proof) = self.journal_proof(&record.name) else {
            return false;
        };
        if !proof.gone_entry || !Self::previous_boot_proven_dead(record) {
            return false;
        }
        let Some(pane) = record.pane_id.as_deref() else {
            return false;
        };
        if !self.client.pane_process_missing(pane).unwrap_or(false) {
            return false;
        }
        let candidate = self.journal_candidate_pane(record);
        if candidate.is_none() || self.client.agent_pane(&record.name).ok() != candidate {
            return false;
        }
        let Ok(panes) = self.client.panes() else {
            return false;
        };
        if validate_census(&panes).is_err() {
            return false;
        }
        let occupants: Vec<&Pane> = panes
            .iter()
            .filter(|item| item.tab_id == proof.tab_id)
            .collect();
        occupants.len() == 1
            && occupants[0].pane_id == pane
            && occupants[0].workspace_id == proof.workspace_id
    }

    /// `boot_override` for revive: while a revive journal for this name is
    /// open, the name may legitimately point at this revive's own candidate
    /// pane, so a Refuse there is the candidate, not a foreign pane (F1).
    fn revive_boot_override(&self, record: &AgentRecord) -> BootOverride {
        if self.journal_gone_entry_applies(record) {
            return BootOverride::Applies;
        }
        match self.boot_override(record) {
            BootOverride::Refuse(message) => {
                // Only this revive's own candidate pane is exempt, and only
                // while its journal is open: compare the pane, not just the
                // journal's existence (re-review item 2).
                let candidate_pane = self.journal_candidate_pane(record);
                let named = self.client.agent_pane(&record.name).ok();
                // Or the named pane is this revive's candidate reporting
                // the recorded session — only while its journal is open,
                // exactly like the Python edition (a fresh revive with no
                // journal must refuse a session-reporting live pane).
                let journal_open = journals(&self.registry)
                    .is_ok_and(|all| all.iter().any(|journal| journal.name == record.name));
                let reports_session = journal_open
                    && named.as_deref().is_some_and(|pane| {
                        let session = record
                            .native_session
                            .as_ref()
                            .map(|native| native.value.as_str())
                            .or(record.session_value.as_deref());
                        session.is_some()
                            && self
                                .client
                                .pane_info(pane)
                                .is_ok_and(|info| info.session_value.as_deref() == session)
                    });
                if (candidate_pane.is_some() && named == candidate_pane) || reports_session {
                    BootOverride::Applies
                } else {
                    BootOverride::Refuse(message)
                }
            }
            other => other,
        }
    }

    /// Session-holder refusal for revive: after launch the revive's own new
    /// harness legitimately holds the session (re-review item 1), so while a
    /// journal for this name is open the scan does not run — the preflight
    /// scan, before any candidate existed, is the holder proof.
    fn revive_holder_refusal(&self, record: &AgentRecord) -> Option<String> {
        let journal_open = journals(&self.registry)
            .is_ok_and(|all| all.iter().any(|journal| journal.name == record.name));
        if journal_open {
            return None;
        }
        Self::live_session_holder_refusal(record)
    }

    fn revive_liveness(&self, record: &AgentRecord) -> ProcessLiveness {
        // Previous-boot proof (#1944): boot change + proven-missing pane +
        // a stale-only Herdr name proves death (see `boot_override`).
        if matches!(self.revive_boot_override(record), BootOverride::Applies)
            && self.revive_holder_refusal(record).is_none()
        {
            return ProcessLiveness::Dead;
        }
        Self::liveness_identity(record).map_or(ProcessLiveness::Unknown, |identity| {
            self.client.process_liveness(identity)
        })
    }

    /// The orphan-reuse proof for a missing recorded pane (#2882): a
    /// Herdr auto-restored tab naming this lane whose one pane proves
    /// a reusable idle shell under the shared dead-named-tab
    /// classification. Runs whether or not the recorded tab survives;
    /// the recorded tab is preferred among candidates and non-chosen
    /// candidates are left to restore's sweep and tidy. `None` means
    /// no candidate proved reusable: the caller falls back to the
    /// missing proof and a fresh tab.
    fn orphan_reuse_proof(&self, record: &AgentRecord, census: &[Pane]) -> Option<Proof> {
        // A pending journal re-proves only its own orphan candidate
        // (#2882): a missing or recorded-pane journal proof never
        // gains an orphan candidate mid-launch, and the journal's
        // staged candidate pane is never an orphan.
        let exclude_pane = match self.journal_proof(&record.name) {
            Some(proof)
                if proof.kind == "idle_shell"
                    && record.pane_id.as_deref() != Some(proof.pane_id.as_str()) =>
            {
                self.journal_candidate_pane(record)
            }
            Some(_) => return None,
            None => None,
        };
        // Every record must read: an unreadable record could claim a
        // candidate, so no candidate proves reusable without it. The
        // reads are record reads, not status rows: the proof needs
        // only each record's pane, tab and viewer fields, and a
        // status row would probe panes this proof is still deciding
        // about.
        let mut seats = Vec::new();
        let mut viewer_tabs = Vec::new();
        for name in self.registered_names().ok()? {
            let Some(seated) = self.read_record_for_scan(&name).ok()? else {
                continue;
            };
            if let Some(viewer) = seated.viewer_tab() {
                viewer_tabs.push(viewer);
            }
            let pane_id = seated.pane_id.clone();
            let fate = pane_id.as_deref().map(|pane| {
                match census.iter().find(|candidate| candidate.pane_id == pane) {
                    Some(found) => crate::tabs::PaneFate::Live {
                        tab_id: Some(found.tab_id.clone()),
                    },
                    None => match self.client.pane_info(pane) {
                        Ok(info) => crate::tabs::PaneFate::Live {
                            tab_id: info.tab_id,
                        },
                        Err(_) if self.client.pane_process_missing(pane).unwrap_or(false) => {
                            crate::tabs::PaneFate::Gone
                        }
                        Err(_) => crate::tabs::PaneFate::Unknown,
                    },
                }
            });
            seats.push(crate::tabs::SeatClaim {
                agent: name,
                tab_id: seated.tab_id.clone(),
                pane_id,
                fate,
            });
        }
        // Reuse relaunches in the candidate's directory, so only
        // the record's directory or one under it qualifies (the
        // recorded tab aside): a parent directory never does.
        let same_or_under = |cwd: &str| {
            same_directory(cwd, &record.cwd)
                || (!cwd.is_empty() && cwd.starts_with(&format!("{}/", record.cwd)))
        };
        // Candidates live in the record's own workspace only, and
        // the restriction applies before any probe: nothing outside
        // it is labelled, process-checked, screen-read or reused
        // (#2882). A record with no workspace identity proves no
        // candidate.
        let own_workspace = record.workspace_id.as_deref()?;
        // Same-named tabs in census (shown) order.
        let mut tab_order: Vec<String> = Vec::new();
        for pane in census
            .iter()
            .filter(|pane| pane.workspace_id == own_workspace)
        {
            if !tab_order.contains(&pane.tab_id) {
                tab_order.push(pane.tab_id.clone());
            }
        }
        let mut classified: Vec<(crate::tabs::DeadNamedTabFacts, crate::tabs::DeadNamedClass)> =
            Vec::new();
        let mut infos: Vec<(String, AgentPaneInfo)> = Vec::new();
        for tab in tab_order {
            let labelled = self
                .client
                .tab_label(&tab)
                .is_ok_and(|label| label == record.name);
            if !labelled {
                continue;
            }
            let occupants: Vec<&Pane> = census
                .iter()
                .filter(|pane| pane.tab_id == tab && pane.workspace_id == own_workspace)
                .collect();
            if occupants
                .iter()
                .any(|pane| exclude_pane.as_deref() == Some(pane.pane_id.as_str()))
            {
                continue;
            }
            let mut pane_facts = Vec::new();
            for occupant in &occupants {
                let mut fact = crate::tabs::DeadNamedPaneFacts {
                    pane_id: occupant.pane_id.clone(),
                    terminal_id: None,
                    cwd: String::new(),
                    agent_reported: false,
                    idle_shell: Err("not probed".to_owned()),
                    process_missing: self
                        .client
                        .pane_process_missing(&occupant.pane_id)
                        .unwrap_or(false),
                    composer_text: false,
                    composer_readable: false,
                };
                if let Ok(info) = self.client.pane_info(&occupant.pane_id) {
                    fact.cwd = info.cwd.clone();
                    fact.terminal_id = info.terminal_id.clone();
                    fact.agent_reported = info.agent.is_some();
                    // Cheap filters first (#1737): the idle-shell and
                    // screen proofs run only for a sole pane already
                    // matching this record's directory (or recorded
                    // tab), label and ownership.
                    let claimed = seats.iter().any(|seat| {
                        seat.agent != record.name
                            && (seat.pane_id.as_deref() == Some(occupant.pane_id.as_str())
                                || seat.tab_id.as_deref() == Some(tab.as_str())
                                || seat.live_tab() == Some(tab.as_str()))
                    });
                    let probe = occupants.len() == 1
                        && !claimed
                        && !fact.agent_reported
                        && info.workspace_id == own_workspace
                        && (record.tab_id.as_deref() == Some(tab.as_str())
                            || same_or_under(&info.cwd));
                    if probe {
                        fact.idle_shell =
                            match self.client.pane_idle_shell_identity(&occupant.pane_id) {
                                Ok(Some(_)) => Ok(true),
                                Ok(None) => Err("idle shell identity not proven".to_owned()),
                                Err(error) => Err(error.to_string()),
                            };
                        match self.client.read_screen_with_runtime(
                            &occupant.pane_id,
                            &crate::agent::SystemRuntime::default(),
                        ) {
                            Ok(screen) => {
                                fact.composer_readable = true;
                                fact.composer_text = crate::tabs::composer_holds_text(&screen);
                            }
                            Err(_) => fact.composer_readable = false,
                        }
                    }
                    infos.push((occupant.pane_id.clone(), info));
                }
                pane_facts.push(fact);
            }
            let facts = crate::tabs::DeadNamedTabFacts {
                is_recorded_tab: record.tab_id.as_deref() == Some(tab.as_str()),
                is_viewer_tab: record.viewer_tab().as_deref() == Some(tab.as_str()),
                listed: true,
                tab_report: None,
                seats: seats.clone(),
                viewer_tabs: viewer_tabs.clone(),
                restoring: record.name.clone(),
                record_cwd: record.cwd.clone(),
                tab_id: tab,
                panes: pane_facts,
            };
            // The classification's own workspace is the record's,
            // never the candidate's: a foreign candidate was already
            // filtered out above and cannot make itself own.
            let class = crate::tabs::classify_dead_named_tab(&facts, own_workspace);
            classified.push((facts, class));
        }
        let pairs: Vec<(
            &crate::tabs::DeadNamedTabFacts,
            &crate::tabs::DeadNamedClass,
        )> = classified
            .iter()
            .map(|(facts, class)| (facts, class))
            .collect();
        let chosen = crate::tabs::choose_reusable(&pairs)?;
        let (facts, _) = classified
            .iter()
            .find(|(facts, _)| facts.tab_id == chosen)?;
        let candidate = census.iter().find(|pane| {
            pane.tab_id == chosen
                && pane.workspace_id == own_workspace
                && facts.panes.iter().any(|f| f.pane_id == pane.pane_id)
        })?;
        let info = infos
            .iter()
            .find(|(pane, _)| pane == &candidate.pane_id)
            .map(|(_, info)| info.clone())?;
        if info.workspace_id != own_workspace {
            return None;
        }
        // The chosen candidate must also pass the terminal claim
        // (#2882): a record naming its terminal owns it even when
        // no record names the pane or tab, as `claim_owner` judges
        // a recorded pane. Any claim, or a claim read that fails,
        // refuses the candidate.
        match self.claim_owner(
            &candidate.pane_id,
            info.terminal_id.as_deref(),
            Some(&record.name),
        ) {
            Ok(None) => {}
            _ => return None,
        }
        // Re-prove the shell identity at proof time; a candidate that
        // fails now falls back to the missing proof.
        let shell = self
            .client
            .pane_idle_shell_identity(&candidate.pane_id)
            .ok()
            .flatten()?;
        Some(Proof {
            unknown: Default::default(),
            kind: "idle_shell".to_owned(),
            pane_id: candidate.pane_id.clone(),
            tab_id: candidate.tab_id.clone(),
            workspace_id: candidate.workspace_id.clone(),
            cwd: info.cwd.clone(),
            terminal_id: info.terminal_id.clone(),
            reported_agent: info.agent.clone(),
            reported_session_agent: info.session_agent.clone(),
            reported_session_value: info.session_value.clone(),
            shell: Some(shell.identity),
            shell_executable: shell.executable_path.to_str().map(str::to_owned),
            gone_entry: false,
        })
    }

    fn revive_proof(&self, record: &AgentRecord, pinned: Option<&str>) -> Result<Proof> {
        // An open journal already pinned the recorded pane's stale
        // report it proved (#1603 agentctl-orphaned-harness); only
        // that exact report verifies again, so completion never
        // discovers a session for it. An orphan report pins nothing.
        let journalled = if pinned.is_none() {
            self.journal_proof(&record.name)
                .and_then(|proof| validated_proof_session(record, &proof).map(str::to_owned))
        } else {
            None
        };
        let pinned = pinned.or(journalled.as_deref());
        if matches!(self.revive_boot_override(record), BootOverride::Applies) {
            if let Some(refusal) = self.revive_holder_refusal(record) {
                return Err(fail(refusal));
            }
        }
        if self.revive_liveness(record) != ProcessLiveness::Dead {
            return Err(fail(format!(
                "recorded harness process death is unverifiable during recovery proof; a missing pane in the current boot is not proof of death — remedy: retire this generation with `agentctl stop {} --retire-dead-native --expected-token {} --expected-record-sha256 <sha256-of-agent.json>` once its harness process is gone, then start a fresh agent",
                record.name, token_marker(&record.token)
            )));
        }
        let pane = record
            .pane_id
            .as_deref()
            .filter(|value| valid_metadata_text(value))
            .ok_or_else(|| fail("record lacks an owned pane identity"))?;
        let tab = record
            .tab_id
            .as_deref()
            .filter(|value| valid_metadata_text(value))
            .ok_or_else(|| fail("record lacks an owned tab identity"))?;
        let workspace = record
            .workspace_id
            .as_deref()
            .filter(|value| valid_metadata_text(value))
            .ok_or_else(|| fail("record lacks an owned workspace identity"))?;
        // Previous-boot proof (#1944): the pane is gone and the boot changed.
        // Keep the census validation and the repeated census (F4), the
        // stale-name check (F1) and the live-session-holder check (F2).
        let boot_override = self.revive_boot_override(record);
        if let BootOverride::Refuse(message) = &boot_override {
            return Err(fail(message.clone()));
        }
        // Live at preflight; after launch the name has moved and only the
        // journal still records it.
        let gone_entry =
            self.recorded_pane_gone_entry(record) || self.journal_recorded_gone_entry(record);
        if matches!(boot_override, BootOverride::Applies) {
            if let Some(refusal) = self.revive_holder_refusal(record) {
                return Err(fail(refusal));
            }
            // A restored entry proved gone (#2662) still sits in the census: excuse
            // exactly that pane item, in its recorded tab. Any other appearance —
            // the pane under a different tab, a sibling in the tab — still refuses.
            // Otherwise (#2882) only the recorded pane's own appearance refuses:
            // a surviving recorded tab holding replacement panes is the
            // auto-restore shape the orphan search below decides.
            let appears = |panes: &[Pane]| {
                panes.iter().any(|item| {
                    if gone_entry {
                        (item.pane_id == pane || item.tab_id == tab)
                            && !(item.pane_id == pane && item.tab_id == tab)
                    } else {
                        item.pane_id == pane
                    }
                })
            };
            let panes = self.client.panes()?;
            validate_census(&panes)?;
            if appears(&panes) {
                return Err(fail(
                    "missing pane or its recorded tab still appears in the pane census",
                ));
            }
            let repeated = self.client.panes()?;
            validate_census(&repeated)?;
            if appears(&repeated) {
                return Err(fail(
                    "missing pane presentation changed during recovery proof",
                ));
            }
            if let Some(proof) = self.orphan_reuse_proof(record, &repeated) {
                return Ok(proof);
            }
        }
        if matches!(boot_override, BootOverride::Applies) {
            return Ok(Proof {
                unknown: Default::default(),
                kind: "missing".to_owned(),
                pane_id: pane.to_owned(),
                tab_id: tab.to_owned(),
                workspace_id: workspace.to_owned(),
                cwd: record.cwd.clone(),
                terminal_id: None,
                reported_agent: None,
                reported_session_agent: None,
                reported_session_value: None,
                shell: None,
                shell_executable: None,
                gone_entry,
            });
        }
        let missing = || -> Result<Option<Proof>> {
            match self.client.pane_info(pane) {
                Err(error) if missing_target(&error).is_some() => {
                    // #2882: only the recorded pane's own appearance
                    // refuses; a surviving recorded tab holding
                    // replacement panes goes to the orphan search.
                    let panes = self.client.panes()?;
                    validate_census(&panes)?;
                    if panes.iter().any(|item| item.pane_id == pane) {
                        return Err(fail(
                            "missing pane or its recorded tab still appears in the pane census",
                        ));
                    }
                    match self.client.pane_info(pane) {
                        Err(error) if missing_target(&error).is_some() => {
                            let repeated = self.client.panes()?;
                            validate_census(&repeated)?;
                            if repeated.iter().any(|item| item.pane_id == pane) {
                                return Err(fail(
                                    "missing pane presentation changed during recovery proof",
                                ));
                            }
                            if let Some(proof) = self.orphan_reuse_proof(record, &repeated) {
                                return Ok(Some(proof));
                            }
                            Ok(Some(Proof {
                                unknown: Default::default(),
                                kind: "missing".to_owned(),
                                pane_id: pane.to_owned(),
                                tab_id: tab.to_owned(),
                                workspace_id: workspace.to_owned(),
                                cwd: record.cwd.clone(),
                                terminal_id: None,
                                reported_agent: None,
                                reported_session_agent: None,
                                reported_session_value: None,
                                shell: None,
                                shell_executable: None,
                                gone_entry: false,
                            }))
                        }
                        _ => Err(fail("missing pane changed during recovery proof")),
                    }
                }
                Err(error) => Err(error.into()),
                Ok(_) => Ok(None),
            }
        };
        if let Some(proof) = missing()? {
            return Ok(proof);
        }
        let snapshot = || -> Result<(Pane, AgentPaneInfo)> {
            let panes = self.client.panes()?;
            validate_census(&panes)?;
            let presentations: Vec<_> = panes.iter().filter(|item| item.pane_id == pane).collect();
            if presentations.len() != 1
                || presentations[0].tab_id != tab
                || presentations[0].workspace_id != workspace
                || panes.iter().filter(|item| item.tab_id == tab).count() != 1
            {
                return Err(fail(
                    "recorded pane is not the exact owned one-pane presentation",
                ));
            }
            let info = self.client.pane_info(pane)?;
            if info.pane_id != pane
                || info.workspace_id != workspace
                || !same_directory(&info.cwd, &record.cwd)
            {
                return Err(fail("recorded pane, workspace, or cwd changed"));
            }
            let switch = record.extra.get("harness_switch");
            let stale_harness = switch
                .and_then(|value| value["from"].as_str())
                .unwrap_or(&record.harness);
            let stale_custom = (matches!(record.adapter.as_str(), "herdr-pane" | "herdr-relay")
                || switch.is_some())
                && record.pane_reported_by_agentctl;
            if info
                .agent
                .as_deref()
                .is_some_and(|agent| !stale_custom || agent != stale_harness)
            {
                return Err(fail("recorded pane still reports an unexpected agent"));
            }
            match (&info.session_agent, &info.session_value) {
                (None, None) => {}
                (Some(agent), Some(value))
                    if stale_custom
                        && agent == stale_harness
                        && switch.is_some_and(|marker| {
                            marker["from_session"].as_str() == Some(value.as_str())
                        })
                        || stale_custom
                            && agent == &record.harness
                            && value == &conversation(record, pinned)?.value => {}
                _ => {
                    return Err(fail(
                        "recorded idle pane reports contradictory native session identity",
                    ))
                }
            }
            Ok((presentations[0].clone(), info))
        };
        let before = snapshot()?;
        let shell = self
            .client
            .pane_idle_shell_identity(pane)?
            .ok_or_else(|| fail("owned pane is not a supported descendant-free idle shell"))?;
        let after = snapshot()?;
        if before != after {
            return Err(fail(
                "owned idle presentation changed during recovery proof",
            ));
        }
        if let Some(owner) =
            self.claim_owner(pane, after.1.terminal_id.as_deref(), Some(&record.name))?
        {
            return Err(fail(format!("owned pane is also registered as {owner:?}")));
        }
        let proof = Proof {
            unknown: Default::default(),
            kind: "idle_shell".to_owned(),
            pane_id: pane.to_owned(),
            tab_id: tab.to_owned(),
            workspace_id: workspace.to_owned(),
            cwd: after.1.cwd,
            terminal_id: after.1.terminal_id,
            reported_agent: after.1.agent,
            reported_session_agent: after.1.session_agent,
            reported_session_value: after.1.session_value,
            shell: Some(shell.identity),
            shell_executable: Some(
                shell
                    .executable_path
                    .to_str()
                    .ok_or_else(|| fail("idle shell executable path is not UTF-8"))?
                    .to_owned(),
            ),
            gone_entry: false,
        };
        if !proof.valid() {
            return Err(fail("invalid idle shell proof"));
        }
        Ok(proof)
    }

    /// The candidate's slot project is the old generation's, or the
    /// discovered root healing a self-referential recording (#1140): the
    /// old record named its own slot directory as the project.
    fn slot_project_matches(&self, record: &AgentRecord, old: &AgentRecord) -> bool {
        if record.slot_project == old.slot_project {
            return true;
        }
        let Some(recorded) = old.slot_project.as_deref() else {
            return false;
        };
        // The slot directory decides, as in the launch plan: an Eden
        // cwd is the mount outside it, so comparing against the cwd
        // could never recognise the heal (#3195).
        let slot_dir = old
            .slot_path
            .as_deref()
            .and_then(|path| fs::canonicalize(path).ok())
            .unwrap_or_else(|| PathBuf::from(&old.cwd));
        fs::canonicalize(recorded).ok().as_ref() == Some(&slot_dir)
            && discovered_slot_project(&slot_dir)
                .is_some_and(|root| record.slot_project.as_deref() == root.to_str())
    }

    pub(super) fn candidate_policy_matches(
        &self,
        record: &AgentRecord,
        old: &AgentRecord,
        fresh: Option<&FreshStart>,
    ) -> Result<bool> {
        // The candidate is the durable pin for a discovered
        // conversation (#1603 agentctl-orphaned-harness): a fresh
        // mark or recorded old conversation still decides first, but
        // verification never discovers another.
        let pinned = record
            .native_session
            .as_ref()
            .map(|native| native.value.as_str())
            .or(record.resume.as_deref());
        // The journal's fresh attempt decides beside the mark: an
        // auto-fresh plan minted its session itself, so no mark
        // stands anywhere (owner 358).
        let fresh_session = fresh
            .map(|fresh| fresh.session.clone())
            .or_else(|| fresh_revive(old).map(|(session, _)| session));
        let native = match &fresh_session {
            Some(session) => NativeSession::new(&old.harness, session, "asserted"),
            None => revive_conversation(old, pinned)?,
        };
        // A fresh harness that doesn't assign ids launches with no
        // selectors (#3090), so its candidate names only what capture
        // observed after launch — or nothing yet. The marker id is the
        // attempt's identity, never a conversation to verify against.
        let observed_fresh = fresh_session.is_some()
            && !crate::harness::adapter(&old.harness)
                .is_some_and(|adapter| adapter.assigns_session_id());
        let selectors_match =
            if observed_fresh {
                record.native_session.as_ref().is_none_or(|session| {
                    session.agent == old.harness && session.source == "observed"
                }) && record.resume.as_deref().is_none_or(|resume| {
                    record
                        .native_session
                        .as_ref()
                        .is_some_and(|session| session.value == resume)
                })
            } else {
                record.resume.as_deref() == Some(&native.value)
                    && record.native_session.as_ref().is_some_and(|session| {
                        session.agent == native.agent && session.value == native.value
                    })
            };
        // A candidate launched by a refreshing revive carries the profile's
        // current policy, not the old generation's (#1928).
        let refreshed = if old.profile.is_some() && old.launch_spec.is_some() {
            Some(self.refreshed_from_profile(old)?.0)
        } else {
            None
        };
        // #1992: the recorded generation is accepted beside the
        // refreshed one, so an in-flight journal finishes against
        // its own launch spec even after the profile drifted.
        let mut effectives: Vec<&AgentRecord> = vec![old];
        if let Some(refreshed) = refreshed.as_ref() {
            effectives.insert(0, refreshed);
        }
        // A lean or guarded candidate carries the rendered settings (and,
        // when lean, no-MCP) arguments (#2322/#2994): a refreshed spec
        // holds the operator's --settings the rendering merged, a recorded
        // one either form, so the settings unit is compared separately
        // below and the rest without it.
        let profile = self.profile_for_record(old);
        let lean = profile
            .as_ref()
            .is_some_and(|profile| profile.coordinator_lean.is_some());
        let guard = profile
            .as_ref()
            .is_some_and(|profile| profile.command_guard.is_some());
        let comparable = |arguments: &[String]| -> Vec<String> {
            if lean || guard {
                // Guard-only keeps its MCP arguments in the comparison.
                crate::lean::without_settings(arguments, &self.registry, lean)
            } else {
                arguments.to_vec()
            }
        };
        // The candidate's settings unit is a file agentctl rendered for
        // this agent, or exactly the generation's own (#2994): stripping
        // the unit above never accepts an arbitrary settings file, and a
        // candidate that lost the operator's settings entirely fails.
        let settings_match = |candidate: &[String], expected: &[String]| -> bool {
            if !(lean || guard) {
                return true;
            }
            let candidate = crate::lean::settings_values(candidate);
            candidate == crate::lean::settings_values(expected)
                || (candidate.len() == 1
                    && crate::lean::is_rendered_settings(&candidate[0], &self.registry, &old.name))
        };
        for effective in effectives {
            // An unrebuildable recorded generation is no match, not
            // an error: the refusal stays the ordinary one (#1992).
            let expected_arguments = match expected_arguments(
                effective,
                Some(&native.value),
                fresh_session.as_deref(),
            ) {
                Ok(arguments) => arguments,
                Err(_) if std::ptr::eq(effective, old) => return Ok(false),
                Err(error) => return Err(error),
            };
            if record.name == old.name
                && record.token != old.token
                && record.harness == old.harness
                && record.paused == old.paused
                && record.goal == old.goal
                && record.name_history == old.name_history
                && record.former_names == old.former_names
                && record.mode == old.mode
                && record.backend == old.backend
                && record.adapter == revived_adapter(old)
                && record.cwd == old.cwd
                && record.profile == old.profile
                && record.model == effective.model
                && record.reasoning_effort == effective.reasoning_effort
                && comparable(&record.arguments) == comparable(&expected_arguments)
                && settings_match(&record.arguments, &expected_arguments)
                && record.environment_names == effective.environment_names
                && record.slot == old.slot
                && self.slot_project_matches(record, old)
                && record.slot_isolation == old.slot_isolation
                && record.slot_path == old.slot_path
                && record.slot_checkout_alias == old.slot_checkout_alias
                && record.extra.get("project_box") == old.extra.get("project_box")
                && selectors_match
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Clear a Muse candidate's plugin-hooks trust dialog (#1932).
    ///
    /// Called only with the pane `verify_candidate` has already proven
    /// to be the candidate's own (target resolved, runtime checked, no
    /// other record claiming it), so keys never land in a pane that
    /// merely sits where the candidate's used to. A candidate launched
    /// before this answer existed can sit at the dialog while its
    /// record is otherwise ready; answer per the registry's policy.
    /// Only the exact dialog is answered, and an answer that fails is
    /// this verification's failure, never swallowed.
    fn answer_candidate_hooks_trust(&self, candidate: &AgentRecord, pane: &str) -> Result<()> {
        if candidate.harness != "muse" || candidate.is_foreign() {
            return Ok(());
        }
        let screen = self.client.read(pane, "visible", Some(200))?;
        if !crate::client::muse_hooks_trust_dialog(&screen) {
            return Ok(());
        }
        let (decision, source) = self.hooks_trust_policy_for(candidate)?;
        let Some(count) = self.client.answer_hooks_trust_dialog(pane, &decision)? else {
            return Err(fail(format!(
                "revive candidate {}'s hooks dialog changed before it could be answered; nothing was confirmed",
                candidate.name
            )));
        };
        let verb = if decision == "trust" {
            "trusted all hooks"
        } else {
            "declined hook trust"
        };
        eprintln!(
            "agentctl: {}: {verb} ({count} hooks) per {source}",
            candidate.name
        );
        Ok(())
    }

    fn verify_candidate(
        &self,
        record: &AgentRecord,
        old: &AgentRecord,
        proof: &Proof,
        fresh: Option<&FreshStart>,
    ) -> Result<()> {
        if !self.candidate_policy_matches(record, old, fresh)?
            || !matches!(
                record.lifecycle.as_str(),
                "running" | "starting" | "launch_failed"
            )
            || record
                .terminal_id
                .as_deref()
                .is_none_or(|terminal| !valid_metadata_text(terminal))
            || (record.anchors_with_harness_identity() && record.harness_anchor().is_none())
            || (!record.anchors_with_harness_identity() && record.custom_process_identity.is_none())
        {
            return Err(fail(
                "resumed candidate has no independently pinned runtime",
            ));
        }
        let exclusion = CensusExclusion::new(old, proof);
        self.resolve_recovery_target(self.client, &self.target(record)?, Some(&exclusion), None)?;
        let info = self.checked_with_recovery(record, Some(&exclusion))?;
        let mut corroborated = record.clone();
        corroborated.capture_native_session(&info)?;
        if info.session_agent != record.session_agent || info.session_value != record.session_value
        {
            return Err(fail("resumed native session changed after launch"));
        }
        if self
            .claim_owner(
                &info.pane_id,
                info.terminal_id.as_deref(),
                Some(&record.name),
            )?
            .is_some()
        {
            return Err(fail(
                "resumed candidate's runtime is claimed by another record",
            ));
        }
        // The pane is proven the candidate's own above; only now may
        // keys be sent to it (#1932).
        self.answer_candidate_hooks_trust(record, &info.pane_id)?;
        Ok(())
    }

    /// Read-only proof that a retained candidate's harness lives in its
    /// own pane on the recorded session (#1934): the automated form of
    /// the retire-stale-registration pins (`--replacement-pane`,
    /// `--replacement-session`) plus adopt. Every check the manual path
    /// demands is demanded here; anything unproved is a refusal.
    fn live_candidate_evidence(
        &self,
        candidate: &AgentRecord,
        old: &AgentRecord,
    ) -> Result<(String, Option<CustomProcessIdentity>)> {
        let expected = candidate
            .native_session
            .as_ref()
            .filter(|native| native.valid_for(candidate))
            .map(|native| native.value.clone())
            .or_else(|| {
                recorded_conversation(old, candidate.resume.as_deref())
                    .ok()
                    .map(|native| native.value)
            })
            .ok_or_else(|| fail("retained candidate names no native session to match"))?;
        let pane = candidate
            .pane_id
            .as_deref()
            .ok_or_else(|| fail("retained candidate recorded no pane"))?;
        if !self.client.panes()?.iter().any(|row| row.pane_id == pane) {
            return Err(fail(format!("retained candidate's pane {pane} is gone")));
        }
        let info = self.client.pane_info(pane)?;
        if candidate
            .workspace_id
            .as_deref()
            .is_some_and(|workspace| workspace != info.workspace_id)
            || candidate
                .tab_id
                .as_deref()
                .zip(info.tab_id.as_deref())
                .is_some_and(|(recorded, live)| recorded != live)
            || !same_directory(&info.cwd, &candidate.cwd)
        {
            return Err(fail(
                "retained candidate's pane changed workspace, tab, or cwd",
            ));
        }
        if info.agent.as_deref() != Some(candidate.harness.as_str()) {
            return Err(fail(format!(
                "retained candidate's pane {pane} does not report its {} harness",
                candidate.harness
            )));
        }
        if info
            .terminal_id
            .as_deref()
            .is_none_or(|terminal| !valid_metadata_text(terminal))
        {
            return Err(fail("retained candidate's pane reports no usable terminal"));
        }
        // The session the pane proves: Herdr's own report when it has
        // one, else the session its pinned process holds, observed the
        // same way start observes it. A different session refuses.
        // The identity this proof pins is returned with it, so the pin
        // step must find exactly that process, never a successor
        // (#1934 D2).
        let mut proved_identity: Option<CustomProcessIdentity> = None;
        let observed = match (&info.session_agent, &info.session_value) {
            (Some(agent), Some(value)) => {
                if agent != &candidate.harness {
                    return Err(fail(
                        "retained candidate's pane reports a different session provider",
                    ));
                }
                Some(value.clone())
            }
            (None, None) => {
                // Attribute through the candidate's own pin when it
                // has one (a custom pane's runtime), else the pane's
                // pinnable harness process.
                let mut probe = candidate.clone();
                if candidate.anchors_with_harness_identity() {
                    let identity = self
                        .client
                        .harness_identity(pane, &candidate.harness)?
                        .ok_or_else(|| {
                            fail("retained candidate's pane has no pinnable harness process")
                        })?;
                    proved_identity = Some(identity.clone());
                    probe.harness_identity = Some(identity);
                    probe.anchor_rule = Some(ANCHOR_RULE);
                } else if candidate.custom_process_identity.is_none() {
                    return Err(fail(
                        "retained candidate pinned no runtime to attribute its session",
                    ));
                }
                probe.terminal_id = info.terminal_id.clone();
                // Observe afresh: the recorded value must not prove itself.
                probe.native_session = None;
                probe.extra.remove(NATIVE_SESSION_UNKNOWN);
                let _ = capture_held_session(&mut probe);
                if probe.extra.contains_key(NATIVE_SESSION_UNKNOWN) {
                    return Err(fail(
                        "retained candidate's runtime holds several sessions; agentctl does not guess",
                    ));
                }
                probe
                    .native_session
                    .as_ref()
                    .map(|native| native.value.clone())
            }
            _ => {
                return Err(fail(
                    "retained candidate's pane reports an incomplete session",
                ))
            }
        };
        match observed {
            Some(value) if value == expected => Ok((
                format!(
                    "its {} process lives in pane {pane} on the recorded session {expected}",
                    candidate.harness
                ),
                proved_identity,
            )),
            Some(value) => Err(fail(format!(
                "retained candidate's pane {pane} runs session {value}, not the recorded {expected}"
            ))),
            None => Err(fail(
                "retained candidate's live session cannot be proved from its pane",
            )),
        }
    }

    /// Whether `candidate` lacks a pin [`Self::verify_candidate`]
    /// requires: no usable terminal, or no pinned harness process. Only
    /// that failure is curable by pinning the live candidate (#1934); a
    /// candidate that is pinned and still unverifiable (a changed proof,
    /// a session claimed elsewhere) stays refused.
    fn candidate_unpinned(candidate: &AgentRecord) -> bool {
        candidate
            .terminal_id
            .as_deref()
            .is_none_or(|terminal| !valid_metadata_text(terminal))
            || (candidate.anchors_with_harness_identity() && candidate.harness_anchor().is_none())
            || (!candidate.anchors_with_harness_identity()
                && candidate.custom_process_identity.is_none())
    }

    /// Pin a retained candidate whose launch was interrupted before it
    /// anchored, from the live runtime [`Self::live_candidate_evidence`]
    /// proved (#1934). Mirrors adopt: pin the pane's harness process,
    /// record its terminal, then let [`Self::verify_candidate`] re-prove
    /// every claim before anything is published.
    fn pin_live_candidate(&self, candidate: &mut AgentRecord, old: &AgentRecord) -> Result<String> {
        let (evidence, proved_identity) = self.live_candidate_evidence(candidate, old)?;
        let pane = candidate.pane_id.clone().expect("proved candidate pane");
        let info = self.client.pane_info(&pane)?;
        if candidate.anchors_with_harness_identity() {
            let identity = self
                .client
                .harness_identity(&pane, &candidate.harness)?
                .ok_or_else(|| fail("live candidate's harness process cannot be pinned"))?;
            // The process pinned now must be the one the evidence
            // proved, identical in full, not merely a live successor
            // in the same pane (#1934 D2).
            if proved_identity.is_some_and(|proved| proved != identity) {
                return Err(fail(
                    "live candidate's harness changed between proof and pin",
                ));
            }
            if !self.client.verify_harness_identity(&pane, &identity)? {
                return Err(fail("live candidate's harness changed while pinning"));
            }
            candidate.harness_identity = Some(identity);
            candidate.anchor_rule = Some(ANCHOR_RULE);
        } else if candidate.custom_process_identity.is_none() {
            return Err(fail("live candidate pinned no custom runtime to verify"));
        }
        candidate.terminal_id = info.terminal_id.clone();
        candidate.session_agent = info.session_agent.clone();
        candidate.session_value = info.session_value.clone();
        Ok(evidence)
    }

    /// One revive plan row. `pinned` is a durable session a plan, a
    /// candidate or a fresh mark already chose (#1603
    /// agentctl-orphaned-harness), so it wins over the record: an
    /// explicit fresh revive and the candidate it launched name the
    /// fresh conversation, not the recorded one they replace.
    /// Without one the row names only what the record names, so a
    /// dry run never discovers the cwd for the document alone.
    fn revive_plan_document(
        &self,
        record: &AgentRecord,
        action: &str,
        reason: &str,
        pinned: Option<&NativeSession>,
    ) -> Value {
        let native = pinned
            .cloned()
            .or_else(|| conversation_from_record(record).ok().flatten());
        // Every dry shape says what the carried edge would become,
        // because this document is the one they all share: the live
        // interactive plan, the headless one, a ready journal from
        // this build or an older one, an abandonment, a skip and a
        // block. The shapes where an operator most needs the preview
        // are exactly the ones a single assignment in the ordinary
        // branch never reached. A registry nobody can judge — a
        // malformed departure marker above all — blocks a plan that
        // would have promised a revive, since the real command
        // fails closed on the same marker.
        let carried = self.planned_revive_edge(record);
        let (action, reason) =
            if matches!(action, "revive" | "recover") && carried["outcome"] == "unjudged" {
                (
                    "blocked",
                    format!(
                        "{reason}; the carried edge can't be judged, so a real revive would \
                     refuse: {}",
                        carried["error"].as_str().unwrap_or("unjudged")
                    ),
                )
            } else {
                (action, reason.to_owned())
            };
        json!({ "name":record.name, "token":record.token, "harness":record.harness,
            "profile":record.profile, "model":record.model, "cwd":record.cwd, "slot":record.slot,
            "native_session":native, "action":action, "reason":reason,
            "carried_edge": carried })
    }

    /// `plan` with its carried edge judged on the journal's candidate
    /// where one stands, and blocked when nobody can judge it.
    ///
    /// A ready journal pins its candidate by digest, so the candidate
    /// is the record the debt amendment will rejudge — a candidate an
    /// older build wrote included, whose edge nobody rejudged before
    /// the journal. Judging the old record instead would preview an
    /// edge the candidate may not even carry.
    fn journal_carried_edge(&self, journal: &Journal, plan: &mut Value) {
        let stage = operation_directory(&self.registry, journal).join("new");
        let candidate = self
            .directory(&journal.name)
            .ok()
            .and_then(|active| optional_record_at(&active, &journal.name).ok().flatten())
            .filter(|(_, record, _)| record.token == journal.new_token)
            .map(|(_, record, _)| record)
            .or_else(|| {
                optional_record_at(&stage, &journal.name)
                    .ok()
                    .flatten()
                    .filter(|(_, record, _)| record.token == journal.new_token)
                    .map(|(_, record, _)| record)
            });
        let Some(candidate) = candidate else {
            return;
        };
        let carried = self.planned_revive_edge(&candidate);
        if matches!(plan["action"].as_str(), Some("revive" | "recover"))
            && carried["outcome"] == "unjudged"
        {
            plan["reason"] = json!(format!(
                "{}; the carried edge can't be judged, so a real revive would refuse: {}",
                plan["reason"].as_str().unwrap_or_default(),
                carried["error"].as_str().unwrap_or("unjudged")
            ));
            plan["action"] = json!("blocked");
        }
        plan["carried_edge"] = carried;
    }

    /// What a revive of `old` changed because it rebuilt the launch from the
    /// profile's current definition (#1928): the fields that changed and the
    /// flags that changed — names only, never a value or an argument. `None`
    /// when the old generation names no profile or nothing changed.
    fn profile_refresh_report(old: &AgentRecord, candidate: &AgentRecord) -> Option<Value> {
        old.profile.as_ref()?;
        let old_argv = spec_arguments(old).unwrap_or_else(|| old.arguments.clone());
        let mut fields = Vec::new();
        if old.model != candidate.model {
            fields.push("model");
        }
        if old.reasoning_effort != candidate.reasoning_effort {
            fields.push("reasoning_effort");
        }
        if old.environment_names != candidate.environment_names {
            fields.push("environment_names");
        }
        if !launch_spec::same_launch_rest(&old.harness, &old_argv, &candidate.arguments) {
            fields.push("argv");
        }
        if fields.is_empty() {
            return None;
        }
        Some(json!({
            "fields": fields,
            "flags": launch_spec::changed_flag_names(&old.harness, &old_argv, &candidate.arguments),
        }))
    }

    /// The refresh a dry-run revive plan would apply (#1928).
    fn planned_profile_refresh(&self, record: &AgentRecord) -> Option<Value> {
        if record.profile.is_none() || record.launch_spec.is_none() {
            return None;
        }
        let (refreshed, changed) = self.refreshed_from_profile(record).ok()?;
        if changed.is_empty() {
            return None;
        }
        let old_argv = spec_arguments(record).unwrap_or_else(|| record.arguments.clone());
        let new_argv = spec_arguments(&refreshed).unwrap_or_default();
        Some(json!({
            "fields": changed,
            "flags": launch_spec::changed_flag_names(&record.harness, &old_argv, &new_argv),
        }))
    }

    /// Slot ownership for a live-skip plan (#1130 restore-slot-rebind): read
    /// the slot's status row through the record's own manager and ask
    /// whether wrkslots judges the live harness its live owner
    /// generation, since a reused pid matches a dead owner exactly.
    /// A pane lane's pin names that harness, since the plan
    /// just proved the pinned process alive; a headless lane's doesn't,
    /// because only a spawn rewrites the pin and a wrapper in backoff
    /// still pins the harness that died into it. `wrapper_child` carries
    /// what the wrapper names as its child instead, and a wrapper naming
    /// no child owes the bind its next spawn makes. `None` when the record
    /// names no slot; otherwise `"already-owned"` when they match, or
    /// `{"owed": ...}`. This never transfers over a live harness — only
    /// the `finish_revive` path, behind its death proof, rebinds — and a
    /// status read mutates nothing, so an already-owned slot needs no new
    /// write.
    fn live_slot_owner(&self, record: &AgentRecord, wrapper_child: Option<u64>) -> Option<Value> {
        let slot = record.slot.as_deref()?;
        let owed = |reason: String| {
            Some(json!({"owed": format!(
                "{reason}; run `agentctl rebind-slot {}`", record.name
            )}))
        };
        if record.is_headless() && wrapper_child.is_none() {
            // No rebind remedy: `rebind-slot` binds the pin, and the
            // pin is the harness that just died.
            return Some(json!({"owed": format!(
                "slot {slot} has no live owner to verify: the wrapper names no harness \
                 child, so it's still starting or waiting out a restart backoff, and it \
                 binds the slot as it spawns one"
            )}));
        }
        let Some(pid) = wrapper_child.or_else(|| {
            record
                .harness_identity
                .as_ref()
                .or(record.custom_process_identity.as_ref())
                .map(|identity| identity.pid)
        }) else {
            return owed(format!(
                "slot {slot} ownership is unverified: the live harness has no pinned process"
            ));
        };
        let Some(project) = record.slot_project.as_deref() else {
            return owed(format!(
                "slot {slot} ownership is unverified: the record names no slot project"
            ));
        };
        let wrkslots = match self.record_slot_wrkslots(record) {
            Ok(Some(wrkslots)) => wrkslots,
            Ok(None) => {
                return owed(format!(
                    "slot {slot} ownership is unverified: no wrkslots found"
                ));
            }
            // A pin that isn't a manager leaves ownership unverified
            // by name; asking the project instead could answer for a
            // different slot that happens to share this name.
            Err(error) => return owed(format!("slot {slot} ownership is unverified: {error}")),
        };
        match crate::restore::slot_row(
            &crate::restore::SystemHost,
            &wrkslots,
            Path::new(project),
            slot,
        ) {
            Ok(row) if crate::restore::slot_owned_by(&row, pid) => Some(json!("already-owned")),
            Ok(row) if row["owner"]["pid"].as_u64() == Some(pid) => owed(format!(
                "slot {slot} still names pid {pid}, but wrkslots doesn't judge that owner \
                 generation live (owner_state {}), so the pid match alone doesn't prove \
                 the live harness owns it",
                crate::restore::slot_owner_state(&row)
            )),
            Ok(row) => owed(format!(
                "slot {slot} is owned by {}, not by the live harness pid {pid}",
                row["owner"]["pid"]
                    .as_u64()
                    .map_or_else(|| "no process".to_owned(), |owner| format!("pid {owner}"))
            )),
            Err(error) => owed(format!("slot {slot} ownership is unverified: {error}")),
        }
    }

    /// Inspect the same generations that completion will use, without acquiring locks or saving.
    fn pending_revive_plan(&self, journal: &Journal, old: &AgentRecord, stopped: &[u8]) -> Value {
        let inspection = (|| -> Result<Option<NativeSession>> {
            let active_path = self.directory(&journal.name)?;
            let archive_path = self
                .registry
                .join("archive")
                .join(format!("{}-{}", journal.name, journal.old_token));
            let stage_path = operation_directory(&self.registry, journal).join("new");
            let active = optional_record_at(&active_path, &journal.name)?;
            let stage = optional_record_at(&stage_path, &journal.name)?;
            let published = active
                .as_ref()
                .is_some_and(|(_, record, _)| record.token == journal.new_token);
            if published && stage.is_some() {
                return Err(fail(
                    "published revive still has a conflicting staged generation",
                ));
            }
            if let Some((pinned, _, bytes)) = active
                .as_ref()
                .filter(|(_, record, _)| record.token == journal.old_token)
            {
                if !same_journal_directory(pinned.inode, journal.old_directory_inode)
                    || ![
                        journal.old_record_sha256.as_str(),
                        journal.stopped_record_sha256.as_str(),
                    ]
                    .contains(&digest(bytes).as_str())
                {
                    return Err(fail("old revive generation or record bytes changed"));
                }
                let mut logical: Value = serde_json::from_slice(bytes)
                    .map_err(|_| fail("invalid original revive record"))?;
                logical["lifecycle"] = json!("stopped");
                if logical
                    != serde_json::from_slice::<Value>(stopped)
                        .map_err(|_| fail("invalid prepared stopped record"))?
                {
                    return Err(fail(
                        "prepared stopped record differs from the original generation",
                    ));
                }
                if fs::symlink_metadata(&archive_path).is_ok() {
                    return Err(fail("revive archive destination already exists"));
                }
            } else {
                if active
                    .as_ref()
                    .is_some_and(|(_, record, _)| record.token != journal.new_token)
                {
                    return Err(fail("active agent generation changed during revive"));
                }
                let (pinned, archived, bytes) = read_record_at(&archive_path, &journal.name)?;
                if archived.token != journal.old_token
                    || bytes != stopped
                    || !same_journal_directory(pinned.inode, journal.old_directory_inode)
                {
                    return Err(fail(
                        "revive archive does not contain the exact old generation",
                    ));
                }
            }
            let (candidate_directory, candidate, candidate_bytes) = if published {
                active
                    .as_ref()
                    .ok_or_else(|| fail("published revive record disappeared"))?
            } else {
                stage.as_ref().ok_or_else(|| {
                    fail("retained revive candidate is unavailable; no automatic relaunch")
                })?
            };
            if candidate.token != journal.new_token
                || !same_journal_directory(candidate_directory.inode, journal.new_directory_inode)
            {
                return Err(fail("retained revive candidate generation changed"));
            }
            if journal
                .ready_record_sha256
                .as_ref()
                .is_some_and(|value| value != &digest(candidate_bytes))
            {
                return Err(fail("ready revive record bytes changed"));
            }
            if published {
                if journal.ready_record_sha256.is_none() {
                    return Err(fail("published revive lacks durable ready evidence"));
                }
            } else {
                if journal.ready_record_sha256.is_some() && candidate.lifecycle != "running" {
                    return Err(fail("ready revive candidate lifecycle changed"));
                }
                if let Err(error) =
                    self.verify_candidate(candidate, old, &journal.proof, journal.fresh.as_ref())
                {
                    // An unpinned live candidate revive would pin and
                    // publish (#1934) plans as recover, not blocked.
                    if !Self::candidate_unpinned(candidate)
                        || self.live_candidate_evidence(candidate, old).is_err()
                    {
                        return Err(fail(format!(
                            "retained revive candidate cannot be verified: {error}; inspect {} and its recorded terminal; no automatic relaunch; use `agentctl revive {} --dry-run` and `agentctl revive {}`; if the candidate never started, `agentctl revive {} --abandon-candidate` marks it failed and launches again (refused while a harness runs for it)",
                            display_token_shapes(&stage_path.join("agent.json").display().to_string()), journal.name, journal.name, journal.name
                        )));
                    }
                }
            }
            // A candidate relaunched in the old pane (#744 reuse) holds
            // that pane live, so the old generation's death proof cannot
            // be re-derived; completion re-checks it the same way. The
            // plan therefore tolerates the proof error only for that
            // candidate, never for a changed presentation.
            let reused =
                !published && candidate.pane_id.as_deref() == Some(journal.proof.pane_id.as_str());
            match self.revive_proof(old, None) {
                Ok(current) => {
                    if current != journal.proof
                        && !(published && current.kind == "missing")
                        && !orphan_proof_fell_back(&journal.proof, old, &current)
                    {
                        return Err(fail("stale revive presentation changed"));
                    }
                }
                Err(error) => {
                    if !reused {
                        return Err(error);
                    }
                }
            }
            // The candidate is the durable pin (#1603
            // agentctl-orphaned-harness), as in verification.
            Ok(candidate.native_session.clone().or_else(|| {
                candidate
                    .resume
                    .as_deref()
                    .map(|value| NativeSession::new(&candidate.harness, value, "asserted"))
            }))
        })();
        let mut result = match inspection {
            Ok(pinned) => self.revive_plan_document(
                old,
                "recover",
                "incomplete revive transaction; rerun the same command without another launch",
                pinned.as_ref(),
            ),
            Err(error) => self.revive_plan_document(old, "blocked", &error.to_string(), None),
        };
        self.journal_carried_edge(journal, &mut result);
        result["transaction_phase"] = json!(journal.phase);
        result
    }

    fn preflight_revive(
        &self,
        record: &AgentRecord,
        timeout: Duration,
        planned: Option<&str>,
    ) -> Result<(LaunchPlan, Proof)> {
        if let BootOverride::Refuse(message) = self.revive_boot_override(record) {
            return Err(fail(message));
        }
        if matches!(self.revive_boot_override(record), BootOverride::Applies) {
            if let Some(refusal) = self.revive_holder_refusal(record) {
                return Err(fail(refusal));
            }
        }
        match self.revive_liveness(record) {
            ProcessLiveness::Dead => {}
            ProcessLiveness::Alive => {
                return Err(fail(format!(
                    "recorded harness process is alive — remedy: stop it first with `agentctl stop {}`, or retire a proven-dead generation with `agentctl stop {} --retire-dead-native --expected-token {} --expected-record-sha256 <sha256-of-agent.json>`",
                    record.name, record.name, token_marker(&record.token)
                )))
            }
            ProcessLiveness::Unknown => {
                return Err(fail(format!(
                    "recorded harness process death is unverifiable; a missing pane in the current boot is not proof of death — remedy: retire this generation with `agentctl stop {} --retire-dead-native --expected-token {} --expected-record-sha256 <sha256-of-agent.json>` once its harness process is gone, then start a fresh agent",
                    record.name, token_marker(&record.token)
                )))
            }
        }
        let proof = self.revive_proof(record, planned)?;
        // Pane reuse (#744): a proved idle shell is relaunched in place. Custom panes
        // are the ones Herdr restores as shells; owned native presentations are
        // already closed and replaced by revive cleanup. A pane that still reports
        // a session is excluded from the census and relaunched elsewhere instead:
        // a candidate on that pane could not be told apart from the stale report.
        // A launch carrying profile environment never reuses (#1139): the reused
        // shell inherits its own environment and the tab's --env died with the
        // original shell, so reuse would silently drop the values; a fresh tab
        // receives them. Typing exports into the shell would put them in
        // scrollback instead.
        let reuse_pane = (proof.kind == "idle_shell"
            && proof.reported_agent.is_none()
            && proof.reported_session_value.is_none()
            && record.environment_names.is_empty()
            && record.workspace_id.as_deref() == Some(proof.workspace_id.as_str())
            && (matches!(record.adapter.as_str(), "herdr-pane" | "herdr-relay")
                || record.extra.contains_key("harness_switch")))
        .then(|| proof.pane_id.clone());
        // The recorded pane's stale report, which the proof just
        // agreed with, is a pin too: planning must not discover the
        // cwd a second time. An orphan report was agreed with
        // nothing, and an explicit fresh mark already chose another
        // conversation, so neither is.
        let planned = planned.or_else(|| {
            fresh_revive(record)
                .is_none()
                .then_some(validated_proof_session(record, &proof))
                .flatten()
        });
        let plan = self.revive_launch_plan(record, timeout, reuse_pane, planned)?;
        // A restart's pin is not a caller selector (#1603
        // agentctl-orphaned-harness): a record rewritten to another
        // conversation during the exit refuses instead of replacing it.
        if let Some(planned) = planned.filter(|planned| *planned != plan.native.value) {
            return Err(fail(format!(
                "refusing to revive {:?} on session {:?}: its restart planned \
                 {planned:?} before the exit, and agentctl will not choose \
                 another conversation",
                record.name, plan.native.value
            )));
        }
        Ok((plan, proof))
    }

    /// Setup precedes the durable launch latch, so a zero-claim orphan can be preserved safely.
    #[allow(clippy::too_many_arguments)]
    fn preserve_unlaunched_setup(
        &self,
        old: &AgentRecord,
        operation: &Path,
        source: &PinnedAgentDirectory,
        content: &[u8],
        proof: &Proof,
        planned: &str,
        fresh: Option<&FreshStart>,
    ) -> Result<()> {
        match fs::symlink_metadata(operation) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(fail(error.to_string())),
            Ok(_) => {}
        }
        if journals(&self.registry)?
            .iter()
            .any(|journal| journal.old_token == old.token)
        {
            return Err(fail("revive setup acquired a journal before recovery"));
        }
        let parent_path = operation
            .parent()
            .ok_or_else(|| fail("revive setup has no parent"))?;
        let parent = pin_directory(parent_path, &old.name)?;
        let held = pin_directory(operation, &old.name)?;
        if Self::child_directory_identity(&parent.file, &old.token)?
            != Some((held.device, held.inode))
        {
            return Err(fail("orphaned revive setup generation changed"));
        }
        let entries = directory_names(&held)?;
        let mut artifacts = BTreeMap::new();
        for entry in &entries {
            if entry == "new" {
                continue;
            }
            if entry != "stopped.json" && !staging_artifact_name(entry, "stopped.json") {
                return Err(fail(
                    "orphaned revive setup has unexpected contents; inspect it before recovery",
                ));
            }
            artifacts.insert(entry.clone(), artifact_bytes(&held, entry)?);
        }
        if let Some(bytes) = artifacts.get("stopped.json") {
            let stopped: AgentRecord =
                match nested::decode_bytes(bytes, &operation.join("stopped.json")) {
                    Some(record) => record?,
                    None => serde_json::from_slice(bytes)
                        .map_err(|_| fail("invalid orphaned stopped record"))?,
                };
            stopped.validate_loaded(&operation.join("stopped.json"), &old.name)?;
            let mut expected = old.clone();
            expected.lifecycle = "stopped".to_owned();
            if stopped != expected {
                return Err(fail(
                    "orphaned revive setup belongs to a different old generation",
                ));
            }
        }
        let staged = if entries.contains("new") {
            let staged = pin_directory(&operation.join("new"), &old.name)?;
            if Self::child_directory_identity(&held.file, "new")?
                != Some((staged.device, staged.inode))
            {
                return Err(fail("orphaned revive candidate generation changed"));
            }
            let mut contents = BTreeMap::new();
            for entry in directory_names(&staged)? {
                if entry != "agent.json" && !staging_artifact_name(&entry, "agent.json") {
                    return Err(fail("orphaned revive candidate has unexpected contents"));
                }
                contents.insert(entry.clone(), artifact_bytes(&staged, &entry)?);
            }
            if let Some(bytes) = contents.get("agent.json") {
                let candidate: AgentRecord = serde_json::from_slice(bytes)
                    .map_err(|_| fail("invalid orphaned revive candidate"))?;
                candidate.validate_loaded(&staged.path.join("agent.json"), &old.name)?;
                if candidate.lifecycle != "starting"
                    || !self.candidate_policy_matches(&candidate, old, fresh)?
                    || candidate.extra.get("revived_from") != Some(&json!(old.token))
                    || candidate.pane_reported_by_agentctl
                    || candidate.workspace_id.is_some()
                    || candidate.tab_id.is_some()
                    || candidate.pane_id.is_some()
                    || candidate.terminal_id.is_some()
                    || candidate.harness_identity.is_some()
                    || candidate.anchor_rule.is_some()
                    || candidate.custom_process_identity.is_some()
                    || candidate.foreign_shell_identity.is_some()
                    || candidate.session_agent.is_some()
                    || candidate.session_value.is_some()
                    || candidate.runtime_home.is_some()
                    || candidate.startup_warning.is_some()
                    || candidate.effective_reasoning_effort.is_some()
                    || candidate.error.is_some()
                    || candidate.goal_delivery.is_some()
                    || candidate.goal_message_id.is_some()
                    || !candidate.goal_messages.is_empty()
                    || candidate.goal_session_id.is_some()
                    || candidate.goal_command.is_some()
                    || match &candidate.native_session {
                        // A fresh harness that mints its own ids
                        // stages no selector at all (#3090); every
                        // other candidate names its asserted pin.
                        None => {
                            !(fresh.is_some() || fresh_revive(old).is_some())
                                || crate::harness::adapter(&old.harness)
                                    .is_some_and(|adapter| adapter.assigns_session_id())
                        }
                        Some(native) => native.source != "asserted",
                    }
                {
                    return Err(fail(
                        "orphaned revive candidate may have been launched; no automatic relaunch",
                    ));
                }
            }
            Some((staged, contents))
        } else {
            None
        };
        if self.record_bytes(source)? != content
            || self.revive_proof(old, Some(reproof_session(old, proof, planned)))? != *proof
            || directory_names(&held)? != entries
        {
            return Err(fail(
                "old generation or orphaned setup changed before recovery",
            ));
        }
        for (entry, bytes) in &artifacts {
            if artifact_bytes(&held, entry)? != *bytes {
                return Err(fail("orphaned revive artifact changed before preservation"));
            }
        }
        if let Some((staged, contents)) = staged.as_ref() {
            if Self::child_directory_identity(&held.file, "new")?
                != Some((staged.device, staged.inode))
                || directory_names(staged)? != contents.keys().cloned().collect()
            {
                return Err(fail(
                    "orphaned revive candidate changed before preservation",
                ));
            }
            for (entry, bytes) in contents {
                if artifact_bytes(staged, entry)? != *bytes {
                    return Err(fail(
                        "orphaned revive candidate bytes changed before preservation",
                    ));
                }
            }
        }
        Self::verify_pinned_agent_directory(&held)?;
        Self::verify_pinned_agent_directory(&parent)?;
        let destination = format!(".orphan-{}-{}", old.token, new_journal_id()?);
        rename_directory_noreplace_at(&parent.file, &old.token, &parent.file, &destination)?;
        parent
            .file
            .sync_all()
            .map_err(|error| fail(error.to_string()))?;
        if Self::child_directory_identity(&parent.file, &destination)?
            != Some((held.device, held.inode))
            || Self::child_directory_identity(&parent.file, &old.token)?.is_some()
        {
            return Err(fail("orphaned revive setup publication changed generation"));
        }
        Self::verify_pinned_agent_directory(&parent)?;
        if self.record_bytes(source)? != content
            || self.revive_proof(old, Some(reproof_session(old, proof, planned)))? != *proof
        {
            return Err(fail(
                "old presentation changed while preserving revive setup",
            ));
        }
        Ok(())
    }

    fn write_revive_journal(&self, old: Option<&Journal>, journal: &mut Journal) -> Result<()> {
        let root = pin_directory(&self.registry.join(".revives"), &journal.name)?;
        let file_name = format!("{}.json", journal.old_token);
        match old {
            Some(expected) if artifact_bytes(&root, &file_name)? != expected.expected_bytes => {
                return Err(fail("revive journal changed before update"));
            }
            None if fs::symlink_metadata(root.path.join(&file_name)).is_ok() => {
                return Err(fail("revive journal already exists"));
            }
            _ => {}
        }
        let content = document_bytes(journal)?;
        atomic_replace_bytes(&root, &file_name, &content).map_err(|error| *error.error)?;
        journal.expected_bytes = content;
        Ok(())
    }

    /// One dry row with the edge its revive would carry, blocked
    /// when nobody can judge that edge. The archived rows don't go
    /// through the plan document, and an archived report of a
    /// stopped manager is the case an operator most needs previewed.
    fn carried_edge_plan(&self, record: &AgentRecord, mut plan: Value) -> Value {
        let carried = self.planned_revive_edge(record);
        if plan["action"] == "revive" && carried["outcome"] == "unjudged" {
            plan["action"] = json!("blocked");
            plan["reason"] = json!(format!(
                "the carried edge can't be judged, so a real revive would refuse: {}",
                carried["error"].as_str().unwrap_or("unjudged")
            ));
        }
        plan["carried_edge"] = carried;
        plan
    }

    /// The carried edge for a plan that refuses rather than blocks a
    /// row: a replace or a switch plan promises a launch, so a
    /// registry nobody can judge is its refusal, not a footnote.
    fn planned_carried_edge_or_refuse(&self, record: &AgentRecord) -> Result<Value> {
        let carried = self.planned_revive_edge(record);
        if carried["outcome"] == "unjudged" {
            return Err(fail(format!(
                "the carried edge of {:?} can't be judged, so this plan won't promise a \
                 launch the real command would refuse: {}",
                record.name,
                carried["error"].as_str().unwrap_or("unjudged")
            )));
        }
        Ok(carried)
    }

    /// The bytes one ordinary save would write for `record`,
    /// launch stamp included, without choosing where they land.
    ///
    /// The archived rename below needs exactly that document in a
    /// directory no save form names: the live form writes the live
    /// path, and the staged form writes a revive candidate flat,
    /// which would flatten a nested archive nobody asked to
    /// migrate. `stamped_record` is the one place that stamp
    /// lives, and `document` keeps whichever form the archive was
    /// decoded from.
    fn stamped_record_bytes(record: &AgentRecord) -> Result<Vec<u8>> {
        document_bytes(&Self::stamped_record(record).document()?)
    }

    /// Write the judged `running` record into its archive, then
    /// rename that directory back, so a crash on either side of
    /// the rename leaves a state the next revive recognizes.
    ///
    /// The judgement itself runs before this, where the record
    /// sits, so a malformed departure marker or a snapshot nobody
    /// can read refuses beside an untouched archive. Saving after
    /// the rename, as this once did, covered a refused save with a
    /// rollback but not a process that simply stopped: the live
    /// `stopped` record stood exactly as the refusal would have
    /// left it, and `--archived` then saw it first and handed it
    /// to a live revive that refuses a lifecycle that isn't
    /// running. Writing first removes that state rather than
    /// teaching anything to recognize it.
    ///
    /// Each crash point retries through the ordinary routes. The
    /// atomic write itself lands whole or not at all, so a crash
    /// inside it leaves the original bytes or the judged ones. An
    /// archive already holding the judged record needs no special
    /// case on the rerun, because neither branch asks an archive
    /// to be `stopped`: the rerun reads it fresh under the locks,
    /// rejudges the carried edge and clears the departure markers
    /// again as the tree then stands, and writes what that judgement
    /// settles. Nothing here passes through the exact-bytes repeat
    /// a stale retirement makes, whose judged bytes an operator
    /// pinned by digest for a different operation; that repeat
    /// refusing an archive a crashed revive already marked
    /// running is its proof working, and the revive rerun is the
    /// way forward. After the rename the record stands live and
    /// `running`, so the top of `revive_archived` hands it to the
    /// live revive, which rejudges it under its own locks before
    /// anything launches and clears a recorded stop as it goes.
    ///
    /// A rename that refuses in ordinary service — a queue a
    /// delivery recreated at the destination is the reachable one,
    /// since that directory holds no record and still blocks the
    /// rename — puts the exact bytes the judgement read back into
    /// the archive. An operator who mistyped nothing shouldn't
    /// lose the digest a stale retirement pinned, or find a
    /// `running` archive, over a failure this process saw and
    /// could undo. Departure markers the judgement cleared don't
    /// come back with those bytes; they named a departure this
    /// revive already judged over, and clearing them again is
    /// what the rerun does anyway. When the restore won't land
    /// either, the archive keeps the judged record and the error
    /// says so, because that state is still one the rerun takes.
    ///
    /// This write takes no pin check, and it isn't a save: the
    /// record isn't live, the caller holds binding and the name's
    /// lifecycle lock, and each branch settled the journals before
    /// judging — the headless branch blocks on a pane journal and a
    /// rename journal in its preflight, and the interactive branch
    /// asks after the lane's own pane journal under those same
    /// locks and hands the lane to `revive` before anything
    /// renames, so no journal pins the bytes this writes.
    fn rename_archived_back(
        &self,
        archived: &Path,
        destination: &Path,
        pinned: &PinnedAgentDirectory,
        judged_bytes: &[u8],
        record: &AgentRecord,
    ) -> Result<()> {
        // The judgement read these bytes under the locks, and the
        // snapshot it took cleared markers beside the record
        // rather than in it. Anything else standing here now was
        // written by somebody who ignored those locks, so this
        // refuses beside an untouched archive instead of judging
        // one generation and renaming another.
        if self.record_bytes(pinned)? != judged_bytes {
            return Err(fail(format!(
                "archived agent {:?} changed while its revive was being judged; \
                 run the revive again, because nothing was renamed",
                record.name
            )));
        }
        let running = Self::stamped_record_bytes(record)?;
        atomic_replace_bytes(pinned, "agent.json", &running).map_err(|error| *error.error)?;
        checkpoint("archive-running")?;
        if let Err(error) = fs::rename(archived, destination) {
            return match atomic_replace_bytes(pinned, "agent.json", judged_bytes) {
                Ok(_) => Err(fail(format!(
                    "the archive of {:?} couldn't be renamed back ({error}); its record \
                     stands at {} with the exact bytes this revive judged, so nothing \
                     changed and the revive can run again once {} is clear",
                    record.name,
                    archived.display(),
                    destination.display()
                ))),
                Err(restore) => Err(fail(format!(
                    "the archive of {:?} couldn't be renamed back ({error}), and its \
                     original bytes couldn't be restored either ({}); the archive at {} \
                     holds the judged running record, which a rerun of this revive \
                     recognizes and judges again",
                    record.name,
                    restore.error,
                    archived.display()
                ))),
            };
        }
        checkpoint("archive-restored")?;
        // The rename landed, so a durability failure here isn't a
        // reason to undo anything: the live running record is the
        // state a rerun takes either way, and the error names it.
        for parent in [archived.parent(), destination.parent()]
            .into_iter()
            .flatten()
        {
            agent::sync_directory(parent).map_err(|error| {
                fail(format!(
                    "{:?} stands live and running at {}, but the rename's durability \
                     is uncertain ({error}); rerun the revive to finish it",
                    record.name,
                    destination.display()
                ))
            })?;
        }
        Ok(())
    }

    /// The journals an archived revive doesn't own, refused before
    /// the rename back creates the name again. A rename or restart
    /// journal reserving it wins here as it does at start, beside
    /// the lane's own revive journal as much as without one, and a
    /// malformed departure marker fails closed beside them; both
    /// are errors, dry run included, rather than a blocked row.
    /// The lane's own revive journal deliberately isn't one of
    /// them, which is why this isn't the creation reservation: the
    /// headless branch blocks on a pane journal in its preflight,
    /// dry row included, and an interactive lane goes directly to
    /// `revive`, which finishes that journal from the exact stopped
    /// archive it pinned. Refusing it here would make that journal
    /// unreachable by the rerun its error names. An interactive
    /// archive whose only pin is a switch or replace journal is
    /// the other deliberate exception, and its caller proves that
    /// shape through `archived_switch_only` before skipping this:
    /// the rerun that journal names loads a live record, so the
    /// rename back is the escape and the live revive refuses by
    /// name over it.
    fn refuse_archived_revive_strangers(&self, agent_name: &str) -> Result<()> {
        super::coordination::read_departures(&self.registry).require_clean()?;
        self.refuse_stranger_journals("revive", &[agent_name], None, Some(agent_name), None)
    }

    /// Revive a record `stop` archived (#741): restore the newest `archive/<name>-<token>`
    /// directory as the live record, mark it running, then revive it. A live record wins.
    pub fn revive_archived(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
    ) -> Result<Value> {
        if self.read_record(agent_name).is_ok() {
            return self.revive(agent_name, dry_run, expected_token, startup_timeout);
        }
        if !self.record_absent(agent_name)? {
            // A live record nobody can read isn't an absent one, and
            // renaming an archive over it would destroy the very
            // generation an operator has to repair.
            return match self.read_record(agent_name) {
                Ok(_) => self.revive(agent_name, dry_run, expected_token, startup_timeout),
                Err(error) => Err(error),
            };
        }
        let archive = self.registry.join("archive");
        let archived = newest_archive(&archive, agent_name).ok_or_else(|| {
            fail(format!(
                "unknown agent {agent_name:?}; no archived record either"
            ))
        })?;
        let (pinned_archive, stored, stored_bytes) = read_record_at(&archived, agent_name)?;
        // An interactive lane with its own pane journal isn't an
        // archived restore at all. That journal pinned the exact
        // stopped bytes in this archive — a crash after
        // `finish_revive` archived the old generation and before it
        // published the candidate leaves just this shape — so the
        // rename path below, which rejudges the edge, clears the
        // finished stamp and marks the record running first, would
        // destroy the artifact the journal judges whenever a stamp
        // or a stale edge changed the bytes, and its dry run would
        // promise an ordinary restore instead of the pending
        // journal's plan. `revive` already finishes a journal with
        // no live record, dry plan included, so the lane goes
        // directly there with the caller's token, timeout and dry
        // flag, before this path judges the archive at all. A
        // stranger reserving the name still wins first, dry run
        // included, because the archived route's fence is an error
        // rather than the blocked row a plain revive's dry plan
        // returns. A headless lane stays below instead: its branch
        // blocks on a pane journal, dry row included, since no
        // wrapper launch wrote one beside it. The interactive
        // branch asks again under its locks, since this read holds
        // none.
        if !stored.is_headless() && self.revive_journal_standing(&[agent_name])? {
            self.refuse_archived_revive_strangers(agent_name)
                .map_err(|error| {
                    self.named_switch_refusal(
                        error,
                        agent_name,
                        &stored.token,
                        "a bare revive",
                        None,
                    )
                })?;
            return self.revive(agent_name, dry_run, expected_token, startup_timeout);
        }
        // Checked where it sits (#1603 agentctl-orphaned-harness), before
        // the dry-run answer and before the rename: a disagreement must
        // not restore the record and mark it running first.
        refuse_session_disagreement(&stored, "revive")?;
        // The dry plan names the switch fence where the record
        // sits, when that journal is the archive's only pin. A real
        // interactive revive still renames it back first, on
        // purpose: the live revive then refuses by name, and the
        // record is where the switch or replace rerun it names can
        // find and revive it, which an archived record isn't. Any
        // other stranger, a pending journal included, keeps the
        // strict error before the rename, and a headless lane does
        // too, since no switch rerun can revive a wrapper. The
        // locked branches ask again, since this read holds no lock.
        let switch_only = self.archived_switch_only(agent_name)?;
        if dry_run && switch_only {
            if let Some(reason) = self.switch_journal_refusal(&stored, "a bare revive") {
                return Ok(self.carried_edge_plan(
                    &stored,
                    json!({"name": agent_name, "archived": archived,
                           "action": "blocked", "reason": reason,
                           "slot": stored.slot}),
                ));
            }
        }
        if stored.is_headless() || !switch_only {
            self.refuse_archived_revive_strangers(agent_name)
                .map_err(|error| {
                    self.named_switch_refusal(
                        error,
                        agent_name,
                        &stored.token,
                        "a bare revive",
                        None,
                    )
                })?;
        }
        // A headless lane is judged whole where it sits (#3328), for the
        // same reason and one more: this path used to rename the record
        // back, mark it running, and only then learn that no revive
        // existed for it, which left a dead running record behind a
        // refusal. A marker, a held lock, a moved slot, a replaced
        // token or a pending pane journal now refuses before the rename,
        // and a dry run says the same thing the real one would.
        if stored.is_headless() {
            // The checks the live revive makes first, made here too,
            // because this path now renames and launches itself rather
            // than handing a restored record to `revive` afterwards.
            name(agent_name)?;
            if startup_timeout.is_zero() || startup_timeout > Duration::from_secs(300) {
                return Err(fail("startup timeout must be between 0 and 300 seconds"));
            }
            if expected_token.is_some_and(|value| !expected_token_valid(value)) {
                return Err(fail("expected-token is invalid"));
            }
            agent::validate_private_directory(&self.registry, "agent registry", false)?;
            // A real revive takes the lifecycle lock before it judges
            // anything (#3328 review), and keeps it through the rename
            // and into the launch. Judging first left a window in which
            // a start, a stop or the same archived revive could put a
            // live record back under this name, and the rename would
            // then land on top of whatever they made. A dry run takes
            // no lock, as the live plan doesn't: it says what the real
            // one would judge, without making anybody wait for it.
            // Binding comes before the lifecycle lock, in the one
            // global order, and it stands through the rename. A debt
            // amendment decides nobody answers to a published token
            // under binding, and a departure preparation plans its
            // snapshot under it too, so a rename back that skipped
            // binding could land a live record in the middle of
            // either judgement. It drops before the launch, which
            // needs no tree lock and may send.
            let mut binding = None;
            let held = if dry_run {
                None
            } else {
                binding = Some(chat_binding_lock(&self.registry)?);
                let lock = self.lock(agent_name)?;
                if self.read_record(agent_name).is_ok() {
                    // Somebody restored or started this name while the
                    // lock was waited for, so the live record wins, as
                    // it does at the top of this function.
                    drop(lock);
                    drop(binding);
                    return self.revive(agent_name, dry_run, expected_token, startup_timeout);
                }
                self.refuse_live_alias(agent_name)?;
                self.refuse_archived_revive_strangers(agent_name)
                    .map_err(|error| {
                        self.named_switch_refusal(
                            error,
                            agent_name,
                            &stored.token,
                            "a bare revive",
                            None,
                        )
                    })?;
                Some(lock)
            };
            // Read where it sits again under the lock: the copy above
            // only settled which branch this is, and an archive another
            // operation rewrote meanwhile must be judged as it stands.
            let (pinned_archive, stored, stored_bytes) = if held.is_some() {
                let (pinned_archive, stored, stored_bytes) = read_record_at(&archived, agent_name)?;
                if !stored.is_headless() {
                    return Err(fail(format!(
                        "archived agent {agent_name:?} changed meanwhile; run the revive again"
                    )));
                }
                refuse_session_disagreement(&stored, "revive")?;
                (pinned_archive, stored, stored_bytes)
            } else {
                (pinned_archive, stored, stored_bytes)
            };
            if expected_token.is_some_and(|value| !token_matches(value, &stored.token)) {
                return Err(fail("agent was replaced before revive"));
            }
            let mut running = stored.clone();
            running.lifecycle = "running".to_owned();
            // The journal first, as the live revive asks it: that check
            // living only there left this path renaming the record back
            // and marking it running before it met the refusal.
            let blocked = match self.pane_journal_block(agent_name)? {
                Some(reason) => Some(reason),
                None => match self.headless_revive_state(&running, &archived, None, None) {
                    super::headless::WrapperState::Dead => None,
                    super::headless::WrapperState::Alive(_) => Some(format!(
                        "a wrapper still answers for the archived headless agent {agent_name:?}; \
                         refusing to rename its record back beside a live wrapper"
                    )),
                    super::headless::WrapperState::Blocked(reason) => Some(reason),
                },
            };
            if let Some(reason) = blocked {
                return if dry_run {
                    Ok(self.carried_edge_plan(
                        &stored,
                        json!({"name": agent_name, "archived": archived, "action": "blocked",
                              "reason": reason, "slot": stored.slot,
                              "native_session": Self::headless_plan_session(&stored)}),
                    ))
                } else {
                    Err(fail(reason))
                };
            }
            if dry_run {
                return Ok(self.carried_edge_plan(
                    &stored,
                    json!({"name": agent_name, "archived": archived, "action": "revive",
                    "slot": stored.slot,
                    "native_session": Self::headless_plan_session(&stored),
                    "detail": "archived headless record would be restored and its wrapper relaunched in place"}),
                ));
            }
            // The carried edge is rejudged and the finished stamp
            // dropped where the record sits, under the lifecycle
            // lock already held and the cap leaf the helper takes,
            // and only then does anything rename. The snapshot
            // rebuilds the tree with this record standing in for
            // whatever it held under the name, so an archived lane
            // judges exactly as a renamed one would — while a
            // malformed departure marker, or any other snapshot
            // refusal, leaves the archive untouched instead of
            // stranding a live `stopped` record that `--archived`
            // would then hand to a live revive, which refuses a
            // lifecycle that isn't running. The park field rides
            // raw either way.
            let mut record = stored.clone();
            let carried = self.rejudge_revive_edge_under_lifecycle(&mut record)?;
            record.lifecycle = "running".to_owned();
            // The rename, the running mark and the launch all happen
            // under the lock the judgement was made under, and the
            // live revive judges the restored record once more before
            // it launches, so nothing here trusts a stale directory.
            let destination = self.directory(agent_name)?;
            self.rename_archived_back(
                &archived,
                &destination,
                &pinned_archive,
                &stored_bytes,
                &record,
            )?;
            // Reviving an archived record is an explicit start: a stop
            // recorded before the retire that archived it must not make
            // the revived wrapper exit at once (#2695).
            crate::headless::control::clear_stop_marker(&destination)
                .map_err(|error| fail(format!("{agent_name}: clear the recorded stop: {error}")))?;
            drop(binding);
            let mut result =
                self.revive_headless(agent_name, false, expected_token, false, None, None, held)?;
            result["carried_edge"] = carried;
            return Ok(result);
        }
        if dry_run {
            return Ok(self.carried_edge_plan(
                &stored,
                json!({"name": agent_name, "archived": archived, "action": "revive",
                "detail": "archived record would be restored and revived"}),
            ));
        }
        // The rename back takes binding and then the lifecycle lock,
        // which this path used to skip entirely: an unlocked rename
        // could join the tree mid-preparation, land a record in the
        // middle of a debt amendment's scan, and leave the rejudged
        // edge with no lock set to stand under. A same-name record
        // that appeared meanwhile wins, as it does on the headless
        // branch. Both locks drop before the revive below, which
        // takes its own in global order.
        let binding = chat_binding_lock(&self.registry)?;
        let held = self.lock(agent_name)?;
        if self.read_record(agent_name).is_ok() {
            drop(held);
            drop(binding);
            return self.revive(agent_name, dry_run, expected_token, startup_timeout);
        }
        self.refuse_live_alias(agent_name)?;
        // The escape is proved again under the locks that exclude
        // the claimants. A revive or rename journal, or an ordinary
        // restart, that landed during the wait takes the lane back
        // to the strict fence.
        let switch_escape = self.archived_switch_only(agent_name)?;
        if !switch_escape {
            self.refuse_archived_revive_strangers(agent_name)
                .map_err(|error| {
                    self.named_switch_refusal(
                        error,
                        agent_name,
                        &stored.token,
                        "a bare revive",
                        None,
                    )
                })?;
        }
        // Judged where it sits again under the locks, as the headless
        // branch does: the copy above only chose this branch.
        let (pinned_archive, stored, stored_bytes) = read_record_at(&archived, agent_name)?;
        // The lane's own pane journal again, under the locks that
        // exclude the revive that would write one: the stranger fence
        // above exempts it, so a journal that landed while the locks
        // were waited for would otherwise meet the rename the check
        // at the top exists to keep it away from. A record that
        // turned headless in the same gap blocks on the journal
        // instead, as its own branch would have.
        if self.revive_journal_standing(&[agent_name])? {
            if stored.is_headless() {
                if let Some(reason) = self.pane_journal_block(agent_name)? {
                    return Err(fail(reason));
                }
            } else {
                drop(held);
                drop(binding);
                return self.revive(agent_name, dry_run, expected_token, startup_timeout);
            }
        }
        if switch_escape && stored.is_headless() {
            // The escape belongs to a pane the switch rerun can
            // revive, and this record isn't one any more.
            self.refuse_archived_revive_strangers(agent_name)
                .map_err(|error| {
                    self.named_switch_refusal(
                        error,
                        agent_name,
                        &stored.token,
                        "a bare revive",
                        None,
                    )
                })?;
        }
        refuse_session_disagreement(&stored, "revive")?;
        if expected_token.is_some_and(|value| !token_matches(value, &stored.token)) {
            return Err(fail("agent was replaced before revive"));
        }
        // The edge judges before the rename here too, for the
        // headless branch's reason: a refusal after it would leave
        // a live `stopped` record no revive will take.
        let mut record = stored.clone();
        let carried = self.rejudge_revive_edge_under_lifecycle(&mut record)?;
        record.lifecycle = "running".to_owned();
        let destination = self.directory(agent_name)?;
        self.rename_archived_back(
            &archived,
            &destination,
            &pinned_archive,
            &stored_bytes,
            &record,
        )?;
        // Reviving an archived record is an explicit start: a stop recorded before the
        // retire that archived it must not make the revived wrapper exit at once (#2695).
        if record.is_headless() {
            crate::headless::control::clear_stop_marker(&destination)
                .map_err(|error| fail(format!("{agent_name}: clear the recorded stop: {error}")))?;
        }
        drop(held);
        drop(binding);
        let mut result = self.revive(agent_name, dry_run, expected_token, startup_timeout)?;
        // The revive below rejudges again before it mints, so this is
        // what the rename itself settled, markers included.
        result["archived_carried_edge"] = carried;
        Ok(result)
    }

    /// Plan or recover one dead, owned interactive generation without replaying its queue.
    pub fn revive(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
    ) -> Result<Value> {
        self.revive_with(agent_name, dry_run, expected_token, startup_timeout, false)
    }

    /// Revive only a recorded native session: discovery and binding are
    /// refused before any candidate or launch write, so a session-less
    /// record is left exactly as found (`team act`, #1559).
    pub(crate) fn revive_recorded_only(
        &self,
        agent_name: &str,
        startup_timeout: Duration,
    ) -> Result<Value> {
        // `team act` needs the lane up, so a standing debt settles
        // first rather than standing in for the revive. A lane with no
        // recorded conversation still meets its refusal untouched,
        // and a journal still wins inside the revive itself.
        if self
            .read_record(agent_name)
            .is_ok_and(|record| record.is_headless() || has_recorded_conversation(&record))
            && !self.revive_journal_standing(&[agent_name])?
        {
            if let Some(settled) = self.settle_revive_debts_for(agent_name)? {
                if settled["revive_debt_standing"] == true {
                    return Err(fail(format!(
                        "a revive debt for {agent_name:?} still stands ({}), so nothing \
                         was launched beside it",
                        settled["debt_outcomes"]
                    )));
                }
            }
        }
        self.revive_with_mode(
            agent_name,
            false,
            None,
            startup_timeout,
            false,
            true,
            None,
            false,
            None,
        )
    }

    /// Wait for an idle turn with nothing queued, exit the harness in
    /// the captured record's pane gracefully, and prove the bare shell.
    /// Shared by restart and the gentle shutdown.
    fn exit_to_shell(
        &self,
        record: &AgentRecord,
        when_idle: bool,
        wait_timeout: Duration,
    ) -> Result<()> {
        // The gentle shutdown owns no journal and no marker, so it
        // fences every one: a handoff journal stands beside a live
        // harness whose rerun only finishes owed work, and exiting it
        // would strand the switch, while a departing lane isn't one a
        // restore should bring back. Once before the wait, so a lane
        // bound for idleness doesn't burn its timeout, and again in
        // the hook, where it binds under the exit's lock.
        let fence = || -> Result<()> {
            self.refuse_stranger_journals("the gentle shutdown", &[&record.name], None, None, None)
                .map_err(|error| {
                    self.named_switch_refusal(
                        error,
                        &record.name,
                        &record.token,
                        "a gentle shutdown",
                        None,
                    )
                })?;
            self.refuse_departure_pin("the gentle shutdown", &record.name, &record.token)
        };
        fence()?;
        self.exit_to_shell_stopping(
            record,
            when_idle,
            wait_timeout,
            false,
            false,
            false,
            &mut ExitNotes::default(),
            &|_| Ok(()),
            &|_| fence(),
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn exit_to_shell_stopping(
        &self,
        record: &AgentRecord,
        when_idle: bool,
        wait_timeout: Duration,
        stop_background_tasks: bool,
        discard_queued_input: bool,
        // Only a forced replace may clear the draft its own interrupt
        // returned; a plain restart never clears a human's (#3137).
        clear_returned_draft: bool,
        notes: &mut ExitNotes,
        // What each poll's queued prompts mean to the caller. A restart
        // simply waits for them to drain; a replace applies its pending
        // policy here, inside the one wait, so a prompt arriving while
        // the lane finishes is refused or cancelled by name instead of
        // draining unseen into the old session (#3137 review).
        on_pending: OnPending<'_>,
        // Persists the captured notes once they are known and before
        // `/exit` is typed: a restart journals them at `exiting`, so an
        // interruption during the exit loses no list (#2838). It runs
        // under the lifecycle lock after the final idle-and-empty-queue
        // proof, which is also where a replace preflights its slot, so
        // no second, weaker poll stands beside this one. The gentle
        // shutdown persists nothing.
        before_exit: &dyn Fn(&ExitNotes) -> Result<()>,
        preparation: Option<&ExitPreparation<'_>>,
    ) -> Result<()> {
        let agent_name = record.name.as_str();
        let harness = record.harness.as_str();
        let Some(pane) = record.pane_id.as_deref() else {
            return Err(fail(format!(
                "agent '{agent_name}' has no recorded pane to exit"
            )));
        };
        let deadline = std::time::Instant::now() + wait_timeout;
        // Idle is the verified status `agentctl status` reports (#2838
        // agentctl-model-failure-idle), never the raw Herdr report: a Muse
        // pane whose turn ended on a model failure reads idle from its
        // pinned-process screen proof while Herdr still says working, and
        // restart must agree with status or it waits forever. The proof
        // reads the captured record's exact pane through its workspace
        // client, never the name: resolving the name again would route
        // through checked session resolution and scan the workspace on
        // every poll, and could land on a pane this exit does not target.
        // The record on disk is re-read around each proof only to bind it
        // to the capture, so a pane moved or a generation reused while
        // waiting refuses at once instead of being exited. The detail
        // names the blocker a refusal reports.
        let bound = |this: &Self| -> Result<()> {
            let current = this.load(agent_name).map_err(|error| {
                fail(format!(
                    "'{agent_name}' record changed while waiting to exit pane {pane}: {error}; nothing was exited"
                ))
            })?;
            if current.token != record.token
                || current.pane_id.as_deref() != Some(pane)
                || current.harness != harness
            {
                return Err(fail(format!(
                    "'{agent_name}' changed while waiting to exit: its record no longer names pane {pane} running {harness} under the captured generation; nothing was exited"
                )));
            }
            Ok(())
        };
        let idle = |this: &Self| -> Result<(bool, String)> {
            bound(this)?;
            // The caller's policy sees this poll's queue first, then
            // the queue is read again: a policy that cancelled an
            // arrival has emptied it, and one that refuses has already
            // returned its own error.
            match this.pending_prompts(agent_name) {
                Ok(pending) => on_pending(&pending)?,
                Err(error) => return Ok((false, format!("queue unreadable: {error}"))),
            }
            match this.pending_prompts(agent_name) {
                Ok(pending) if !pending.is_empty() => {
                    return Ok((false, format!("{} prompt(s) queued", pending.len())));
                }
                Ok(_) => {}
                Err(error) => return Ok((false, format!("queue unreadable: {error}"))),
            }
            // A harness that died while the wait ran is already out,
            // once its queue has been judged above. Polling its pane
            // for an idle status would wait out the whole deadline on
            // a shell, and typing `/exit` into that shell isn't an
            // exit at all.
            if this.revive_liveness(record) == ProcessLiveness::Dead {
                bound(this)?;
                return Ok((true, "dead".to_owned()));
            }
            let client = this.workspace_client(record);
            let info = match AgentApi::pane_info(&client, pane) {
                Ok(info) => info,
                Err(error) => return Ok((false, format!("pane unreadable: {error}"))),
            };
            if info.pane_id != pane {
                return Err(fail(format!(
                    "'{agent_name}' idle proof came from pane {}, not the exit pane {pane}; nothing was exited",
                    info.pane_id
                )));
            }
            if let Some(reported) = info.agent.as_deref().filter(|agent| *agent != harness) {
                return Err(fail(format!(
                    "'{agent_name}' pane {pane} reports {reported}, not the captured {harness}; nothing was exited"
                )));
            }
            bound(this)?;
            let detail = match &info.reported_status {
                Some(reported) if reported != &info.status => {
                    format!("{} (Herdr reports {reported})", info.status)
                }
                _ => info.status.clone(),
            };
            Ok((matches!(info.status.as_str(), "idle" | "done"), detail))
        };
        // One probe per poll: its result decides the wait and names the
        // last status a deadline refusal reports.
        let mut poll = idle(self)?;
        if !poll.0 && !when_idle {
            return Err(fail(format!(
                "'{agent_name}' is not idle with an empty queue (status {}); rerun with --when-idle to wait",
                poll.1
            )));
        }
        // The wait and the locked flap check are one loop, because a
        // caller that asked to wait shouldn't lose to what arrived
        // during the three seconds between them: a finish-first
        // prompt queued there is exactly what the wait exists to
        // drain, and refusing it as "did not stay idle" read as
        // flaky (#3137 review). A caller that didn't ask to wait
        // still gets that refusal.
        let (_lock, detail) = loop {
            while !poll.0 {
                if std::time::Instant::now() >= deadline {
                    return Err(fail(format!(
                        "'{agent_name}' did not become idle within {wait_timeout:?} (last status {}); nothing was exited{}",
                        poll.1,
                        preparation.map(|p| format!("; {}", (p.timeout_note)())).unwrap_or_default()
                    )));
                }
                std::thread::sleep(Duration::from_millis(250));
                poll = idle(self)?;
            }
            // Idle twice, seconds apart: Herdr status flaps. A dead
            // harness doesn't flap, though the locked proof below
            // still judges its queue again.
            if poll.1 != "dead" {
                std::thread::sleep(Duration::from_secs(3));
            }
            // The when-idle wait ran first, with today's mutating
            // pending policy on its polls, since that policy is what
            // the wait is for. Each attempt now judges the slot, the
            // screen, the composer and the queue policy without the
            // lifecycle lock, prepares with its narrow set, and only
            // then retakes the lock below. A harness that died during
            // the wait reaches this same loop, which is where it
            // belongs.
            if let Some(preparation) = preparation {
                if !(preparation.before_lock)()? {
                    poll = (
                        false,
                        "work arrived before the exit could prepare".to_owned(),
                    );
                    continue;
                }
            }
            // The agent's lifecycle lock covers the final proof
            // through the bare shell (#3090). Every managed send and
            // drain holds it while typing, so no concurrent send can
            // land between the idle proof and `/exit`. It isn't taken
            // for the idle wait above, because a queued prompt must
            // still be able to drain while `--when-idle` waits, and a
            // re-wait drops it for the same reason.
            let lock = self.lock(agent_name)?;
            let (stayed, detail) = idle(self)?;
            if stayed {
                if let Some(preparation) = preparation {
                    (preparation.final_proof)()?;
                }
                break (lock, detail);
            }
            // Work arriving during preparation doesn't refuse a
            // `--when-idle` replace. The `Refuse` policy and an
            // unreadable queue or pane sit outside that, and `idle`
            // already answered those: a refusal is an error, and an
            // unreadable poll didn't stay idle, so it re-waits like
            // any other busy status rather than exiting on it.
            if let Some(preparation) = preparation {
                (preparation.locked_proof_failed)()?;
            }
            if !when_idle {
                return Err(fail(format!(
                    "'{agent_name}' did not stay idle (status {detail}); nothing was exited"
                )));
            }
            drop(lock);
            poll = (false, detail);
        };
        if detail == "dead" {
            // Already out, with the queue judged and the lifecycle
            // lock held: the caller's before-exit work (a replace's
            // slot preflight included) still runs at this same proof,
            // and no screen, draft or `/exit` stands between them.
            bound(self)?;
            before_exit(notes)?;
            return Ok(());
        }
        // Right before the exit: the harness's own queued UI inputs are
        // not in agentctl's queue and no resume replays them (#2045),
        // and a restart's panel capture reads the same screen (#2838).
        // A read that fails refuses, naming the failure: an unread
        // screen proves neither check empty, whatever the harness.
        let screen = self
            .client
            .read(pane, "visible", Some(200))
            .map_err(|error| {
                fail(format!(
                    "'{agent_name}' pane screen could not be read before exit ({error}), so its queued UI input and background panel cannot be checked; nothing was exited"
                ))
            })?;
        check_queued_ui_input(
            agent_name,
            harness,
            &screen,
            discard_queued_input,
            &mut notes.discarded_queued_input,
        )?;
        if clear_returned_draft {
            // Force's interrupt returns queued input to the composer
            // (#3137); the same consent clears exactly that draft and
            // proves the composer empty before /exit.
            let (_, draft, _) = crate::agent_watch::editor_draft(harness, &screen);
            if let Some(draft) = draft {
                notes
                    .discarded_queued_input
                    .push(format!("composer draft ({})", draft.describe()));
                for key in crate::submission::CLEAR_ROW_KEYS {
                    self.client.send_keys(pane, key)?;
                }
                let screen = self.client.read(pane, "visible", Some(200)).map_err(|e| {
                    fail(format!(
                        "pane unreadable after clearing the returned draft: {e}"
                    ))
                })?;
                check_composer_draft(agent_name, harness, &screen)?;
            }
        } else {
            check_composer_draft(agent_name, harness, &screen)?;
        }
        // Same screen, same moment: the panel items this exit stops,
        // for a restart (the gentle shutdown captures none).
        if let Some(stopped) = notes.stopped_background_items.as_mut() {
            check_background_panel(agent_name, harness, &screen, stop_background_tasks, stopped)?;
        }
        bound(self)?;
        before_exit(notes)?;
        // Pi quits with /quit; /exit is not one of its commands and
        // would go to the model as a prompt (#3126 agentctl-pi-driver).
        self.client
            .run(pane, if harness == "pi" { "/quit" } else { "/exit" })?;
        std::thread::sleep(Duration::from_millis(500));
        let screen = self
            .client
            .read(pane, "visible", Some(200))
            .unwrap_or_default();
        if screen.contains("Exit and stop tasks") {
            if stop_background_tasks {
                // The operator confirmed the listed tasks are stale:
                // accept the dialog's stop-tasks choice and continue.
                let _ = self.client.send_keys(pane, "Enter");
            } else {
                let _ = self.client.send_keys(pane, "Escape");
                return Err(fail(format!(
                    "'{agent_name}' has background tasks (its exit dialog appeared); finish or stop them, note what to re-arm, then restart (or pass --stop-background-tasks when the agent confirms they are stale)"
                )));
            }
        }
        let shell_deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut shelled = false;
        while std::time::Instant::now() < shell_deadline {
            if self.client.pane_is_idle_shell(pane)? {
                shelled = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        if !shelled {
            let _ = self.client.send_keys(pane, "ctrl+c");
            std::thread::sleep(Duration::from_secs(1));
            let screen = self
                .client
                .read(pane, "visible", Some(200))
                .unwrap_or_default();
            if screen.contains("Local work is still active") {
                let _ = self.client.send_keys(pane, "Escape");
                return Err(fail(format!(
                    "'{agent_name}' has scheduled tasks or a paused goal (its exit dialog appeared); record the cron lines and goal text to restore after resume, then restart"
                )));
            }
            let _ = self.client.send_keys(pane, "ctrl+c");
            let deadline = std::time::Instant::now() + Duration::from_secs(60);
            while std::time::Instant::now() < deadline {
                if self.client.pane_is_idle_shell(pane)? {
                    shelled = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        if !shelled {
            return Err(fail(format!(
                "'{agent_name}' did not exit to a bare shell; it did not exit"
            )));
        }
        Ok(())
    }

    /// The standing switch or replace journal for this name, wherever its
    /// token filename stands. A crash between the revive minting a new
    /// token and the journal moving under it must not make the operation
    /// invisible (#3137 review). This loose reader only discovers a
    /// rerun, and the claim then re-reads that journal word for word
    /// and fences strangers through the strict readers; nothing may
    /// use it as a fence, since it skips what it can't parse and takes
    /// the first match it finds. The exact bytes come back beside the
    /// document, because a debt settles before the claim runs and may
    /// only settle beside the journal this run actually judged.
    fn switch_journal_at(&self, record: &AgentRecord) -> Option<(PathBuf, Value, Vec<u8>)> {
        self.switch_journals_at(record).into_iter().next()
    }

    /// Every switch or replace journal that same loose read finds
    /// naming this lane, the exact-token copy first. A crash between
    /// the handoff copy landing under the new token and the old
    /// copy's unlink leaves both, and the rerun finds the exact copy
    /// first, so success mayn't treat the first one as the only one
    /// when it closes them. It's no more a fence in the plural than
    /// it is alone: what stands, and who owns it, still comes from
    /// the strict readers.
    fn switch_journals_at(&self, record: &AgentRecord) -> Vec<(PathBuf, Value, Vec<u8>)> {
        let directory = self.registry.join(".restarts");
        let exact = directory.join(format!("{}.json", record.token));
        let mut paths = vec![exact.clone()];
        if let Ok(entries) = fs::read_dir(&directory) {
            let mut rest: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|path| path != &exact)
                .collect();
            rest.sort_unstable();
            paths.extend(rest);
        }
        paths
            .into_iter()
            .filter_map(|path| {
                let bytes = fs::read(&path).ok()?;
                let doc: Value = serde_json::from_slice(&bytes).ok()?;
                ((doc["name"] == record.name
                    || doc["replace"]["new_name"].as_str() == Some(record.name.as_str()))
                    && doc.get("harness_switch").is_some())
                .then_some((path, doc, bytes))
            })
            .collect()
    }

    /// Remove every crash copy of this operation's switch or
    /// replace journal except `current`, whose caller removes it
    /// last. Success used to remove only the exact-token handoff
    /// copy and clear the marker, so the `exited` copy a crash
    /// during the journal move had left fenced everything: a switch
    /// rerun can't even reach it past the distinctness check, and a
    /// replace rerun exits the live, already-taught lane again. The
    /// claim exempts exactly these copies beside the journal it
    /// owns, which is what makes the rerun reachable at all, and
    /// both sides judge a copy the same way: the owned document
    /// whole, but for the phase, `brief_owed` and the departure
    /// account a reprepare patches into the current copy alone.
    /// Naming the lane
    /// isn't enough on either side, so a second operation that
    /// appeared during the handoff keeps its journal and fences
    /// the lane in its own words rather than going in this sweep.
    /// A copy that won't go stops the sweep before the marker clears
    /// or `current` goes, which leaves the reachable handoff journal
    /// and the marker standing for the rerun the note names.
    fn close_switch_journal_copies(
        &self,
        record: &AgentRecord,
        current: &Path,
    ) -> std::io::Result<()> {
        let journals = self.switch_journals_at(record);
        let Some((_, owned, _)) = journals.iter().find(|(path, _, _)| path == current) else {
            // Without the owned document nobody can say which of
            // the other files are its copies, and removing the
            // current file over that guess could strand one.
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "this run's journal won't read back, so its copies can't be told from \
                 another operation's",
            ));
        };
        let paths: Vec<PathBuf> = journals
            .iter()
            .filter(|(path, doc, _)| {
                path != current && super::coordination::same_switch_operation(owned, doc)
            })
            .map(|(path, _, _)| path.clone())
            .collect();
        for path in paths {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// Move this operation's journal into `handoff` under
    /// `token`, whole apart from the phase, and answer the path
    /// it stands at now. A journal already there isn't rewritten.
    ///
    /// The document deliberately keeps naming the generation the
    /// operation started under, its departure account included:
    /// the phase and the path are what prove a revive of `token`
    /// this operation's and what send a severing rerun down the
    /// handoff branch, where the account names the tokens whose
    /// markers clear and nobody is prepared again. The copy lands
    /// before the old unlink on purpose, since the other order
    /// could lose the journal whole; a crash or a failed unlink
    /// between them leaves a duplicate, which the rerun reads past
    /// (the exact-token handoff comes first) and success sweeps.
    /// A copy of this same operation already standing in
    /// `handoff` at the destination wins, because a concurrent
    /// rerun may have patched facts into it that this copy can't
    /// know. Anything else there is another journal, and the
    /// move refuses rather than landing over it, with this
    /// operation's journal left where it stood.
    fn move_switch_journal_to_handoff(&self, journal_path: &Path, token: &str) -> Result<PathBuf> {
        let retry = self
            .registry
            .join(".restarts")
            .join(format!("{token}.json"));
        let bytes = fs::read(journal_path)
            .map_err(|error| fail(format!("switch journal could not be read back: {error}")))?;
        let mut document: Value = serde_json::from_slice(&bytes)
            .map_err(|error| fail(format!("switch journal could not be parsed: {error}")))?;
        if retry == journal_path && document["phase"] == "handoff" {
            return Ok(retry);
        }
        if retry != journal_path {
            match fs::read(&retry) {
                Ok(standing) => {
                    let standing: Option<Value> = serde_json::from_slice(&standing).ok();
                    match standing.filter(|standing| {
                        super::coordination::same_switch_operation(&document, standing)
                    }) {
                        Some(standing) if standing["phase"] == "handoff" => {
                            let _ = fs::remove_file(journal_path);
                            return Ok(retry);
                        }
                        Some(_) => {}
                        None => {
                            return Err(fail(
                                "a different journal stands where this operation's \
                                 handoff journal belongs; it wasn't overwritten, and \
                                 this operation's journal remains where it stood, so \
                                 finish the journal that's in the way (or have an \
                                 operator remove it) and rerun the command",
                            ));
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(fail(format!(
                        "the journal standing where this handoff belongs could not be \
                         read: {error}"
                    )));
                }
            }
        }
        document["phase"] = json!("handoff");
        agent::atomic_json(&retry, &document)?;
        if retry != journal_path {
            let _ = fs::remove_file(journal_path);
        }
        Ok(retry)
    }

    /// The rerun that finishes one standing switch or replace
    /// journal, in the words every refusal and owed note shares.
    /// The escape rides beside it, because a fence without one
    /// turns a cancelled teaching into a wedge: inspection is
    /// what closes a journal whose teaching or brief an operator
    /// has already answered.
    fn switch_journal_rerun(name: &str, token: &str, doc: &Value) -> String {
        if doc.get("replace").is_some_and(Value::is_object) {
            return format!(
                "rerun `agentctl replace {name}` with the same brief (add \
                 --brief-inspected after inspecting the pane if its teaching or \
                 brief was cancelled, failed or lost)"
            );
        }
        match doc["harness_switch"]["profile"].as_str() {
            Some(profile) if !profile.is_empty() => format!(
                "rerun `agentctl restart {name} --switch-profile {profile} \
                 --expected-token {}` (add --orientation-inspected after \
                 inspecting the pane if its teaching was cancelled, failed or lost)",
                token_marker(token)
            ),
            _ => "rerun that harness switch (add --orientation-inspected after \
                  inspecting the pane if its teaching was cancelled, failed or lost)"
                .to_owned(),
        }
    }

    fn switch_journal_what(doc: &Value) -> String {
        if doc.get("replace").is_some_and(Value::is_object) {
            "replace".to_owned()
        } else {
            format!(
                "harness switch to {}",
                doc["harness_switch"]["harness"]
                    .as_str()
                    .unwrap_or("another harness")
            )
        }
    }

    /// The switch or replace journals reserving `name`, through the
    /// strict restart reader and beside the journal at
    /// `own_restart`, a crash copy of that same operation included.
    /// The loose reader above only discovers a rerun;
    /// a fence built on it skipped malformed documents, took the
    /// first match, and compared harnesses a published switch had
    /// already made equal. This reader refuses the whole set when
    /// one document can't be judged, pins a switch in every phase
    /// under either name, and leaves a plain restart's stale or
    /// planned journal to that restart's own rules.
    fn standing_switch_journals(
        &self,
        name: &str,
        own_restart: Option<&Path>,
    ) -> Result<Vec<(super::coordination::RestartJournalPin, Value)>> {
        let mut standing = Vec::new();
        let restarts = self.restart_journals()?;
        for pin in &restarts {
            if !pin.names.contains(name)
                || pin.operation == "interrupted restart"
                || super::coordination::restart_journal_is_own(&restarts, own_restart, pin)
            {
                continue;
            }
            // The strict reader just parsed this file, so a copy
            // that won't read back changed under the judgement and
            // earns the same refusal, never a skipped fence.
            let doc: Value = fs::read(&pin.path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                .ok_or_else(|| {
                    fail(format!(
                        "invalid restart journal: {}; nobody can say which record it pins",
                        display_token_shapes(&pin.path.display().to_string())
                    ))
                })?;
            standing.push((pin.clone(), doc));
        }
        Ok(standing)
    }

    /// Why `action` may not touch this lane while a switch or
    /// replace journal stands, when one does. The journal alone
    /// fences, in every phase and whatever harness the record now
    /// names: a published switch has already made the harnesses
    /// equal, so the old comparison let a plain restart overwrite
    /// the owed handoff journal at `planned` and remove it on
    /// success, and a stale sweep delete the copy left under an
    /// earlier token. Only the operation that wrote the journal may
    /// revive through it, naming it exactly as `own_restart`; a
    /// pending revive journal beside it belongs to that same rerun,
    /// so a bare revive refuses rather than publishing a lane the
    /// owning operation didn't relaunch. Abandoning that revive's
    /// candidate on its own judgement isn't finishing it either, so
    /// a route that would abandon automatically meets this fence
    /// before the abandon, as the recovery ladder's restart does
    /// before its exit; an operator's explicit `--abandon-candidate`
    /// is the deliberate exception at the revive itself, since that
    /// abandonment launches nothing and the minting round after it
    /// meets this fence again. An unreadable journal set is a
    /// refusal too, in the
    /// strict reader's own words.
    fn switch_journal_refusal_beside(
        &self,
        name: &str,
        token: &str,
        action: &str,
        own_restart: Option<&Path>,
    ) -> Option<String> {
        let standing = match self.standing_switch_journals(name, own_restart) {
            Ok(standing) => standing,
            Err(error) => return Some(error.to_string()),
        };
        (!standing.is_empty()).then(|| {
            standing
                .iter()
                .map(|(pin, doc)| {
                    format!(
                        "agent '{name}' has an {} in its {} phase, so the handoff is still \
                         owed; {} instead of {action}",
                        pin.operation,
                        pin.phase,
                        Self::switch_journal_rerun(name, token, doc)
                    )
                })
                .collect::<Vec<_>>()
                .join("; also ")
        })
    }

    pub(super) fn switch_journal_refusal(
        &self,
        record: &AgentRecord,
        action: &str,
    ) -> Option<String> {
        self.switch_journal_refusal_beside(&record.name, &record.token, action, None)
    }

    /// A strict stranger refusal, with the switch or replace rerun
    /// named when one of those journals stands among the strangers.
    /// `refuse_stranger_journals` already decided that this route
    /// may not run and caught the rename, ordinary and malformed
    /// journals beside it; its generic rerun just doesn't carry the
    /// profile, token or inspection flag that gets the lane back.
    fn named_switch_refusal(
        &self,
        error: AgentError,
        name: &str,
        token: &str,
        action: &str,
        own_restart: Option<&Path>,
    ) -> AgentError {
        self.switch_journal_refusal_beside(name, token, action, own_restart)
            .map(fail)
            .unwrap_or(error)
    }

    /// Whether a switch or replace journal is the only pin on an
    /// archived `name`: no revive or rename journal, and no
    /// ordinary restart among the restart journals reserving it.
    /// That shape is the one archived escape, since the rerun the
    /// journal names loads a live record and nothing else can put
    /// the archive back where it can find the lane.
    fn archived_switch_only(&self, name: &str) -> Result<bool> {
        super::coordination::read_departures(&self.registry).require_clean()?;
        if journals(&self.registry)?
            .iter()
            .any(|journal| journal.name == name)
            || self
                .rename_journals()?
                .iter()
                .any(|journal| journal.names(&[name]))
        {
            return Ok(false);
        }
        let reserving: Vec<_> = self
            .restart_journals()?
            .into_iter()
            .filter(|pin| pin.names.contains(name))
            .collect();
        Ok(!reserving.is_empty()
            && reserving
                .iter()
                .all(|pin| pin.operation != "interrupted restart"))
    }

    pub(super) fn refuse_switch_journal(&self, record: &AgentRecord, action: &str) -> Result<()> {
        match self.switch_journal_refusal(record, action) {
            Some(refusal) => Err(fail(refusal)),
            None => Ok(()),
        }
    }

    /// [`Self::switch_journal_refusal`] for a caller that holds only
    /// a name, as restore's `launch_failed` row does: that row is
    /// judged before the revive plan, so it has to ask the fence
    /// itself rather than inheriting it from the plan.
    pub(crate) fn switch_journal_refusal_for(
        &self,
        name: &str,
        action: &str,
    ) -> Result<Option<String>> {
        let record = self.load(name)?;
        Ok(self.switch_journal_refusal(&record, action))
    }

    /// The note a row that met the journal without finishing its
    /// handoff owes its reader. The strict fence refuses the bare
    /// revive, restore and shutdown routes now, so this rides the
    /// blocked or failed row they answer with, and it stands beside
    /// the journal a caller owns, copies included, rather than naming that
    /// operation's own work as somebody else's debt.
    fn note_owed_switch_journal_beside(
        &self,
        record: &AgentRecord,
        result: &mut Value,
        own_restart: Option<&Path>,
    ) {
        let Ok(standing) = self.standing_switch_journals(&record.name, own_restart) else {
            return;
        };
        for (_, doc) in &standing {
            let note = format!(
                "its interrupted {} journal still stands, so the handoff is \
                 still owed: {}",
                Self::switch_journal_what(doc),
                Self::switch_journal_rerun(&record.name, &record.token, doc)
            );
            match result.get_mut("notes").and_then(Value::as_array_mut) {
                Some(notes) => notes.push(json!(note)),
                None => result["notes"] = json!([note]),
            }
        }
    }

    pub(super) fn note_owed_switch_journal(&self, record: &AgentRecord, result: &mut Value) {
        self.note_owed_switch_journal_beside(record, result, None);
    }

    /// The pane a fresh session may take over in place, or a refusal
    /// naming what the record actually is (#3090, #3137). Headless work
    /// that should continue under a handoff is `turnover`, and a cloud,
    /// tmux, relay or unrecognised pane has no same-pane reuse to build on.
    fn fresh_pane(&self, record: &AgentRecord, verb: &str) -> Result<String> {
        if record.mode == "headless" {
            return Err(fail(format!(
                "{verb} doesn't support a headless agent yet; `agentctl turnover {}` \
                 continues its work in a fresh session under a handoff, and a new task \
                 needs a fresh lane",
                record.name
            )));
        }
        if record.agentcloud.is_some()
            || record.mode != "interactive"
            || !matches!(record.adapter.as_str(), "herdr" | "herdr-pane")
            || record.backend != "herdr"
        {
            return Err(fail(format!(
                "{verb} supports a local interactive Herdr pane only, not this \
                 {} {} record on the {} backend",
                record.mode, record.harness, record.backend
            )));
        }
        if !matches!(record.harness.as_str(), "muse" | "claude" | "codex" | "agy") {
            return Err(fail(format!(
                "{verb} supports Muse, Claude Code, Codex and agy, not {:?}",
                record.harness
            )));
        }
        record.pane_id.clone().ok_or_else(|| {
            fail(format!(
                "agent '{}' has no recorded pane for {verb}",
                record.name
            ))
        })
    }

    /// A named local interactive profile, checked against the record.
    /// `distinct` is the switch's rule; a replace takes the same harness
    /// gladly, since starting fresh is the point either way.
    fn fresh_profile(
        &self,
        record: &AgentRecord,
        profile_name: &str,
        distinct: bool,
    ) -> Result<crate::profiles::LaunchProfile> {
        fs::canonicalize(&record.cwd)
            .map_err(|_| fail("recorded starting directory is unavailable"))?;
        let root = self.configuration_root_for_record(record, false)?;
        let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
        let profile = profiles
            .get(profile_name)
            .ok_or_else(|| fail(format!("launch profile {profile_name:?} is not defined")))?;
        if profile.cloud.is_some() || profile.mode != "interactive" {
            return Err(fail("target profile must name a local interactive harness"));
        }
        const TUI: [&str; 4] = ["muse", "claude", "codex", "agy"];
        if !TUI.contains(&profile.harness.as_str())
            || (distinct && record.harness == profile.harness)
        {
            return Err(fail(format!(
                "harness switch supports distinct local TUI pairs among muse, claude, codex and agy, not {:?} to {:?}",
                record.harness, profile.harness
            )));
        }
        Ok(profile.clone())
    }

    /// Plan a cross-harness in-place switch (#3090
    /// agentctl-harness-switch-in-place), changing nothing. Identity
    /// that can survive is the name, pane and tab, queue, slot, edges,
    /// and chat bindings through former-token succession; the native
    /// conversation cannot, so the target starts fresh with a handoff.
    pub fn harness_switch_plan(
        &self,
        agent_name: &str,
        profile_name: &str,
        expected_token: &str,
    ) -> Result<Value> {
        let record = self.load(agent_name)?;
        if !token_matches(expected_token, &record.token) {
            return Err(fail(format!(
                "agent {agent_name:?} was replaced since it was read; nothing changed"
            )));
        }
        // A snapshot, since a plan holds no locks, but it shouldn't
        // promise a launch the claim would refuse. The strict fence
        // decides, and a standing switch or replace among its
        // strangers names the rerun and inspection flag instead of
        // the generic words.
        self.refuse_stranger_journals("the harness switch", &[&record.name], None, None, None)
            .map_err(|error| {
                self.named_switch_refusal(
                    error,
                    &record.name,
                    &record.token,
                    "planning a new switch",
                    None,
                )
            })?;
        self.refuse_departure_pin("the harness switch", &record.name, &record.token)?;
        let pane = self.fresh_pane(&record, "a harness switch")?;
        let profile = self.fresh_profile(&record, profile_name, true)?;
        let carried = self.planned_carried_edge_or_refuse(&record)?;
        Ok(json!({
            "name": agent_name,
            "action": "harness-switch-plan",
            "carried_edge": carried,
            "dry_run": true,
            "from": {"harness": record.harness, "profile": record.profile},
            "to": {"harness": profile.harness, "profile": profile_name,
                   "model": profile.model, "reasoning_effort": profile.reasoning_effort},
            "pane_id": pane,
            "tab_id": record.tab_id,
            "workspace_id": record.workspace_id,
            "slot": record.slot,
            "keeps": ["name", "pane", "tab", "queue", "slot", "edges",
                      "chat channel and thread bindings by former token"],
            "loses": ["native conversation", "background shells",
                      "monitors", "session crons", "goal"],
            "conversation": "fresh with handoff brief",
            "token": "new generation; old token kept in former_tokens",
            "apply": "rerun without --dry-run; the journal carries the target profile and old record before exit",
        }))
    }

    /// What this replace's recycle must look like, taken from the
    /// preflight's own plan (#3137): the slot and machine, the
    /// previous agent, generation and task, the new agent, task and
    /// purpose, and for every checkout its old branch and head beside
    /// the fresh branch and the exact base commit. The preflight
    /// carries all of it, so the journal records all of it. The real
    /// run pins those commits and branches, so a base ref that moves
    /// during the exit can't quietly change what this operation
    /// meant, and both later judgements can hold what they find to
    /// the whole plan: recognition holds the row to it, and recovery
    /// holds a standing journal's `recycle_target` to it, because a
    /// row still at the starting generation doesn't say whose
    /// recycle that journal is.
    fn slot_plan(
        preflight: &Value,
        generation: i64,
        slot: &str,
        new_agent: &str,
        task: &str,
        purpose: &str,
    ) -> Result<Value> {
        if preflight["previous"]["generation"].as_i64() != Some(generation) {
            return Err(fail(format!(
                "the recycle preflight judged generation {}, not the generation {generation} the status row read; no recycle was started",
                preflight["previous"]["generation"]
            )));
        }
        // The answer has to be about the recycle this call asked for,
        // or the journal would pin somebody else's plan as its own.
        for (key, want) in [
            ("slot", slot),
            ("agent", new_agent),
            ("task", task),
            ("purpose", purpose),
        ] {
            if preflight[key].as_str() != Some(want) {
                return Err(fail(format!(
                    "the recycle preflight judged {key} {}, not {want:?}; no recycle was started",
                    preflight[key]
                )));
            }
        }
        if preflight["generation"].as_i64() != Some(generation + 1) {
            return Err(fail(format!(
                "the recycle preflight lands on generation {}, not one past {generation}; no recycle was started",
                preflight["generation"]
            )));
        }
        let text = |value: &Value, what: &str| {
            value
                .as_str()
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| fail(format!("the recycle preflight has no {what}")))
        };
        let machine = text(&preflight["machine"], "machine")?;
        let previous = json!({
            "agent": text(&preflight["previous"]["agent"], "previous agent")?,
            "generation": generation,
            "task": text(&preflight["previous"]["task"], "previous task")?,
        });
        let checkouts = preflight["checkouts"]
            .as_array()
            .filter(|checkouts| !checkouts.is_empty())
            .ok_or_else(|| fail("the recycle preflight named no checkouts"))?;
        let mut planned = Vec::new();
        for checkout in checkouts {
            let field = |key: &str| {
                checkout[key]
                    .as_str()
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| {
                        fail(format!(
                            "the recycle preflight's checkout plan has no {key}: {checkout}"
                        ))
                    })
            };
            let name = field("name")?;
            if planned
                .iter()
                .any(|planned: &Value| planned["name"].as_str() == Some(name))
            {
                return Err(fail(format!(
                    "the recycle preflight planned checkout {name} twice; no recycle was started"
                )));
            }
            planned.push(json!({
                "name": name, "old_branch": field("old_branch")?,
                "old_head": field("old_head")?, "branch": field("branch")?,
                "base_ref": field("base_ref")?, "base_sha": field("base_sha")?,
            }));
        }
        Ok(json!({
            "slot": slot, "machine": machine, "generation": generation,
            "previous": previous, "agent": new_agent, "task": task,
            "purpose": purpose, "checkouts": planned,
        }))
    }

    /// Whether `row` is exactly the recycle `plan` describes, finished:
    /// one generation on, unbound, under the new agent and task, with
    /// every checkout on the branch the plan names, at its base commit.
    fn row_matches_slot_plan(row: &Value, plan: &Value, new_agent: &str, task: &str) -> bool {
        let Some(starting) = plan["generation"].as_i64() else {
            return false;
        };
        let (Some(planned), Some(checkouts)) =
            (plan["checkouts"].as_array(), row["checkouts"].as_array())
        else {
            return false;
        };
        row["generation"].as_i64() == Some(starting + 1)
            && row["agent"].as_str() == Some(new_agent)
            && row["task"].as_str() == Some(task)
            // A plan recorded before it carried these still recognizes
            // its finished row; recovery below is stricter, because
            // it acts on a journal rather than believing a row.
            && plan["machine"]
                .as_str()
                .is_none_or(|machine| row["machine"].as_str() == Some(machine))
            && plan["purpose"]
                .as_str()
                .is_none_or(|purpose| row["purpose"].as_str() == Some(purpose))
            && row["owner"].is_null()
            && !planned.is_empty()
            && planned.len() == checkouts.len()
            && planned.iter().all(|want| {
                checkouts.iter().any(|got| {
                    got["name"] == want["name"]
                        && got["branch"] == want["branch"]
                        && got["start_point"] == want["base_sha"]
                        && got["head"] == want["base_sha"]
                })
            })
    }

    /// Whether a standing journal's `recycle_target` is this
    /// replace's own recycle, whole (#3137 review). Wrkslots reports
    /// the journaled plan itself for a recycle that passes the shape
    /// check recovery trusts, and null for everything else, so a
    /// null target matches nothing here. The comparison takes the
    /// machine (the plan's, and the status row's too, since another
    /// shard can hold the same slot name), the previous agent,
    /// generation and task, the new agent, task and purpose, and
    /// every checkout's old branch and head, new branch and exact
    /// base commit, one for one. `base_ref` isn't compared with the
    /// preflight's ref: the real run pins `--base name=<base_sha>`,
    /// so its own journal records that commit as the ref, and the
    /// check requires exactly that instead. A plan recorded before
    /// it carried the previous identity can't prove a journal its
    /// own, so it recovers nothing.
    pub(super) fn recycle_target_matches_plan(
        target: &Value,
        plan: &Value,
        row: &Value,
        slot: &str,
        new_agent: &str,
        task: &str,
    ) -> bool {
        fn text(value: &Value) -> Option<&str> {
            value.as_str().filter(|text| !text.is_empty())
        }
        if !target.is_object()
            || text(&plan["slot"]) != Some(slot)
            || text(&plan["agent"]) != Some(new_agent)
            || text(&plan["task"]) != Some(task)
        {
            return false;
        }
        let (Some(starting), Some(machine), Some(purpose), Some(was), Some(was_task)) = (
            plan["generation"].as_i64(),
            text(&plan["machine"]),
            text(&plan["purpose"]),
            text(&plan["previous"]["agent"]),
            text(&plan["previous"]["task"]),
        ) else {
            return false;
        };
        if text(&target["machine"]) != Some(machine)
            || text(&row["machine"]) != Some(machine)
            || text(&target["previous"]["agent"]) != Some(was)
            || target["previous"]["generation"].as_i64() != Some(starting)
            || plan["previous"]["generation"].as_i64() != Some(starting)
            || text(&target["previous"]["task"]) != Some(was_task)
            || text(&target["new_agent"]) != Some(new_agent)
            || text(&target["task"]) != Some(task)
            || text(&target["purpose"]) != Some(purpose)
        {
            return false;
        }
        let (Some(planned), Some(checkouts)) =
            (plan["checkouts"].as_array(), target["checkouts"].as_array())
        else {
            return false;
        };
        if planned.is_empty() || planned.len() != checkouts.len() {
            return false;
        }
        let mut used = vec![false; checkouts.len()];
        planned.iter().all(|want| {
            // Every planned field has to be real text first, or a
            // malformed target's nulls could match an old plan's
            // missing fields.
            if ["name", "old_branch", "old_head", "branch", "base_sha"]
                .iter()
                .any(|key| text(&want[*key]).is_none())
            {
                return false;
            }
            let found = checkouts.iter().enumerate().find(|(index, got)| {
                !used[*index]
                    && got["name"] == want["name"]
                    && got["old_branch"] == want["old_branch"]
                    && got["old_head"] == want["old_head"]
                    && got["new_branch"] == want["branch"]
                    && got["base_sha"] == want["base_sha"]
                    && got["base_ref"] == want["base_sha"]
            });
            match found {
                Some((index, _)) => {
                    used[index] = true;
                    true
                }
                None => false,
            }
        })
    }

    /// The standing journals a status document leaves this slot to
    /// answer for, or a refusal (#3137 review). The document lists
    /// every outstanding journal, not just this slot's, so a report
    /// naming another slot is that slot's business. A report naming
    /// none isn't: wrkslots still reports a journal it couldn't
    /// parse, with `slot` and `kind` both null, and dropping it
    /// would let a row that looks finished launch into a slot with
    /// an unreadable journal standing. A document with no
    /// `interrupted_journals` array proves nothing either way, so it
    /// refuses for the same reason.
    pub(super) fn standing_journals<'a>(document: &'a Value, slot: &str) -> Result<Vec<&'a Value>> {
        let reports = document["interrupted_journals"].as_array().ok_or_else(|| {
            fail(format!(
                "wrkslots status for slot {slot} carried no interrupted_journals \
                 array, so this replace can't tell what journals stand; it won't \
                 recycle or launch into the slot on that reading"
            ))
        })?;
        let mut standing = Vec::new();
        for report in reports {
            match report["slot"].as_str().filter(|name| !name.is_empty()) {
                Some(name) if name == slot => standing.push(report),
                Some(_) => {}
                None => {
                    return Err(fail(format!(
                        "wrkslots status reports a standing journal it can't name a \
                         slot for ({}: {}), so this replace can't prove it isn't slot \
                         {slot}'s; it won't recycle or launch into the slot until that \
                         journal is dealt with",
                        report["journal"].as_str().unwrap_or("unnamed"),
                        report["reason"].as_str().unwrap_or("no reason reported")
                    )));
                }
            }
        }
        Ok(standing)
    }

    /// Record one more fact in the standing replace journal, or stop.
    ///
    /// The journal is the operation record a crash needs, so a read or
    /// parse failure must never become a fragment holding only the newest
    /// field, and a failed write must never read as a durable one
    /// (#3137 review). The original stands untouched when this
    /// refuses, which leaves a rerun something whole to resume from.
    pub(super) fn record_in_replace_journal(
        journal_path: &Path,
        what: &str,
        record: impl FnOnce(&mut Value),
    ) -> Result<()> {
        let bytes = fs::read(journal_path).map_err(|error| {
            fail(format!(
                "the replace journal couldn't be read to record {what} ({error}); \
                 it stands as it was, and a rerun resumes from it"
            ))
        })?;
        let mut doc: Value = serde_json::from_slice(&bytes).map_err(|error| {
            fail(format!(
                "the replace journal couldn't be parsed to record {what} ({error}); \
                 it stands as it was, and a rerun resumes from it"
            ))
        })?;
        if !doc["replace"].is_object() {
            return Err(fail(format!(
                "the replace journal carries no replace record to add {what} to; \
                 it stands as it was"
            )));
        }
        record(&mut doc);
        agent::atomic_json(journal_path, &doc)
    }

    /// Finish one interrupted recycle of `slot` through wrkslots'
    /// `recover`, surfacing its refusal rather than discarding it.
    fn recover_recycle_journal(executable: &Path, project: &Path, slot: &str) -> Result<()> {
        let output = std::process::Command::new(executable)
            .arg("--project-root")
            .arg(project)
            .args([
                "recover",
                "--coordinator-pid",
                &std::process::id().to_string(),
                "--coordinator-authorized",
                "--slot",
                slot,
            ])
            .current_dir(project)
            .env("NO_COLOR", "1")
            .output()
            .map_err(|e| fail(format!("recovering slot {slot}'s recycle failed: {e}")))?;
        if output.status.success() {
            return Ok(());
        }
        Err(fail(format!(
            "wrkslots wouldn't recover slot {slot}'s interrupted recycle, so the replace won't launch into it: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )))
    }

    /// Recycle the lane's slot through wrkslots, which owns checkout
    /// identity, cleanliness and salvage (#3137). Agentctl never runs git
    /// in somebody's slot.
    /// `plan` is what the preflight judged and the journal recorded
    /// (see `slot_plan`), so a real run pins the same commits and
    /// branches and can tell this replace's own finished recycle from
    /// a row other work left behind. A preflight returns the plan it
    /// judged beside wrkslots' answer; `recovered` bounds journal
    /// recovery to one pass.
    ///
    /// `pure` is the judgement a severing replace makes before it
    /// prepares anything, with no lifecycle lock held. That pass may
    /// read the slot and run wrkslots' own preflight, and it may not
    /// recover this operation's interrupted recycle: recovery
    /// finishes a slot recycle, so a replace that ran it there could
    /// then refuse on a screen check it hadn't made yet, with the
    /// checkout already gone. It answers `own_recycle_journal`
    /// instead, which the pure exit judgement reads as "the locked
    /// pass will settle this", exactly as it reads a draft the locked
    /// pass may clear. Suppressing the recovery without that answer
    /// would fall into the standing-journal refusal below.
    fn recycle_slot(
        &self,
        record: &AgentRecord,
        options: &ReplaceOptions,
        preflight: bool,
        plan: Option<&Value>,
        recovered: bool,
        pure: bool,
    ) -> Result<(Value, Option<Value>)> {
        let slot = record.slot.as_deref().unwrap_or_default();
        let project = record
            .slot_project
            .clone()
            .map(PathBuf::from)
            .or_else(|| discovered_slot_project(Path::new(&record.cwd)))
            .ok_or_else(|| fail(format!("slot {slot} has no project root to recycle in")))?;
        let executable = self
            .record_slot_wrkslots(record)?
            .ok_or_else(|| fail("no wrkslots found to recycle the slot"))?;
        // A local status read, never slot-blockers: that command fetches,
        // and recycle does no network (#3137). The shared helper spells
        // it `--wait-lock 30 status --slot SLOT --format json` and
        // retries a busy lock; a hand-rolled `status --json` isn't a
        // wrkslots command at all, and it also swallowed the refusal
        // into an empty row.
        let (row, document) = crate::restore::slot_row_with_document(
            &crate::restore::SystemHost,
            &executable,
            &project,
            slot,
        )?;
        let generation = row["generation"]
            .as_i64()
            .ok_or_else(|| fail(format!("slot {slot} generation unreadable")))?;
        let new_agent = options.new_name.as_deref().unwrap_or(&record.name);
        let task = options.task.clone().unwrap_or_else(|| {
            new_agent
                .split_once('-')
                .map_or(new_agent.to_owned(), |(_, rest)| rest.to_owned())
        });
        let finished =
            plan.is_some_and(|plan| Self::row_matches_slot_plan(&row, plan, new_agent, &task));
        // Journals first, before the row is believed (#3137 review).
        // A recycle interrupted after ACTIVE landed leaves a row that
        // looks finished beside a standing journal, and only
        // `recover` runs wrkslots' post-ACTIVE judgement of the tree.
        // The typed `interrupted_journals` reports decide, never the
        // refusal's prose: a refused recycle's remedy always names
        // `wrkslots recycle`, so text sniffing matched a finish
        // journal and recovered somebody else's removal. Only this
        // operation's own recycle is its to recover, and the row
        // can't say that: somebody who recycles the same slot during
        // the downtime, for another task on other branches, and stops
        // before ACTIVE lands leaves one interrupted recycle journal
        // beside a row still at the starting generation, which is
        // exactly the shape our own crash leaves. Status carries the
        // journal's target now, so the target has to match the plan
        // this replace journalled, whole, with the row still at the
        // starting generation or at the planned finish. A journal
        // status couldn't name a slot for refuses in
        // `standing_journals`, before any of this.
        let journals = Self::standing_journals(&document, slot)?;
        if let Some(journal) = journals.first() {
            let kind = journal["kind"].as_str().unwrap_or("unknown");
            let state = journal["state"].as_str().unwrap_or("unknown");
            let target = &journal["recycle_target"];
            let own_target = plan.is_some_and(|plan| {
                Self::recycle_target_matches_plan(target, plan, &row, slot, new_agent, &task)
            });
            let own_recycle = kind == "recycle"
                && state == "interrupted"
                && journals.len() == 1
                && own_target
                && plan.is_some_and(|plan| {
                    plan["generation"].as_i64() == Some(generation) || finished
                });
            if own_recycle && pure {
                return Ok((
                    json!({"slot": slot, "generation": generation,
                           "own_recycle_journal": true,
                           "journal": journal["journal"]}),
                    None,
                ));
            }
            if own_recycle && !recovered {
                Self::recover_recycle_journal(&executable, &project, slot)?;
                return self.recycle_slot(record, options, preflight, plan, true, pure);
            }
            let why = if kind != "recycle" {
                "it isn't a recycle at all"
            } else if !target.is_object() {
                "status couldn't validate its recycle_target, which stands null, \
                 so nothing proves whose recycle it is"
            } else if plan.is_none() {
                "this replace journalled no slot plan to hold its recycle_target to"
            } else if !own_target {
                "its recycle_target doesn't match the plan this replace journalled, \
                 so it's a recycle somebody else started"
            } else if state != "interrupted" {
                "its actor hasn't been proved dead"
            } else if recovered {
                "it still stands after recover ran once"
            } else {
                "the row beside it is neither at the plan's starting generation \
                 nor at its planned finish, or it isn't the only journal standing"
            };
            return Err(fail(format!(
                "slot {slot} holds {} standing journal(s), the first a {state} {kind} ({}), \
                 and {why}; this replace won't {} it, because finishing another operation \
                 isn't replace's consent to give. Run 'wrkslots recover --coordinator-pid \
                 PID --slot {slot}' if that operation should finish, then rerun the replace",
                journals.len(),
                journal["journal"].as_str().unwrap_or("unnamed"),
                if recovered {
                    "recover"
                } else {
                    "launch into the slot or recover"
                }
            )));
        }
        // A recycle this replace already finished, same name included,
        // with no journal standing: the row matches the whole plan the
        // preflight judged. A rerun's preflight recognizes it here too,
        // because wrkslots would only refuse the unbound row this
        // operation itself left. A journal with no recorded plan
        // proves nothing, so it recognizes nothing and wrkslots judges
        // the row itself.
        if finished {
            return Ok((
                json!({"slot": slot, "generation": generation, "recognized": true}),
                None,
            ));
        }
        // The plan's purpose, once one stands: the journal a crash
        // leaves has to carry the purpose the plan recorded, or its
        // own target wouldn't match.
        let purpose = plan
            .and_then(|plan| plan["purpose"].as_str())
            .map(str::to_owned)
            .or_else(|| {
                control::resolve_purpose(options.purpose.as_deref(), None, Some(&options.brief))
            })
            .unwrap_or_else(|| task.clone());
        let mut command = std::process::Command::new(&executable);
        command.arg("--project-root").arg(&project).args([
            "recycle",
            slot,
            "--agent",
            &record.name,
            "--to-agent",
            new_agent,
            "--task",
            &task,
            "--purpose",
            &purpose,
            "--expected-generation",
            &generation.to_string(),
            "--coordinator-authorized",
            "--coordinator-pid",
            &std::process::id().to_string(),
            "--json",
        ]);
        if preflight {
            command.arg("--preflight");
        }
        if let Some(pane) = &record.pane_id {
            // A capture that fails refuses by name rather than dropping
            // the flags: a preflight without them can pass while the
            // real census refuses the exited lane's own shell.
            let shell = self.client.pane_shell_identity(pane).map_err(|error| {
                fail(format!(
                    "the pane shell of {} couldn't be captured ({error}), so wrkslots' \
                     slot-use census couldn't be told which shell is the lane's own; \
                     no recycle was started",
                    record.name
                ))
            })?;
            command.args([
                "--allow-shell-pid",
                &shell.pid.to_string(),
                "--allow-shell-start-ticks",
                &shell.starttime_ticks.to_string(),
                "--allow-shell-boot-id",
                &shell.boot_id,
                "--allow-shell-executable-device",
                &shell.executable_device.to_string(),
                "--allow-shell-executable-inode",
                &shell.executable_inode.to_string(),
            ]);
        }
        // A journalled plan pins every checkout's exact base commit
        // and branch, defaults included; only a first preflight takes
        // the caller's refs as they stand.
        if let Some(checkouts) = plan.and_then(|plan| plan["checkouts"].as_array()) {
            for checkout in checkouts {
                command.args([
                    "--base",
                    &format!(
                        "{}={}",
                        checkout["name"].as_str().unwrap_or_default(),
                        checkout["base_sha"].as_str().unwrap_or_default()
                    ),
                ]);
            }
            for checkout in checkouts {
                command.args([
                    "--branch",
                    &format!(
                        "{}={}",
                        checkout["name"].as_str().unwrap_or_default(),
                        checkout["branch"].as_str().unwrap_or_default()
                    ),
                ]);
            }
        } else {
            for base in &options.bases {
                command.args(["--base", base]);
            }
            for branch in &options.branches {
                command.args(["--branch", branch]);
            }
        }
        let output = command
            .current_dir(&project)
            .env("NO_COLOR", "1")
            .output()
            .map_err(|e| fail(format!("recycling slot {slot} failed: {e}")))?;
        // A recycle that crashed mid-run leaves its own journal, which
        // the next pass's typed check above recovers once. The failed
        // run's own output can't say that happened: a crash may print
        // nothing, and a refusal's JSON carries only a broad
        // `refusal_class` ("operator" covers a dirty tree too) beside
        // prose. So the status document decides whether a second pass
        // is warranted at all, and a dirty tree keeps its one refusal.
        // The same typed check decides here, slotless and unreadable
        // journals included: a crash after ACTIVE whose journal
        // status can't read has to reach the second pass and refuse
        // there, not read as one more recycle refusal beside a row a
        // rerun might then believe.
        if !output.status.success() && !preflight && !recovered && plan.is_some() {
            let journalled = crate::restore::slot_status_document(
                &crate::restore::SystemHost,
                &executable,
                &project,
                slot,
            )
            .is_ok_and(|document| {
                Self::standing_journals(&document, slot)
                    .map_or(true, |journals| !journals.is_empty())
            });
            if journalled {
                return self.recycle_slot(record, options, false, plan, false, pure);
            }
        }
        if !output.status.success() {
            return Err(fail(format!(
                "recycling slot {slot} refused{}: {}{}",
                if preflight {
                    " at preflight, so no recycle was started and the session wasn't \
                     exited for it"
                } else {
                    ", and the old session has already ended"
                },
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            )));
        }
        let answer: Value = serde_json::from_slice(&output.stdout).map_err(|error| {
            fail(format!(
                "wrkslots recycle of slot {slot} succeeded but printed no JSON ({error}); \
                 rerun the replace, which will judge the row against its journalled plan"
            ))
        })?;
        let judged = if preflight {
            Some(Self::slot_plan(
                &answer, generation, slot, new_agent, &task, &purpose,
            )?)
        } else {
            None
        };
        Ok((answer, judged))
    }

    /// The whole first prompt a replace queues: the sender header, the
    /// preamble, the orientation under the new name, the handoff and the
    /// task, with their headings. The plan and the real run compose
    /// through here, so a dry run can never approve bytes the run would
    /// refuse. `record` supplies only the edge and token the orientation
    /// reads, which a target clone and the standing record share.
    fn replace_first_prompt(
        &self,
        record: &AgentRecord,
        name: &str,
        harness: &str,
        from: &str,
        from_session: Option<&str>,
        options: &ReplaceOptions,
    ) -> String {
        let mut text = format!(
            "{}\n[agentctl replace] You are {}, starting a fresh {harness} \
             session for a new task. Your previous {from} conversation{} \
             ended and did not carry over, and neither did its chat \
             bindings or children. Background shells, monitors, \
             crons and goals from before are gone.",
            options.sender_header,
            options.new_name.as_deref().unwrap_or(name),
            from_session
                .map(|session| format!(" ({session})"))
                .unwrap_or_default()
        );
        // Owner 358: the orientation rides this journalled prompt, under
        // the sender header it already opens with and taught under the
        // new name, since the rename happens after the revive. A crash
        // rerun reuses the prior journal's text whole, so nobody is
        // taught twice, and the generic revive path is suppressed for a
        // replace.
        text.push_str(&format!(
            "\n\n{}",
            self.orientation_for_record(
                record,
                options.new_name.as_deref().unwrap_or(name),
                false,
            )
        ));
        if let Some(handoff) = &options.handoff {
            text.push_str(&format!(
                "\n\n## Handoff from the previous session\n\n{}",
                handoff.trim_end()
            ));
        }
        text.push_str(&format!("\n\n## Your task\n\n{}", options.brief));
        text
    }

    /// The exact refusal the enqueue would apply to a replace's composed
    /// first prompt, with the collapsed-paste warning beside it. Brief
    /// plus handoff isn't the text that queues, and measuring that subset
    /// missed near-limit prompts until the session had already exited.
    fn check_replace_prompt(prompt: &str) -> std::result::Result<(), String> {
        if let Some(refusal) =
            agent::enqueue_refusal(prompt, false, Some(agent::MAX_TYPED_PROMPT_BYTES))
        {
            return Err(refusal);
        }
        if let Ok(Some(warning)) = agent::prompt_size_check(prompt) {
            eprintln!("agentctl replace: {warning}");
        }
        Ok(())
    }

    /// Agentctl's own barrier stamps for one record: no sender,
    /// because its words mustn't borrow the shell that queued them.
    fn barrier_stamps(&self, record: &AgentRecord, sequence: u32) -> agent::EnqueueStamps {
        let mut stamps = self.enqueue_stamps(record);
        stamps.delivery_order = Some(agent_queue::queue::DeliveryOrder::Barrier { sequence });
        stamps.sender_agent = None;
        stamps.no_derived_sender = true;
        stamps
    }

    /// Queue one fresh conversation's orientation as the first
    /// barrier, or order the copy a crash left standing. The id
    /// comes from the fresh session alone, so every caller that
    /// finishes the journal finds the same teaching instead of
    /// minting another one.
    fn queue_orientation_barrier(
        &self,
        record: &AgentRecord,
        queue: &Path,
        session: &str,
        taught_name: &str,
    ) -> Result<String> {
        let id = orientation_message_id(session);
        if standing_queue_item(queue, &id)?.is_none() {
            let text = self.orientation_for_record(record, taught_name, false);
            let stamps = self.barrier_stamps(record, 0);
            agent::queue_internal_items(
                &self.target(record)?,
                queue,
                &[agent::InternalQueueItem {
                    id: &id,
                    text: &text,
                    stamps: &stamps,
                    // The teaching carries no task, so it mayn't
                    // clear a finished stamp or prove contact on
                    // its own.
                    kind: agent::SendKind::Orientation,
                }],
            )
            .map_err(|error| {
                fail(format!(
                    "the fresh conversation's teaching couldn't be queued, so its \
                     journal stands for a rerun: {error}"
                ))
            })?;
        } else {
            stamp_queue_barrier(queue, &id, 0)?;
        }
        Ok(id)
    }

    /// Judge a standing brief id against the journalled prompt.
    /// An id in any phase used to count as the brief, whatever it
    /// held, so a reused `--message-id` could skip the size check
    /// and answer yesterday's processed prompt as this replace's
    /// brief. Text and order both have to be this journal's.
    fn judge_standing_brief(standing: &StandingItem, id: &str, prompt: &str) -> Result<()> {
        let (state, document) = standing;
        if !queue_item_matches(document, id, prompt) {
            return Err(fail(format!(
                "message id {id} already holds a different prompt ({}), not this \
                 replace's journalled brief; nothing new was queued, and the \
                 replace journal stands until that id is dealt with by hand",
                queue_state_name(*state)
            )));
        }
        if let Some(Err(why)) = barrier_sequence(document) {
            return Err(fail(format!(
                "the replace brief ({id}) carries a delivery order this journal \
                 can't honour: {why}; the replace journal stands until that item \
                 is dealt with by hand"
            )));
        }
        Ok(())
    }

    /// Make sure one replace brief stands in `queue` as a barrier,
    /// with a separate orientation barrier in front of it when an
    /// older build composed the brief without one. Returns the
    /// orientation id when there is a separate teaching, and the
    /// named gap when a legacy brief had already been delivered,
    /// since no barrier can be put in front of a delivered prompt.
    ///
    /// The brief itself carries the barrier (owner 358): it opens
    /// with a sender header, and an owner prompt or urgent send
    /// queued during the relaunch mustn't reach the fresh
    /// conversation before the prompt that teaches it. A brief a
    /// crash left cancelled or failed keeps its phase — the failed
    /// barrier keeps holding the queue, and the caller judges it
    /// from the queue — rather than being quietly retyped.
    fn ensure_replace_brief(
        &self,
        record: &AgentRecord,
        queue: &Path,
        session: &str,
        prompt: &str,
        id: &str,
        taught_name: &str,
    ) -> Result<(Option<String>, Option<String>)> {
        let standing = standing_queue_item(queue, id)?;
        if let Some(item) = &standing {
            Self::judge_standing_brief(item, id, prompt)?;
        }
        let legacy = !brief_carries_orientation(prompt);
        if legacy
            && standing
                .as_ref()
                .is_some_and(|(state, _)| *state == agent::QueueMessageState::Processed)
        {
            return Ok((None, Some(LEGACY_REPLACE_ORIENTATION_GAP.to_owned())));
        }
        let orientation = if legacy {
            Some(self.queue_orientation_barrier(record, queue, session, taught_name)?)
        } else {
            None
        };
        let sequence = u32::from(legacy);
        if standing.is_none() {
            let mut stamps = self.enqueue_stamps(record);
            stamps.delivery_order = Some(agent_queue::queue::DeliveryOrder::Barrier { sequence });
            agent::queue_internal_items(
                &self.target(record)?,
                queue,
                &[agent::InternalQueueItem {
                    id,
                    text: prompt,
                    stamps: &stamps,
                    // The brief is the work, orientation above
                    // the task and all.
                    kind: agent::SendKind::Brief,
                }],
            )
            .map_err(|error| {
                fail(format!(
                    "the replace brief ({id}) couldn't be queued, so its journal \
                     stands for a rerun: {error}"
                ))
            })?;
        } else {
            stamp_queue_barrier(queue, id, sequence)?;
        }
        Ok((orientation, None))
    }

    /// Queue agentctl's own notice for a paused lane, which an
    /// ordinary send refuses outright. A paused fresh lane came
    /// back taught but was never told it had started fresh, and a
    /// paused restart never learned what its exit stopped, because
    /// nothing queued those notices for the resume. Returns
    /// whether the lane was paused and the notice now stands in
    /// its queue, behind whatever barrier already orders it.
    /// `kind` is the caller's traffic, named rather than inherited:
    /// a restart's re-arm notice isn't work, while restore's fresh
    /// prompt is, and queueing either one here mustn't change what
    /// the send it replaces would have stamped.
    pub(crate) fn queue_notice_if_paused(
        &self,
        name: &str,
        text: &str,
        id: &str,
        kind: agent::SendKind,
    ) -> Result<bool> {
        let record = self.load(name)?;
        if !record.paused {
            return Ok(false);
        }
        let queue = self.queue(name)?;
        if standing_queue_item(&queue, id)?.is_none() {
            let stamps = self.enqueue_stamps(&record);
            agent::queue_internal_items(
                &self.target(&record)?,
                &queue,
                &[agent::InternalQueueItem {
                    id,
                    text,
                    stamps: &stamps,
                    kind,
                }],
            )?;
        }
        Ok(true)
    }

    /// Refuse a fresh replace whose brief id already stands in the
    /// queue, in any phase and whatever text it holds. Only a
    /// prior journal of this same replace may find its brief
    /// standing; a caller-supplied `--message-id` reused from an
    /// old prompt would otherwise skip the size check, answer
    /// that prompt as delivered, and never queue the new brief.
    fn refuse_taken_brief_id(queue: &Path, id: &str) -> Result<()> {
        if let Some((state, _)) = standing_queue_item(queue, id)? {
            return Err(fail(format!(
                "message id {id} already stands in this lane's queue ({}), so it \
                 can't name a fresh replace's brief; pass a different \
                 --message-id, or none. Nothing changed",
                queue_state_name(state)
            )));
        }
        Ok(())
    }

    /// The size refusal a fresh replace's composed first prompt
    /// earns, when the CLI can judge it before the run. The CLI
    /// subset check this replaced was a usage error, and an
    /// oversized replace shouldn't exit differently from an
    /// oversized send just because the composed bytes live here.
    /// A standing journal answers none: its brief is state a
    /// rerun has to deal with, not a caller's mistake, and the run
    /// names its phase honestly. Anything this can't compose
    /// cleanly also answers none, so the run's own refusal stands.
    pub(crate) fn replace_prompt_usage_refusal(
        &self,
        name: &str,
        options: &ReplaceOptions,
        dry_run: bool,
    ) -> Option<String> {
        let record = self.load(name).ok()?;
        // The strict reader, not the loose switch reader that only
        // discovers a rerun: it pins a switch or replace in every
        // phase, both names included, beside an ordinary restart
        // that still owns the lane, and a journal nobody can read
        // is an error here rather than something to skip. Either
        // answer leaves the refusal to the run, which fences the
        // journals by name, so an oversized brief never stands in
        // for an invalid journal as a usage error.
        match self.restart_journals() {
            Err(_) => return None,
            Ok(journals)
                if journals
                    .iter()
                    .any(|journal| journal.names.contains(&record.name)) =>
            {
                return None;
            }
            Ok(_) => {}
        }
        let profile_name = options.profile.clone().or_else(|| {
            (!dry_run)
                .then(|| {
                    record
                        .extra
                        .get("harness_switch")
                        .and_then(|marker| marker["profile"].as_str().map(str::to_owned))
                })
                .flatten()
                .or_else(|| record.profile.clone())
        });
        let profile = match &profile_name {
            Some(profile) => Some(self.fresh_profile(&record, profile, false).ok()?),
            None => None,
        };
        let harness = profile
            .as_ref()
            .map_or_else(|| record.harness.clone(), |profile| profile.harness.clone());
        let from_session = record
            .effective_native_session()
            .map(|native| native.value)
            .or_else(|| record.session_value.clone());
        let prompt = self.replace_first_prompt(
            &record,
            name,
            &harness,
            &record.harness,
            from_session.as_deref(),
            options,
        );
        agent::enqueue_refusal(&prompt, false, Some(agent::MAX_TYPED_PROMPT_BYTES))
    }

    /// [`rejudge_orientation`] for a caller outside this module,
    /// reading the lane's own paused state and queue.
    pub(crate) fn rejudge_reported_orientation(&self, name: &str, orientation: &mut Value) {
        if orientation["message_id"].as_str().is_none() {
            return;
        }
        let paused = self.load(name).is_ok_and(|record| record.paused);
        if let Ok(queue) = self.queue(name) {
            rejudge_orientation(orientation, &queue, paused);
        }
    }

    /// Plan a replace, changing nothing.
    pub fn replace_plan(&self, name: &str, options: &ReplaceOptions) -> Result<Value> {
        let record = self.load(name)?;
        if options
            .expected_token
            .as_deref()
            .is_some_and(|expected| !token_matches(expected, &record.token))
        {
            return Err(fail(format!(
                "agent {name:?} was replaced since it was read; nothing changed"
            )));
        }
        let mut claimed = vec![record.name.as_str()];
        claimed.extend(options.new_name.as_deref());
        self.refuse_stranger_journals("the replace", &claimed, None, None, None)
            .map_err(|error| {
                self.named_switch_refusal(
                    error,
                    &record.name,
                    &record.token,
                    "planning a new replace",
                    None,
                )
            })?;
        self.refuse_departure_pin("the replace", &record.name, &record.token)?;
        let pane = self.fresh_pane(&record, "replace")?;
        record.input_allowed()?;
        if record.lifecycle != "running" {
            return Err(fail(format!(
                "{name}'s lifecycle is {}, not running",
                record.lifecycle
            )));
        }
        if !options.keep_bindings && self.designated_coordinator()?.as_deref() == Some(name) {
            return Err(fail(format!(
                "{name} is this registry's designated coordinator; hand the designation over first, or pass --keep-bindings"
            )));
        }
        let status = if self.revive_liveness(&record) == ProcessLiveness::Dead {
            "dead".to_owned()
        } else {
            let client = self.workspace_client(&record);
            AgentApi::pane_info(&client, &pane)
                .map_or_else(|e| format!("unreadable ({e})"), |i| i.status)
        };
        if !matches!(status.as_str(), "idle" | "done" | "dead")
            && !options.force
            && !options.when_idle
        {
            return Err(fail(format!(
                "{name} isn't idle (status {status}), and replace is for finished lanes; --when-idle waits, --force interrupts"
            )));
        }
        let profile_name = options.profile.clone().or_else(|| record.profile.clone());
        let profile = profile_name
            .as_deref()
            .map(|profile| self.fresh_profile(&record, profile, false))
            .transpose()?;
        let harness = profile
            .as_ref()
            .map_or_else(|| record.harness.clone(), |p| p.harness.clone());
        if let Some(model) = &options.model {
            crate::profiles::validate_model(&harness, model)?;
        }
        if let Some(effort) = &options.effort {
            crate::profiles::validate_effort(&harness, effort)?;
        }
        // The identical bytes the run would journal, checked with the
        // identical refusal, so the plan can't approve a replace that
        // the run refuses at its first step.
        let from_session = record
            .effective_native_session()
            .map(|n| n.value)
            .or_else(|| record.session_value.clone());
        Self::check_replace_prompt(&self.replace_first_prompt(
            &record,
            name,
            &harness,
            &record.harness,
            from_session.as_deref(),
            options,
        ))
        .map_err(fail)?;
        if let Some(id) = &options.message_id {
            Self::refuse_taken_brief_id(&self.queue(name)?, id)?;
        }
        let waiting = self.replace_waiting(&record, None)?;
        if !waiting.is_empty() && options.pending == ReplacePending::Refuse {
            return Err(self.pending_refusal(name, &waiting));
        }
        let environment = profile.as_ref().is_some_and(|p| !p.environment.is_empty())
            || (options.profile.is_none() && !record.environment_names.is_empty());
        // The lane's own edge, as the revive inside the replace will
        // rejudge it. Its reports are preparation's to move, and a
        // dry plan moves none of them.
        let carried = self.planned_carried_edge_or_refuse(&record)?;
        Ok(json!({
            "name": name,
            "action": "replace-plan",
            "carried_edge": carried,
            "dry_run": true,
            "from": {"harness": record.harness, "profile": record.profile,
                     "session": record.effective_native_session().map(|n| n.value)
                        .or_else(|| record.session_value.clone())},
            "to": {"harness": harness, "profile": profile_name,
                   "model": options.model.clone().or_else(|| {
                        if options.profile.is_some() {
                            profile.as_ref().and_then(|p| p.model.clone())
                        } else {
                            record.declared_model().or_else(|| profile.as_ref().and_then(|p| p.model.clone()))
                        }
                   }),
                   "reasoning_effort": options.effort.clone().or_else(|| {
                        if options.profile.is_some() {
                            profile.as_ref().and_then(|p| p.reasoning_effort.clone())
                        } else {
                            record.reasoning_effort.clone().or_else(|| profile.as_ref().and_then(|p| p.reasoning_effort.clone()))
                        }
                   })},
            "status": status,
            "new_name": options.new_name,
            "rename": options.new_name.as_ref().map(|new| {
                format!("{name} becomes {new}, tab label with it")
            }),
            "pane_id": pane,
            "tab_id": record.tab_id,
            "workspace_id": record.workspace_id,
            "slot": record.slot,
            "presentation": if environment {
                "a fresh tab, because the launch carries profile environment a reused shell cannot receive"
            } else { "the same pane and tab" },
            "keeps": if options.keep_bindings {
                json!(["name", "slot", "working directory", "chat bindings by former token"])
            } else {
                json!(["name", "slot", "working directory"])
            },
            "loses": ["native conversation", "goal", "background shells",
                      "monitors", "session crons", "progress metric", "landing hold"],
            "conversation": if options.handoff.is_some() {
                "fresh, with the caller's handoff before the brief"
            } else { "fresh, brief only; the old conversation is discarded" },
            "pending": waiting.iter().map(|(id, at)| json!({"message_id": id, "queued_at_ms": at})).collect::<Vec<_>>(),
            "pending_policy": format!("{:?}", options.pending),
            "warnings": prefix_warning(name, &harness).into_iter().collect::<Vec<_>>(),
            "token": if options.keep_bindings { "new generation; former tokens kept, so chat bindings still route" } else { "new generation; former tokens severed, as a delete would leave them" },
            "apply": "rerun without --dry-run; the journal carries the brief before exit",
        }))
    }

    /// Prompts queued for the old task, the replace's own brief aside.
    fn replace_waiting(
        &self,
        record: &AgentRecord,
        brief_id: Option<&str>,
    ) -> Result<Vec<(String, Option<u64>)>> {
        Ok(self
            .pending_prompts(&record.name)?
            .into_iter()
            .filter(|(id, _)| Some(id.as_str()) != brief_id)
            .collect())
    }

    fn pending_refusal(&self, name: &str, waiting: &[(String, Option<u64>)]) -> AgentError {
        let now = agent::now_millis();
        let listed = waiting
            .iter()
            .map(|(id, at)| match at {
                Some(at) => format!(
                    "{id} (queued {} ago)",
                    crate::turn_state::format_age(now.saturating_sub(*at) as f64 / 1000.0)
                ),
                None => id.clone(),
            })
            .collect::<Vec<_>>()
            .join(", ");
        fail(format!(
            "{} prompt(s) queued for {name}'s old task still wait: {listed}; pass \
             --finish-pending-first to let the old session drain its own queue, or \
             --cancel-pending to set them aside untyped. The session wasn't exited",
            waiting.len()
        ))
    }

    /// Replace one lane's session with a fresh one carrying a new task
    /// (#3137). The brief queues after the harness exits and before the
    /// revive, so revive's own queue carry puts it first.
    pub fn replace(&self, name: &str, options: &ReplaceOptions) -> Result<Value> {
        self.fresh_in_place(
            name,
            options.profile.as_deref(),
            false,
            options.expected_token.as_deref(),
            options.when_idle || options.pending == ReplacePending::FinishFirst,
            options.wait_idle,
            options.startup_timeout,
            options.stop_background_tasks,
            options.discard_queued_input,
            Some(options),
            false,
        )
    }

    /// Apply a cross-harness switch (#3090). The journal is
    /// claimed under the lane's locks before exit, and bare revive
    /// and restart refuse it in every phase, the same-harness
    /// handoff included, so only this rerun finishes its handoff.
    #[allow(clippy::too_many_arguments)]
    pub fn harness_switch(
        &self,
        name: &str,
        profile_name: &str,
        expected: &str,
        when_idle: bool,
        wait_idle: Duration,
        startup_timeout: Duration,
        stop_background: bool,
        discard_queued_input: bool,
    ) -> Result<Value> {
        self.harness_switch_inspected(
            name,
            profile_name,
            expected,
            when_idle,
            wait_idle,
            startup_timeout,
            stop_background,
            discard_queued_input,
            false,
        )
    }

    /// [`Self::harness_switch`], with the operator's word that
    /// they inspected the pane after its teaching was cancelled,
    /// failed or lost. Without that escape the fence would wedge
    /// the lane for good, since no other verb may touch it and a
    /// rerun would keep the journal over the same filing.
    #[allow(clippy::too_many_arguments)]
    pub fn harness_switch_inspected(
        &self,
        name: &str,
        profile_name: &str,
        expected: &str,
        when_idle: bool,
        wait_idle: Duration,
        startup_timeout: Duration,
        stop_background: bool,
        discard_queued_input: bool,
        orientation_inspected: bool,
    ) -> Result<Value> {
        self.fresh_in_place(
            name,
            Some(profile_name),
            true,
            Some(expected),
            when_idle,
            wait_idle,
            startup_timeout,
            stop_background,
            discard_queued_input,
            None,
            orientation_inspected,
        )
    }

    /// The one fresh-session lifecycle behind the harness switch and the
    /// replace (#3090, #3137): journal, exit at an idle boundary, rewrite
    /// only launch identity, revive, then finish the slot rebind and the
    /// first prompt. `replace` adds the brief, the pending policy and the
    /// stale-state clearing; a switch keeps its distinct-harness rule and
    /// its canned notice.
    #[allow(clippy::too_many_arguments)]
    fn fresh_in_place(
        &self,
        name: &str,
        explicit_profile: Option<&str>,
        distinct: bool,
        expected: Option<&str>,
        when_idle: bool,
        wait_idle: Duration,
        startup_timeout: Duration,
        stop_background: bool,
        discard_queued_input: bool,
        replace: Option<&ReplaceOptions>,
        orientation_inspected: bool,
    ) -> Result<Value> {
        let pending_revive = journals(&self.registry)?
            .into_iter()
            .find(|j| j.name == name);
        let mut record = match &pending_revive {
            Some(journal) => {
                let (mut old, _) = stopped_artifact(&self.registry, journal)?;
                old.lifecycle = "running".into();
                old
            }
            None => match self.load(name) {
                Ok(record) => record,
                Err(error) => {
                    // A crash after the rename: the journal names the new lane.
                    let directory = self.registry.join(".restarts");
                    let found = fs::read_dir(&directory).ok().and_then(|entries| {
                        entries.filter_map(|e| e.ok()).find_map(|entry| {
                            let doc: Value =
                                serde_json::from_slice(&fs::read(entry.path()).ok()?).ok()?;
                            (doc["name"] == name)
                                .then(|| doc["replace"]["new_name"].as_str().map(str::to_owned))?
                        })
                    });
                    match found {
                        Some(new) => self.load(&new)?,
                        None => return Err(error),
                    }
                }
            },
        };
        // Owned, because settling a standing debt below reloads
        // the record it amended.
        let name = record.name.clone();
        let name = name.as_str();
        let found = self.switch_journal_at(&record);
        // The standing journal proves a rerun is the same operation, even
        // after the revive minted a new token.
        if found.is_none()
            && expected.is_some_and(|expected| !token_matches(expected, &record.token))
        {
            return Err(fail(
                "agent was replaced since it was read; nothing changed",
            ));
        }
        let mut journal_path = found.as_ref().map_or_else(
            || {
                self.registry
                    .join(".restarts")
                    .join(format!("{}.json", record.token))
            },
            |(path, _, _)| path.clone(),
        );
        let (prior, prior_bytes) = match found {
            Some((_, doc, bytes)) => (Some(doc), Some(bytes)),
            None => (None, None),
        };
        // A rerun finishes the operation its journal names, never a
        // different one the caller may be thinking about now.
        let brief_digest = replace.map(|options| {
            digest(
                format!(
                    "{}\0{}",
                    options.brief,
                    options.handoff.as_deref().unwrap_or_default()
                )
                .as_bytes(),
            )
        });
        if let Some(doc) = &prior {
            match (replace, doc.get("replace").filter(|v| v.is_object())) {
                (Some(options), Some(standing)) => {
                    if standing.get("new_name").is_some()
                        && standing["new_name"] != json!(options.new_name)
                    {
                        return Err(fail(
                            "an interrupted replace recorded a different --name; rerun it as it started",
                        ));
                    }
                    // Every choice a target rebuild would read from
                    // the caller, not just the slot's: a rerun that
                    // hasn't saved the target yet must not change the
                    // model, effort, purpose or bindings policy
                    // mid-operation.
                    for (key, value) in [
                        ("keep_checkout", json!(options.keep_checkout)),
                        ("task", json!(options.task)),
                        ("model", json!(options.model)),
                        ("effort", json!(options.effort)),
                        ("purpose_option", json!(options.purpose)),
                        ("pending", json!(format!("{:?}", options.pending))),
                        ("bindings", json!(format!("{:?}", options.bindings))),
                        ("force", json!(options.force)),
                    ] {
                        if standing.get(key).is_some() && standing[key] != value {
                            return Err(fail(format!(
                                "an interrupted replace recorded a different {key}; rerun it as it started"
                            )));
                        }
                    }
                    // Bases and branches name one choice per checkout,
                    // so order isn't part of the choice.
                    for (key, values) in
                        [("bases", &options.bases), ("branches", &options.branches)]
                    {
                        if let Some(recorded) = standing[key].as_array() {
                            let mut recorded: Vec<&str> =
                                recorded.iter().filter_map(Value::as_str).collect();
                            let mut values: Vec<&str> = values.iter().map(String::as_str).collect();
                            recorded.sort_unstable();
                            values.sort_unstable();
                            if recorded != values {
                                return Err(fail(format!(
                                    "an interrupted replace recorded a different {key}; rerun it as it started"
                                )));
                            }
                        }
                    }
                    if standing.get("keep_bindings").is_some()
                        && standing["keep_bindings"] != options.keep_bindings
                    {
                        return Err(fail(
                            "an interrupted replace recorded a different --keep-bindings; rerun it as it started",
                        ));
                    }
                    if standing["digest"].as_str() != brief_digest.as_deref() {
                        return Err(fail(
                            "an interrupted replace carries a different brief; rerun it \
                             with that brief, or finish it before replacing again",
                        ));
                    }
                }
                (Some(_), None) => {
                    return Err(fail(
                        "an interrupted harness switch stands for this agent; finish \
                         that switch before replacing it",
                    ));
                }
                (None, Some(_)) => {
                    return Err(fail(
                        "an interrupted replace stands for this agent; rerun that \
                         replace instead of a harness switch",
                    ));
                }
                (None, None) => {}
            }
            if explicit_profile
                .is_some_and(|profile| doc["harness_switch"]["profile"].as_str() != Some(profile))
            {
                return Err(fail(
                    "an interrupted switch names another target profile; finish that switch",
                ));
            }
        } else if journal_path.exists() {
            return Err(fail(
                "a restart journal already exists; finish that restart first",
            ));
        }
        if prior.is_none() && journals(&self.registry)?.iter().any(|j| j.name == name) {
            return Err(fail("a revive is already pending; finish it first"));
        }
        // The prior journal proves itself this lane's before any
        // debt settles beside it, by the claim's own rule and byte
        // for byte. The loose reader also matches another lane's
        // planned replace when this lane is its `new_name`, so a
        // caller whose flags and brief happened to match every
        // choice that stranger recorded could amend and save the
        // pinned record below, and only then did the claim refuse
        // the operation. The claim still repeats the check under
        // its locks, since this read holds none; what changes is
        // that no write stands ahead of the proof any more. A
        // journal in a phase or schema the strict reader doesn't
        // know earns no exemption rather than this refusal, so that
        // reader still names it as invalid.
        let own_prior = match (&prior, prior_bytes) {
            (Some(doc), Some(bytes)) => {
                if fs::read(&journal_path).ok().as_deref() != Some(bytes.as_slice()) {
                    return Err(fail(
                        "the standing journal finished or changed while this run \
                         judged it; rerun the command",
                    ));
                }
                if !restart_journal_names_lane(doc, name) {
                    return Err(refused(format!(
                        "{} refused: another lane's replace reserves {name:?} \
                         as its new name; finish that replace first; nothing was changed",
                        if replace.is_some() {
                            "the replace"
                        } else {
                            "the harness switch"
                        }
                    )));
                }
                OwnRestartJournal::proved(&journal_path, name, bytes)
            }
            _ => None,
        };
        // A debt an earlier revive left settles here, before a
        // target is built from the record and long before anything
        // is typed. This route's own revive fences the shortcut
        // out — its restart journal has to let it through — so a
        // standing debt used to surface only after `/exit`, beside
        // a bare shell, and the target saved by then still carried
        // the edge the amendment would have rejudged. A pending
        // revive journal still wins, since finishing it is what
        // owes and amends the debt.
        if pending_revive.is_none()
            && self.settle_debts_before_exit(
                name,
                if replace.is_some() {
                    "the replace"
                } else {
                    "the harness switch"
                },
                own_prior.as_ref(),
            )?
        {
            record = self.load(name)?;
        }
        let revive_pending = journals(&self.registry)?.iter().any(|j| j.name == name);
        // The handoff is owed when the journal says so, and also
        // when someone else already finished the revive: a bare
        // revive, a restore or a crash between the revive and the
        // journal move leaves a live candidate under a new token
        // beside a journal still at its earlier phase. Reviving
        // that live lane again could only refuse, and the rerun
        // this journal asks for is the handoff either way.
        let handoff_pending = prior.as_ref().is_some_and(|doc| {
            doc["phase"] == "handoff"
                || (!revive_pending
                    && record.extra.contains_key("harness_switch")
                    && doc["token"]
                        .as_str()
                        .is_some_and(|token| token != record.token))
        });
        let verb = if replace.is_some() {
            "replace"
        } else {
            "a harness switch"
        };
        let pane = if prior.is_some() {
            record
                .pane_id
                .clone()
                .ok_or_else(|| fail("no recorded pane"))?
        } else {
            self.fresh_pane(&record, verb)?
        };
        let profile_name = prior
            .as_ref()
            .and_then(|doc| doc["harness_switch"]["profile"].as_str().map(str::to_owned))
            .or_else(|| explicit_profile.map(str::to_owned))
            .or_else(|| {
                replace.and_then(|_| {
                    record
                        .extra
                        .get("harness_switch")
                        .and_then(|m| m["profile"].as_str().map(str::to_owned))
                        .or_else(|| record.profile.clone())
                })
            });
        // Shared with the exit's queue policy, which cancels arrivals
        // during the wait and records them here for the journal.
        let cancelled = std::cell::RefCell::new(
            prior
                .as_ref()
                .and_then(|doc| doc["replace"]["pending_cancelled"].as_array().cloned())
                .unwrap_or_default(),
        );
        let (mut when_idle, mut stop_background, mut discard_queued_input) =
            (when_idle, stop_background, discard_queued_input);
        let mut interrupted_this_run = false;
        let forced = std::cell::RefCell::new(
            prior
                .as_ref()
                .and_then(|doc| doc["replace"]["forced"].as_object().cloned())
                .map(Value::Object),
        );
        if forced.borrow().is_some() {
            // The interrupt already happened, and the harness may have
            // started another turn since: a rerun waits for the same
            // idle proof instead of refusing a lane it interrupted.
            when_idle = true;
            stop_background = true;
            discard_queued_input = true;
        }
        let mut replace_idle = true;
        let mut replace_waiting: Vec<(String, Option<u64>)> = Vec::new();
        let mut recycled: Option<Value> = prior
            .as_ref()
            .and_then(|doc| doc["replace"].get("recycled").cloned())
            .filter(|v| !v.is_null());
        // What the preflight judged, journalled at `exiting` so a
        // rerun can tell its own finished recycle from a row other
        // work advanced to the same agent and task. Shared with the
        // exit's before-exit hook, which is where the preflight runs.
        let slot_plan = std::cell::RefCell::new(
            prior
                .as_ref()
                .and_then(|doc| doc["replace"].get("slot_plan").cloned())
                .filter(|plan| plan.is_object()),
        );
        let mut arrivals_cancelled: Vec<String> = prior
            .as_ref()
            .and_then(|doc| doc["replace"]["arrivals_cancelled"].as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let mut exit_notes = prior.as_ref().map(|doc| {
            json!({"discarded_queued_input": doc["discarded_queued_input"],
                   "stopped_background_items": doc["stopped_background_items"]})
        });
        // A fresh replace decides idleness and the old task's queue
        // before anything is journalled. A rerun's queue holds the brief
        // and whatever arrived meanwhile, and both belong to the new
        // session.
        if let (Some(options), None) = (replace, &prior) {
            // Idle is the verified status `agentctl status` reports, read
            // from the recorded pane through its workspace client, the
            // same proof the exit repeats twice under the lifecycle lock.
            // A dead harness counts: a finished lane whose process is
            // gone is exactly what replace is for.
            record.input_allowed()?;
            if record.lifecycle != "running" {
                return Err(fail(format!(
                    "{name}'s lifecycle is {}, not running; nothing changed",
                    record.lifecycle
                )));
            }
            if options.new_name.is_some() && options.keep_checkout && record.slot.is_some() {
                return Err(fail(
                    "renaming a slotted lane needs its slot recycled under the new name; --keep-checkout would leave the slot naming the old agent",
                ));
            }
            if let Some(new_name) = &options.new_name {
                crate::subagents::name(new_name)?;
                // A name no record holds can still be another
                // journal's target. Refusing it now is what lets
                // the handoff rename own this replace's restart
                // journal later without also claiming a stranger's.
                self.refuse_reserved_name(new_name, "replace")?;
                if self.load(new_name).is_ok() {
                    return Err(fail(format!("agent '{new_name}' is already registered")));
                }
                let scan = self.scan_chat_bindings(name, &Self::binding_tokens(&record), &[])?;
                if !scan.matched.is_empty() && options.bindings == RenameBindings::Refuse {
                    return Err(refused(rename_bindings_refusal(name, new_name, &scan)));
                }
            }
            let status = if self.revive_liveness(&record) == ProcessLiveness::Dead {
                "dead".to_owned()
            } else {
                let client = self.workspace_client(&record);
                match AgentApi::pane_info(&client, &pane) {
                    Ok(info) if info.pane_id == pane => info.status,
                    Ok(_) => "another pane".to_owned(),
                    Err(error) => format!("unreadable ({error})"),
                }
            };
            let idle = matches!(status.as_str(), "idle" | "done" | "dead");
            if !idle && !options.force && !when_idle {
                return Err(fail(format!(
                    "{name} isn't idle (status {status}), and replace is for finished \
                     lanes; --when-idle waits for the turn to end, and --force \
                     interrupts it, stops its background items and discards its queued \
                     UI input. Nothing changed"
                )));
            }
            if !options.keep_bindings && self.designated_coordinator()?.as_deref() == Some(name) {
                return Err(fail(format!(
                    "{name} is this registry's designated coordinator, and a replace \
                     severs the identity that designation names; hand the designation \
                     over first, or pass --keep-bindings to keep it. Nothing changed"
                )));
            }
            let waiting = self.replace_waiting(&record, None)?;
            if !waiting.is_empty() && options.pending == ReplacePending::Refuse {
                return Err(self.pending_refusal(name, &waiting));
            }
            if status == "dead"
                && !waiting.is_empty()
                && options.pending == ReplacePending::FinishFirst
            {
                return Err(fail(format!(
                    "{name}'s harness is dead, so it can't drain the {} prompt(s) still \
                     queued for its old task; pass --cancel-pending to set them aside \
                     untyped. Nothing changed",
                    waiting.len()
                )));
            }
            replace_idle = idle;
            replace_waiting = waiting;
        }
        let (mut target, fresh, from, from_session) = if handoff_pending
            || (prior.is_some() && record.extra.contains_key("harness_switch"))
        {
            // A handoff journal decides on its own. Success used to
            // clear the marker before unlinking the journal and
            // ignore an unlink failure, so a crash in that window
            // left a handoff journal beside a record with no marker,
            // and rebuilding a target from it put the live lane back
            // on the exit path. The journal carries the same facts
            // the marker did.
            let empty = json!({});
            let marker = record.extra.get("harness_switch").unwrap_or(&empty);
            let journalled = prior
                .as_ref()
                .map(|doc| &doc["harness_switch"])
                .unwrap_or(&empty);
            let field = |key: &str| {
                marker[key]
                    .as_str()
                    .or_else(|| journalled[key].as_str())
                    .map(str::to_owned)
            };
            (
                record.clone(),
                field("session").unwrap_or_default(),
                field("from").unwrap_or_default(),
                field("from_session"),
            )
        } else {
            let profile = profile_name
                .as_deref()
                .map(|profile| self.fresh_profile(&record, profile, distinct))
                .transpose()?;
            let to = profile
                .as_ref()
                .map_or_else(|| record.harness.clone(), |p| p.harness.clone());
            if let Some(options) = replace {
                if let Some(model) = &options.model {
                    crate::profiles::validate_model(&to, model)?;
                }
                if let Some(effort) = &options.effort {
                    crate::profiles::validate_effort(&to, effort)?;
                }
            }
            let fresh = prior
                .as_ref()
                .and_then(|d| d["harness_switch"]["session"].as_str().map(str::to_owned))
                .map_or_else(new_conversation_id, Ok)?;
            let from_session = record
                .effective_native_session()
                .map(|n| n.value)
                .or_else(|| record.session_value.clone());
            let mut target = record.clone();
            target.harness = to.clone();
            target.profile = profile_name.clone();
            target.adapter = if to == "muse" {
                "herdr-pane".into()
            } else {
                "herdr".into()
            };
            // An explicit profile decides cleanly. Keeping the recorded
            // one keeps the per-agent overrides, as a restart does.
            if explicit_profile.is_some() {
                target.model = None;
                target.reasoning_effort = None;
                target.model_override = None;
                target.args_override = None;
            }
            if let Some(options) = replace {
                if options.model.is_some() {
                    target.model_override = options.model.clone();
                }
                if options.effort.is_some() {
                    target.reasoning_effort = options.effort.clone();
                }
            }
            target.resolved_model = None;
            target.effective_reasoning_effort = None;
            // The goal goes whole, not only its session pin: goal text
            // standing beside a fresh conversation is the old task
            // leaking into the new one (#3137).
            target.goal = None;
            target.goal_delivery = None;
            target.goal_session_id = None;
            target.goal_command = None;
            target.goal_messages.clear();
            target.goal_message_id = None;
            if replace.is_some() {
                // Unnamed deviations the review found: a standing lane's
                // completion nobody reports, and the old task's masks and
                // start arguments aren't the new task's base.
                target.set_standing(false);
                target.set_pinned(None);
                if explicit_profile.is_some() {
                    target.masked_paths_override = None;
                    target.user_args = None;
                    target.args_change = None;
                }
            }
            target.resume = None;
            target.native_session = None;
            target.session_agent = None;
            target.session_value = None;
            let predecessor = if record.anchors_with_harness_identity() {
                record.harness_anchor().cloned()
            } else {
                record.custom_process_identity.clone()
            };
            target.custom_process_identity = None;
            target.harness_identity = None;
            target.anchor_rule = None;
            if target.adapter == "herdr" {
                target.harness_identity = predecessor;
                target.anchor_rule = Some(ANCHOR_RULE);
            } else {
                target.custom_process_identity = predecessor;
            }
            target.extra.insert(
                "harness_switch".into(),
                json!({
                "from": record.harness, "from_session": from_session,
                "session": fresh, "profile": profile_name,
                "sever_bindings": replace.is_some_and(|o| !o.keep_bindings && o.bindings == RenameBindings::Refuse)}),
            );
            if let Some(options) = replace {
                let purpose = control::resolve_purpose(
                    options.purpose.as_deref(),
                    None,
                    Some(&options.brief),
                );
                target.set_purpose(purpose.as_deref());
            }
            let mut target = if profile.is_some() {
                target.launch_spec = Some(json!({"argv": []}));
                let (refreshed, _) = self.refreshed_from_profile(&target)?;
                refreshed
            } else {
                // No profile anywhere: the recorded launch spec replays
                // with a fresh conversation selector.
                target
            };
            if distinct && !target.environment_names.is_empty() {
                return Err(fail(
                    "target profile names environment variables; a same-pane launch cannot inject them",
                ));
            }
            if target.harness == "muse"
                && target.reasoning_effort.as_deref() == Some("ultra")
                && !target
                    .environment_names
                    .iter()
                    .any(|n| n == "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT")
            {
                return Err(fail(
                    "ultra needs its experimental gate in the launch environment, which \
                     this launch doesn't carry; the harness would silently run at xhigh. \
                     Use a profile that declares ultra, or a lower --effort",
                ));
            }
            target.extra.insert(FRESH_REVIVE.into(), json!({"schema": FRESH_REVIVE_SCHEMA, "session": fresh, "reason": if replace.is_some() { "replace" } else { "harness switch" }}));
            if target.harness == "claude"
                && record.harness != "claude"
                && !claude_workspace_trusted(&record.cwd)
            {
                return Err(fail(format!(
                    "Claude does not already trust {}; refusing before exit, because its trust dialog would strand the pane. Trust the workspace in Claude first",
                    record.cwd
                )));
            }
            let reuse = target.environment_names.is_empty().then(|| pane.clone());
            self.revive_launch_plan(&target, startup_timeout, reuse, None)?;
            (target, fresh, record.harness.clone(), from_session)
        };
        // A launch carrying profile environment gets a fresh tab, because
        // a reused shell can't receive those values (#1139). Everything
        // else stays in the recorded pane, and that stays proved.
        let require_reuse = target.environment_names.is_empty();
        let switch = json!({"from": from, "from_session": from_session,
            "harness": target.harness, "profile": profile_name, "session": fresh});
        let brief_id = prior
            .as_ref()
            .and_then(|doc| doc["replace"]["message_id"].as_str().map(str::to_owned))
            .or_else(|| {
                replace.map(|options| {
                    options
                        .message_id
                        .clone()
                        .unwrap_or_else(|| format!("replace-{}", &fresh[..8.min(fresh.len())]))
                })
            });
        let first_prompt = prior
            .as_ref()
            .and_then(|doc| doc["replace"]["brief"].as_str().map(str::to_owned))
            .or_else(|| {
                replace.map(|options| {
                    self.replace_first_prompt(
                        &target,
                        name,
                        &target.harness,
                        &from,
                        from_session.as_deref(),
                        options,
                    )
                })
            });
        // The fresh mark names the brief, so the revive journal
        // built from it can decide the teaching on its own. Only a
        // target this run still saves takes the field; a target a
        // prior run already published keeps its record whole, and
        // the switch journal answers for it instead.
        if let Some(id) = &brief_id {
            if !record.extra.contains_key("harness_switch") {
                if let Some(marker) = target
                    .extra
                    .get_mut(FRESH_REVIVE)
                    .and_then(Value::as_object_mut)
                {
                    marker.insert("brief_id".to_owned(), json!(id));
                }
            }
        }
        // The composed prompt is judged before anything changes, with
        // the exact refusal its enqueue would apply. Composition used
        // to sit below the side effects, so a near-limit brief lost a
        // forced lane its turn and its queue, exited the session, may
        // have recycled the slot, and only then refused at the queue,
        // with every rerun refusing the same journalled text. The
        // brief id is judged beside it, by phase and text: a fresh
        // replace may not find its id standing at all, and a rerun
        // may find only its own journalled brief. A pending revive
        // journal is the exception, since the brief then stands in
        // the archive or the new queue and `finish_revive` judges
        // both; the size check still runs, because an oversized
        // brief can never be typed wherever it stands.
        if let (Some(prompt), Some(id)) = (&first_prompt, &brief_id) {
            let standing = if revive_pending {
                None
            } else {
                standing_queue_item(&self.queue(name)?, id)?
            };
            match (&prior, &standing) {
                (None, Some(_)) => Self::refuse_taken_brief_id(&self.queue(name)?, id)?,
                (Some(_), Some(item)) => Self::judge_standing_brief(item, id, prompt)?,
                _ => {}
            }
            if standing.is_none() {
                if let Err(refusal) = Self::check_replace_prompt(prompt) {
                    let phase = prior
                        .as_ref()
                        .and_then(|doc| doc["phase"].as_str())
                        .unwrap_or_default();
                    return Err(fail(
                        if prior.is_some() && !matches!(phase, "planned" | "exiting" | "") {
                            format!(
                                "the journalled first prompt can never be queued: {refusal}. \
                                 The old session has already exited and the replace journal \
                                 stands at {}, so no rerun with this brief can finish it; \
                                 recover the lane by hand from that journal (a shorter task \
                                 needs a fresh lane or a hand-edited journal, never a rerun \
                                 that pretends nothing changed)",
                                journal_path.display()
                            )
                        } else if prior.is_some() {
                            // `exiting` is written before the exit is
                            // typed and a dead lane never exits at
                            // all, so this phase can't say whether
                            // the harness is gone.
                            format!(
                                "the journalled first prompt can never be queued: {refusal}. \
                                 The standing journal at {} is at {phase} and carries this \
                                 same brief, and that phase doesn't prove whether the old \
                                 harness has exited, so check the pane, then finish or \
                                 discard that replace before starting a shorter one",
                                journal_path.display()
                            )
                        } else {
                            refusal
                        },
                    ));
                }
            }
        }
        // Preparation runs only when the replace actually severs:
        // bindings not kept, and the policy `Refuse` or `End`, since
        // `--keep-bindings` keeps the former tokens whatever the policy
        // says and `Move` keeps the span with them. `End` prepares in
        // the exit loop like `Refuse`, rather than before the save that
        // removes the tokens, since that save doesn't happen at all on
        // a run whose rename ends up owed.
        let severing = replace.is_some_and(|o| replace_severs(o.keep_bindings, o.bindings));
        let departure: std::cell::RefCell<Option<DepartureAttempt>> = std::cell::RefCell::new(None);
        // Built at each write, because the exit's wait can cancel
        // arrivals and its before-exit hook judges the slot plan: the
        // `exiting` journal has to carry both.
        let replace_journal = || {
            replace.map(|options| {
                json!({
                    "brief": first_prompt, "digest": brief_digest,
                    "message_id": brief_id, "handoff": options.handoff.is_some(),
                    "purpose": target.purpose(), "pending_cancelled": *cancelled.borrow(),
                    "keep_bindings": options.keep_bindings, "new_name": options.new_name,
                    "keep_checkout": options.keep_checkout, "task": options.task,
                    "bases": options.bases, "branches": options.branches,
                    "model": options.model, "effort": options.effort,
                    "purpose_option": options.purpose,
                    "pending": format!("{:?}", options.pending),
                    "bindings": format!("{:?}", options.bindings),
                    "force": options.force,
                    "slot_plan": *slot_plan.borrow(),
                    "recycled": prior.as_ref().and_then(|doc| doc["replace"].get("recycled").cloned()),
                    "arrivals_cancelled": prior.as_ref().and_then(|doc| doc["replace"].get("arrivals_cancelled").cloned()),
                    "forced": *forced.borrow(),
                    // The nonce and old token land in the `exiting`
                    // journal the hook writes under the lock, and in a
                    // dead branch's `exited`: a crash between the two
                    // would lose a nonce recorded only in the second. A
                    // rerun keeps the recorded pair through its
                    // `planned` write rather than overwriting them.
                    "departure": departure.borrow().as_ref()
                        .map(DepartureAttempt::journal_document)
                        .or_else(|| prior.as_ref().and_then(|doc| doc["replace"].get("departure").cloned())),
                })
            })
        };
        let write = |phase: &str, notes: &ExitNotes| -> Result<()> {
            agent::create_private_directory(
                &self.registry.join(".restarts"),
                "restart journal directory",
                false,
                false,
            )?;
            agent::atomic_json(
                &journal_path,
                &json!({
                "schema":"agentctl-restart/v1","name":name,"token":record.token,
                "session":fresh,"phase":phase,"discarded_queued_input":notes.discarded_queued_input,"stopped_background_items":notes.stopped_background_items,"harness_switch":switch,
                "replace":replace_journal(),
                "old_record": serde_json::to_value(&record).unwrap_or_default(), "started_at": unix_seconds()}),
            )
        };
        // The claim: this operation owns its names and its journal
        // before anything is cancelled or interrupted, under the
        // locks that exclude every other claimant. The entry checks
        // above hold no lock at all, so the reservation they proved
        // could change while a target was built and a forced
        // interrupt waited — a start could take the new name under
        // its lifecycle lock, a second replace could reserve it too,
        // and the unlocked `planned` write could land over an
        // ordinary restart journal that claimed the path first. The
        // creation routes already settle this the same way, with an
        // early unlocked check for a cheap refusal and the binding
        // one under the lock.
        //
        // The name set is a union rather than old plus new, because a
        // crash after the rename leaves the record answering to the
        // new name while the journal still reserves the original.
        // Chat-binding comes first, then the designation where a
        // fresh severing judgement reads it, then the sorted exact
        // lifecycle locks, which is the global order; identity and
        // the cap leaf stay out, since the claim names no pane
        // identity and writes no departure, and holding no leaf means
        // nothing here waits for binding while holding one.
        let mut claim_names = BTreeSet::from([name.to_owned()]);
        if let Some(doc) = &prior {
            claim_names.extend(doc["name"].as_str().map(str::to_owned));
            claim_names.extend(doc["replace"]["new_name"].as_str().map(str::to_owned));
        }
        claim_names.extend(replace.and_then(|options| options.new_name.clone()));
        let claim_what = if replace.is_some() {
            "the replace"
        } else {
            "the harness switch"
        };
        let empty_notes = ExitNotes {
            discarded_queued_input: Vec::new(),
            stopped_background_items: Some(Vec::new()),
        };
        {
            let _binding = chat_binding_lock(&self.registry)?;
            let _designation = (prior.is_none()
                && replace.is_some_and(|options| !options.keep_bindings))
            .then(|| self.designation_lock())
            .transpose()?;
            let _lifecycle: Vec<LifecycleLock> = claim_names
                .iter()
                .map(|claimed| self.lock_exact(claimed))
                .collect::<Result<_>>()?;
            // An exact lock beside a live alias excludes nobody,
            // because ordinary routes lock the alias's target instead.
            for claimed in &claim_names {
                if let Some(alias) = self.read_alias(claimed)? {
                    if alias.expired(unix_seconds()) {
                        self.prune_alias(claimed)?;
                    } else {
                        return Err(fail(format!(
                            "'{claimed}' is an alias of '{}' until {}; {claim_what} \
                             changed nothing",
                            alias.new,
                            format_et(alias.expires)
                        )));
                    }
                }
            }
            // The journal this run claims still stands, word for word,
            // and it's really this lane's, by the same rule the entry
            // already asked before any debt could write anything. The
            // loose reader also matches a replace's new name, so a
            // stranger's planned replace targeting this lane reads
            // as a prior journal today; only a handoff may name
            // another lane, because only then has the rename already
            // happened. This is the binding copy, since it stands
            // under the locks.
            if let Some(doc) = &prior {
                let standing: Value = fs::read(&journal_path)
                    .ok()
                    .and_then(|bytes| serde_json::from_slice(&bytes).ok())
                    .filter(|standing| standing == doc)
                    .ok_or_else(|| {
                        fail(
                            "the standing journal finished or changed while this run \
                             built its target; rerun the command",
                        )
                    })?;
                let _ = standing;
                if !restart_journal_names_lane(doc, name) {
                    return Err(refused(format!(
                        "{claim_what} refused: another lane's replace reserves {name:?} \
                         as its new name; finish that replace first; nothing was changed"
                    )));
                }
            }
            // Revive ownership, rediscovered by canonical name: the
            // entry looked the requested name up, so an alias missed
            // it. This operation can leave a revive journal in two
            // places, and each has its own proof. The original
            // relaunch revives the generation the journal's document
            // names, beside the marker its saved target carries, so
            // a bare revive before any target save stays a
            // stranger's. A handoff rerun that revives a lane which
            // died since revives the live generation instead, and
            // the document still names the original: what proves
            // that revive this operation's is the journal itself,
            // standing in `handoff` at that revive's old token,
            // since only a saved target and a minted token put it
            // there. The marker can't be part of the second proof,
            // because success clears it before unlinking the journal
            // and a crash in that window leaves a handoff beside no
            // marker at all, which the rerun already reads its facts
            // from. Asking only the first proof wedged the lane for
            // good, with this claim sending the operator to a bare
            // revive that the journal fences straight back here.
            let standing_revive = journals(&self.registry)?
                .into_iter()
                .find(|journal| journal.name == name);
            let own_revive = match (&prior, &standing_revive) {
                (Some(doc), Some(journal))
                    if (doc["token"].as_str() == Some(journal.old_token.as_str())
                        && record.extra.contains_key("harness_switch"))
                        || (doc["phase"] == "handoff"
                            && journal_path
                                == self
                                    .registry
                                    .join(".restarts")
                                    .join(format!("{}.json", journal.old_token))) =>
                {
                    Some(name)
                }
                _ => None,
            };
            let names: Vec<&str> = claim_names.iter().map(String::as_str).collect();
            self.refuse_stranger_journals(
                claim_what,
                &names,
                prior.as_ref().map(|_| journal_path.as_path()),
                own_revive,
                None,
            )?;
            // The record whole, not its token alone: the target was
            // built unlocked, and saving it as owner much later would
            // lose a same-token write nobody named. A lane
            // mid-publication under its own revive journal is the
            // revive's to judge under its locks.
            match (own_revive, &standing_revive, self.read_record(name)) {
                (Some(_), Some(journal), Ok(current))
                    if current.token == journal.old_token || current.token == journal.new_token => {
                }
                (Some(_), Some(_), Err(_)) => {}
                (_, _, Ok(current)) if current == record => {}
                (_, _, Ok(_)) => {
                    return Err(fail(
                        "the record changed while the target was built; nothing \
                         changed, so rerun the command",
                    ));
                }
                (_, _, Err(error)) => return Err(error),
            }
            // A departure is fenced, with one deliberate exception. A
            // fresh switch or replace, one that keeps its bindings, and
            // a handoff under the new token all refuse a marker: a stop
            // already moved that lane's reports, and relaunching it
            // would say nothing about the span that's gone. A severing
            // rerun on the same token accepts one instead, because a
            // compliant stop refuses a standing journal, so the marker
            // is this operation's own whether or not a crash fell
            // before the journal recorded its nonce. Malformed markers
            // fail closed either way.
            if severing
                && prior
                    .as_ref()
                    .is_some_and(|doc| doc["token"].as_str() == Some(record.token.as_str()))
            {
                self.clean_departures()?;
            } else {
                self.refuse_departure_pin(claim_what, name, &record.token)?;
            }
            if prior.is_none() {
                // An ordinary planned or stale journal at this path is
                // invisible to the strict reader, and the write below
                // would land over it.
                if journal_path.exists() {
                    return Err(fail(
                        "a restart journal already exists; finish that restart first",
                    ));
                }
                if let Some(options) = replace {
                    if let Some(new_name) = &options.new_name {
                        match self.read_record(new_name) {
                            Ok(_) => {
                                return Err(fail(format!(
                                    "agent '{new_name}' is already registered"
                                )));
                            }
                            Err(AgentError::UnknownAgent(_)) => {}
                            // A queue-only directory under the new name
                            // lands here. It used to pass the entry and
                            // then owe the rename for ever at the
                            // handoff, where the rename refuses any
                            // standing directory.
                            Err(error) => return Err(error),
                        }
                        let scan =
                            self.scan_chat_bindings(name, &Self::binding_tokens(&record), &[])?;
                        if !scan.matched.is_empty() && options.bindings == RenameBindings::Refuse {
                            return Err(refused(rename_bindings_refusal(name, new_name, &scan)));
                        }
                    }
                    if !options.keep_bindings
                        && self.designated_coordinator()?.as_deref() == Some(name)
                    {
                        return Err(fail(format!(
                            "{name} is this registry's designated coordinator, and a \
                             replace severs the identity that designation names; hand \
                             the designation over first, or pass --keep-bindings to keep \
                             it. Nothing changed"
                        )));
                    }
                }
                write("planned", &empty_notes)?;
            }
        }
        // Every lock drops here, and the side effects below need that:
        // the interrupt takes the lifecycle lock with a bound, and the
        // planned journal is what carries the reservation across the
        // gap. Two concurrent reruns of one operation can both pass a
        // brief claim before either advances the journal, though the
        // whole-document reread catches the common case where one has
        // already moved on; a claim isn't an operation mutex.
        // Only now, with the profile, model, effort, trust and launch
        // plan all proved, does anything change (#3137 review).
        if let (Some(_), None) = (replace, &prior) {
            let acted = (|| -> Result<()> {
                if let (Some(options), None) = (replace, &prior) {
                    // No poll of replace's own stands here. The exit below owns
                    // the one idle-and-empty-queue proof, bound to the record
                    // and the pane, and the slot preflight runs in its
                    // before-exit hook under the lifecycle lock; a weaker poll
                    // beside it read a lane idle with prompts still queued,
                    // preflighted a clean tree, and then let the exit wait
                    // through the queue that dirtied it (#3137 review).
                    if options.pending == ReplacePending::Cancel {
                        for (id, at) in &replace_waiting {
                            let outcome = self.cancel_message(
                                name,
                                id,
                                "queued for the task this replace ended",
                            )?;
                            cancelled.borrow_mut().push(json!({
                                "message_id": id, "queued_at_ms": at,
                                "outcome": outcome["outcome"].clone(),
                            }));
                        }
                    }
                    if options.force {
                        stop_background = true;
                        discard_queued_input = true;
                        if !replace_idle {
                            let report = self.interrupt_turn_discarding(
                                name,
                                Duration::from_secs(30),
                                wait_idle,
                                &agent::SystemRuntime::default(),
                            )?;
                            if report["interrupted"] != true {
                                // The queue policy already ran, deliberately:
                                // cancelling after an interrupt would let the
                                // dispatcher deliver an old prompt into the
                                // turn the interrupt just ended.
                                return Err(fail(format!(
                                "--force didn't interrupt {name}: {}; the session wasn't exited{}",
                                report["detail"]
                                    .as_str()
                                    .unwrap_or("no running turn was visible"),
                                if cancelled.borrow().is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        ", though {} queued prompt(s) for the old task were already cancelled",
                                        cancelled.borrow().len()
                                    )
                                }
                            )));
                            }
                            *forced.borrow_mut() = Some(report);
                            interrupted_this_run = true;
                            when_idle = true;
                        }
                    }
                }
                Ok(())
            })();
            if let Err(error) = acted {
                // A refusal before anything is exited leaves no journal
                // fencing bare revive, exactly as it didn't before the
                // claim wrote one; the error already names the prompts
                // the queue policy cancelled.
                let _ = fs::remove_file(&journal_path);
                return Err(error);
            }
            // The journal now records what the queue policy and the
            // interrupt actually did. Without this a crash keeps a
            // planned journal whose rerun skips the whole block and
            // reports no cancelled prompt. A failure here keeps it.
            write("planned", &empty_notes)?;
        }
        // The pending policy, applied to whatever queue a poll finds.
        // The brief itself isn't the old task's, and a prompt already
        // cancelled and recorded isn't judged twice.
        let apply_pending = |pending: &[(String, Option<u64>)]| -> Result<()> {
            let Some(options) = replace else {
                return Ok(());
            };
            let waiting: Vec<(String, Option<u64>)> = pending
                .iter()
                .filter(|(id, _)| Some(id.as_str()) != brief_id.as_deref())
                .cloned()
                .collect();
            if waiting.is_empty() {
                return Ok(());
            }
            match options.pending {
                ReplacePending::FinishFirst => Ok(()),
                ReplacePending::Refuse => Err(self.pending_refusal(name, &waiting)),
                ReplacePending::Cancel => {
                    for (id, at) in &waiting {
                        if cancelled
                            .borrow()
                            .iter()
                            .any(|row| row["message_id"].as_str() == Some(id.as_str()))
                        {
                            continue;
                        }
                        let outcome = self.cancel_message(
                            name,
                            id,
                            "queued for the task this replace ended",
                        )?;
                        cancelled.borrow_mut().push(json!({
                            "message_id": id, "queued_at_ms": at,
                            "outcome": outcome["outcome"].clone(),
                        }));
                    }
                    Ok(())
                }
            }
        };
        // The slot preflight, at the exit's final proof or, for a
        // harness already dead, right after its queue is judged. A
        // pure pass answers whether this operation's own recycle
        // journal stands, and recovers nothing; the locked pass is
        // the one that settles it.
        let preflighted = std::cell::Cell::new(false);
        let own_recycle = std::cell::Cell::new(false);
        let preflight_slot = |pure: bool| -> Result<bool> {
            if pure && preflighted.get() {
                return Ok(own_recycle.get());
            }
            if let Some(options) =
                replace.filter(|o| !o.keep_checkout && record.slot.is_some() && recycled.is_none())
            {
                let plan = slot_plan.borrow().clone();
                // A refusal here can remove the planned journal, so
                // the error names the prompts the queue policy already
                // cancelled, arrivals during the wait included, rather
                // than leaving them unrecorded (#3137 review).
                let (answer, judged) = self
                    .recycle_slot(&record, options, true, plan.as_ref(), false, pure)
                    .map_err(|error| {
                        let cancelled = cancelled.borrow();
                        let named: Vec<&str> = cancelled
                            .iter()
                            .filter_map(|row| row["message_id"].as_str())
                            .collect();
                        if named.is_empty() {
                            error
                        } else {
                            fail(format!(
                                "{error}; these prompts for the old task were already \
                                 cancelled and won't be typed: {}",
                                named.join(", ")
                            ))
                        }
                    })?;
                if judged.is_some() {
                    // A recognized finish can only stand under a plan
                    // and judges none, so the recorded plan stands;
                    // every real preflight replaces it with what it
                    // just judged, since a checkout that moved
                    // cleanly during the wait leaves the cached plan
                    // naming a head the slot no longer holds.
                    *slot_plan.borrow_mut() = judged;
                }
                preflighted.set(true);
                own_recycle.set(answer["own_recycle_journal"] == true);
                return Ok(own_recycle.get());
            }
            Ok(false)
        };
        // The locked pass always runs, cached pure preflight or
        // not. The cache only keeps a re-wait from judging the slot
        // purely again and again; it proves nothing about the tree
        // by the time the final proof stands, because the lane
        // plainly worked through that wait and could have dirtied
        // its slot, moved a checkout or gained a journal there.
        // Skipping the recheck on a cache hit left every one of
        // those to surface at the real recycle, after the harness
        // had already exited. The cached plan still travels in, so
        // this is the pinned preflight rather than a first one.
        let locked_slot = || -> Result<()> {
            // Strangers first, ahead of the preflight that's allowed
            // to recover this operation's own recycle. The exit holds
            // only this lane's lifecycle lock and can't take binding
            // or the new name's lock inside it without reversing the
            // order, so for the new name this is a snapshot: what
            // excludes a compliant claimant is the standing planned
            // journal its own claim reads. No revive journal should
            // stand at a final proof either, since the revive hasn't
            // started, and a severing lane's marker is its own.
            let named = |error: AgentError| {
                let cancelled = cancelled.borrow();
                let named: Vec<&str> = cancelled
                    .iter()
                    .filter_map(|row| row["message_id"].as_str())
                    .collect();
                if named.is_empty() {
                    error
                } else {
                    fail(format!(
                        "{error}; these prompts for the old task were already cancelled \
                         and won't be typed: {}",
                        named.join(", ")
                    ))
                }
            };
            let names: Vec<&str> = claim_names.iter().map(String::as_str).collect();
            self.refuse_stranger_journals(claim_what, &names, Some(&journal_path), None, None)
                .map_err(named)?;
            if !severing {
                self.refuse_departure_pin(claim_what, name, &record.token)
                    .map_err(named)?;
            }
            // A debt that appeared during the wait refuses here,
            // while nothing has been typed. Settling one takes
            // binding before lifecycle, so the exit's own lock is
            // no place to amend it; the entry already settled every
            // debt that stood then.
            if pending_revive.is_none() {
                self.refuse_standing_revive_debt(name)?;
            }
            let _ = preflight_slot(false)?;
            Ok(())
        };

        // The pure judgement and the preparation, without the lifecycle
        // lock. Today's checks aren't all reads, so this variant
        // cancels no arrivals, clears no draft with keys and extends no
        // exit notes: the screen checks run against throwaway notes,
        // and a draft the locked pass may clear, like a queue the
        // `Cancel` policy would empty, answers "the locked pass will
        // settle this" rather than refusing an attempt the real checks
        // would pass. The slot plan the first success caches travels
        // into that locked pass, so it isn't judged as a first
        // preflight twice. The common refusals — a dirty slot, a draft
        // nobody may clear — therefore cost nobody their span.
        let prepare_attempt =
            || -> Result<bool> {
                let Some(options) = replace.filter(|_| severing) else {
                    return Ok(true);
                };
                let waiting = self
                    .replace_waiting(&record, brief_id.as_deref())
                    .map_err(|e| {
                        fail(format!(
                            "{name}'s queue is unreadable ({e}); nothing was exited"
                        ))
                    })?;
                // The slot first, while a refusal still leaves the span
                // where it stands, and purely: this pass holds no
                // lifecycle lock and has prepared nothing, so it mustn't
                // finish a recycle it might still refuse over a screen.
                let own_recycle_journal = preflight_slot(true)?;
                let dead = self.revive_liveness(&record) == ProcessLiveness::Dead;
                let (mut draft, mut pane_unreadable, mut screen_refusal) = (false, false, false);
                if !dead {
                    match self.client.read(&pane, "visible", Some(200)) {
                        Err(_) => pane_unreadable = true,
                        Ok(screen) => {
                            draft = crate::agent_watch::editor_draft(&record.harness, &screen)
                                .1
                                .is_some();
                            let mut thrown = Vec::new();
                            screen_refusal = check_queued_ui_input(
                                name,
                                &record.harness,
                                &screen,
                                discard_queued_input,
                                &mut thrown,
                            )
                            .is_err()
                                || check_background_panel(
                                    name,
                                    &record.harness,
                                    &screen,
                                    stop_background,
                                    &mut thrown,
                                )
                                .is_err();
                        }
                    }
                }
                match judge_exit(ExitFacts {
                    queue_unreadable: false,
                    pane_unreadable,
                    waiting: waiting.len(),
                    pending: Some(options.pending),
                    draft,
                    may_clear_draft: interrupted_this_run,
                    own_recycle_journal,
                    slot_or_screen_refusal: screen_refusal,
                }) {
                    ExitJudgement::WaitAgain => Ok(false),
                    ExitJudgement::Refuse => {
                        Err(if !waiting.is_empty() {
                            self.pending_refusal(name, &waiting)
                        } else {
                            fail(format!(
                        "'{name}' can't exit yet ({}); nothing was exited and no reports moved",
                        if pane_unreadable { "its pane is unreadable" }
                        else if draft { "it has an unsubmitted composer draft" }
                        else { "its screen shows queued input or background items" }
                    ))
                        })
                    }
                    ExitJudgement::Prepare | ExitJudgement::LockedPassWillSettle => {
                        let preparation = self.prepare_departure(
                            name,
                            &record.token,
                            unix_seconds(),
                            Some(&journal_path),
                            pending_revive.as_ref().map(|_| name),
                        )?;
                        // One account across every attempt: a re-wait
                        // prepares again under a new nonce, and the
                        // reports the earlier attempts moved stay in
                        // what a timeout names.
                        let mut standing = departure.borrow_mut();
                        match standing.as_mut() {
                            Some(attempt) => attempt.absorb_attempt(preparation)?,
                            None => {
                                *standing = Some(DepartureAttempt::from_preparation(
                                    name,
                                    preparation,
                                    Some(journal_path.clone()),
                                )?);
                            }
                        }
                        Ok(true)
                    }
                }
            };
        let preparation = ExitPreparation {
            before_lock: &prepare_attempt,
            locked_proof_failed: &|| {
                // Under the departing lifecycle lock, as a cancel does.
                // The attempt's moved reports stay recorded for the
                // timeout, and the next attempt prepares afresh.
                if let Some(attempt) = departure.borrow().as_ref() {
                    self.remove_own_departure_under_lifecycle(&attempt.nonce)?;
                }
                Ok(())
            },
            final_proof: &|| {
                if let Some(attempt) = departure.borrow().as_ref() {
                    if !self.departure_stands(&attempt.nonce, &attempt.token)? {
                        return Err(fail(format!(
                            "the departure marker for {name} was cancelled during preparation; \
                             nothing was exited, and a rerun prepares again ({})",
                            attempt.moved_words()
                        )));
                    }
                }
                Ok(())
            },
            timeout_note: &|| {
                departure
                    .borrow()
                    .as_ref()
                    .map(|attempt| attempt.moved_words())
                    .unwrap_or_else(|| "no reports moved".to_owned())
            },
        };
        // The separate teaching a legacy brief needs, and the gap
        // a delivered one leaves. `finish_revive` fills the same
        // facts in when a pending revive journal owns the queue.
        let mut separate_orientation: Option<String> = None;
        let mut orientation_gap: Option<String> = None;
        let taught_name = replace
            .and_then(|options| options.new_name.clone())
            .unwrap_or_else(|| name.to_owned());
        // A handoff-phase journal never takes the exit path,
        // whatever the marker says: the fresh harness already
        // launched, and a crash that cleared the marker before
        // the journal went mustn't let a rerun exit the live lane
        // it was kept to teach.
        if !handoff_pending && !record.extra.contains_key("harness_switch") {
            let mut notes = ExitNotes {
                discarded_queued_input: Vec::new(),
                stopped_background_items: Some(Vec::new()),
            };
            write("planned", &notes)?;
            if self.revive_liveness(&record) != ProcessLiveness::Dead {
                // A refusal before anything is typed (busy, queued UI
                // input, a composer draft, background items) changes
                // nothing, so the planned journal doesn't fence bare
                // revive and plain restart after it (#3090). Once the
                // exit is journalled at `exiting`, the journal stays.
                let typing = std::cell::Cell::new(false);
                let exited = self.exit_to_shell_stopping(
                    &record,
                    when_idle,
                    wait_idle,
                    stop_background,
                    discard_queued_input,
                    interrupted_this_run,
                    &mut notes,
                    &apply_pending,
                    &|n| {
                        // The slot is judged here, under the lifecycle
                        // lock at the final idle-and-empty-queue proof,
                        // with the screen, draft and panel checks
                        // already passed. Nothing is typed yet, so a
                        // dirty tree refuses with the session still
                        // running, though a forced lane has of course
                        // already lost its turn and its queue. This is
                        // the locked pass, so it's also the one that
                        // recovers this operation's own interrupted
                        // recycle, which the pure judgement before
                        // preparation only reported.
                        locked_slot()?;
                        typing.set(true);
                        write("exiting", n)
                    },
                    severing.then_some(&preparation),
                );
                if let Err(error) = exited {
                    if !typing.get() && prior.is_none() {
                        let _ = fs::remove_file(&journal_path);
                    }
                    if let Some(attempt) = departure.borrow().as_ref() {
                        if typing.get() {
                            // A refusal after `/exit` — a background or
                            // local-work dialog, a shell that never proves
                            // bare — keeps the marker for the rerun the
                            // standing journal already forces, with the
                            // moved reports named.
                            return Err(fail(format!("{error}; {}", attempt.moved_words())));
                        }
                        // A clean refusal before anything was typed
                        // removes only its own nonce, which doesn't
                        // un-move a single report, so the error says
                        // what preparation already did.
                        if let Ok(_lock) = self.lock(name) {
                            let _ = self.remove_own_departure_under_lifecycle(&attempt.nonce);
                        }
                        return Err(super::with_departure_note(error, attempt.note()));
                    }
                    return Err(error);
                }
                write("exited", &notes)?;
                exit_notes = Some(json!({
                    "discarded_queued_input": notes.discarded_queued_input,
                    "stopped_background_items": notes.stopped_background_items,
                }));
            } else if replace.is_some() {
                // Already dead when the replace arrived, so there's no
                // pane to prove idle. Its queue still gets the caller's
                // policy, arrivals since the first check included, and
                // the slot still gets its preflight before the recycle.
                // A switch doesn't come here: it keeps the queue whole.
                let judged = (|| -> Result<()> {
                    let waiting = self.replace_waiting(&record, brief_id.as_deref())?;
                    apply_pending(&waiting)?;
                    let waiting = self.replace_waiting(&record, brief_id.as_deref())?;
                    if !waiting.is_empty() {
                        return Err(fail(format!(
                            "{name}'s harness is dead, so it can't drain the {} \
                             prompt(s) still queued for its old task; pass \
                             --cancel-pending to set them aside untyped",
                            waiting.len()
                        )));
                    }
                    // Purely, for the same reason the exit loop's
                    // judgement is pure: nothing is prepared yet and
                    // no lifecycle lock stands, so an interrupted
                    // recycle of this operation's own is reported
                    // here and settled under the lock below.
                    let _ = preflight_slot(true)?;
                    Ok(())
                })();
                if let Err(error) = judged {
                    if prior.is_none() {
                        let _ = fs::remove_file(&journal_path);
                    }
                    return Err(error);
                }
                // A harness that's already dead prepares after its queue
                // policy and slot preflight, in its own branch. One that
                // died during the wait took the loop above instead.
                if severing && departure.borrow().is_none() {
                    let preparation = self.prepare_departure(
                        name,
                        &record.token,
                        unix_seconds(),
                        Some(&journal_path),
                        pending_revive.as_ref().map(|_| name),
                    )?;
                    *departure.borrow_mut() = Some(DepartureAttempt::from_preparation(
                        name,
                        preparation,
                        Some(journal_path.clone()),
                    )?);
                }
                // The locked pass, after preparation: this is where
                // an interrupted recycle of this operation's own
                // recovers, under the lifecycle lock the exit loop's
                // final proof holds for a live harness. A refusal
                // here is a clean one before anything was typed, so
                // it removes only this attempt's nonce and names the
                // reports preparation already moved.
                {
                    let _lifecycle = self.lock(name)?;
                    if let Err(error) = locked_slot() {
                        if prior.is_none() {
                            let _ = fs::remove_file(&journal_path);
                        }
                        if let Some(attempt) = departure.borrow().as_ref() {
                            let _ = self.remove_own_departure_under_lifecycle(&attempt.nonce);
                            return Err(super::with_departure_note(error, attempt.note()));
                        }
                        return Err(error);
                    }
                }
                write("exited", &notes)?;
                exit_notes = Some(json!({
                    "discarded_queued_input": notes.discarded_queued_input,
                    "stopped_background_items": notes.stopped_background_items,
                }));
            } else {
                // A dead switch got no locked pass at all, which left it
                // the one fresh path that never rechecked a stranger, a
                // departure, or a debt after its claim.
                let _lifecycle = self.lock_exact(name)?;
                if let Err(error) = locked_slot() {
                    if prior.is_none() {
                        let _ = fs::remove_file(&journal_path);
                    }
                    return Err(error);
                }
            }
            if let Some(id) = if record.anchors_with_harness_identity() {
                record.harness_anchor().cloned()
            } else {
                record.custom_process_identity.clone()
            } {
                self.await_harness_gone(name, &id)?;
            }
            // The slot recycles before the brief queues, with the
            // old harness gone and before the revive.
            if let Some(options) = replace {
                if !options.keep_checkout && record.slot.is_some() && recycled.is_none() {
                    let plan = slot_plan.borrow().clone();
                    let (done, _) =
                        self.recycle_slot(&record, options, false, plan.as_ref(), false, false)?;
                    // Durable before anything else can crash: a rerun
                    // must never recycle the new row again, and a
                    // journal this run can't update stops it here
                    // rather than letting it launch on a marker that
                    // only exists in memory.
                    let recorded = done.clone();
                    Self::record_in_replace_journal(
                        &journal_path,
                        "the finished recycle",
                        |doc| doc["replace"]["recycled"] = recorded,
                    )?;
                    recycled = Some(done);
                }
            }
            if let (Some(prompt), Some(id)) = (&first_prompt, &brief_id) {
                // Arrivals during the exit are set aside under the
                // lifecycle lock, and the brief queues as a barrier
                // in the same hold. The barrier is what orders the
                // relaunch itself: a chat request or urgent send
                // queued once the lock drops waits behind the prompt
                // that teaches the fresh conversation, instead of
                // reaching it first.
                let (_lock, _) = self.delivery_lock(
                    name,
                    DrainOptions::of_kind(agent::SendKind::Brief),
                    Some(id),
                    false,
                )?;
                let queue = self.queue(name)?;
                let teaching = orientation_message_id(&fresh);
                let mut arrivals = Vec::new();
                for waiting in agent::queued_prompts(&queue)? {
                    if waiting != *id && waiting != teaching {
                        let _ = agent::cancel_holding_delivery(
                            &queue,
                            &waiting,
                            "queued while a replace was ending the old session",
                        );
                        arrivals.push(waiting);
                    }
                }
                arrivals_cancelled = arrivals;
                let (orientation, gap) =
                    self.ensure_replace_brief(&record, &queue, &fresh, prompt, id, &taught_name)?;
                separate_orientation = orientation;
                orientation_gap = gap;
                drop(_lock);
                let arrivals = arrivals_cancelled.clone();
                if !arrivals.is_empty() {
                    // Recorded, never silent: these arrived while the
                    // old session was ending, after the last queue
                    // proof, and the brief's queueing set them aside
                    // by name.
                    Self::record_in_replace_journal(
                        &journal_path,
                        "the arrivals it cancelled",
                        |doc| doc["replace"]["arrivals_cancelled"] = json!(arrivals),
                    )?;
                }
            }
            // This operation's own restart journal stands over the
            // lane, with its departure marker beside it when the
            // replace severs, so the owner writes the target it
            // judged.
            self.save_as_owner(&target)?;
        } else if !handoff_pending && !revive_pending {
            // A rerun whose crash fell between the exit and the
            // queue, or between the queue and the revive. A standing
            // brief takes its barrier in place, by phase and text,
            // where the old code ignored a queue-only result
            // entirely and carried a settled item in behind nothing.
            // Nothing new queues here, though: this queue is still
            // bound to the old session, so an absent brief and a
            // legacy teaching both belong in the new queue, which
            // `finish_revive` owns under the revive journal.
            if let (Some(prompt), Some(id)) = (&first_prompt, &brief_id) {
                let queue = self.queue(name)?;
                if let Some(item) = standing_queue_item(&queue, id)? {
                    Self::judge_standing_brief(&item, id, prompt)?;
                    stamp_queue_barrier(&queue, id, u32::from(!brief_carries_orientation(prompt)))?;
                }
            }
        }
        // The reruns need opposite answers rather than one sentence. A
        // handoff journal stands after the new token minted, so its
        // rerun clears the old token's markers or finds them gone and
        // prepares nobody, whether the lane still runs, died since,
        // or died and then crashed inside the revive this rerun
        // itself started: that revive ran plain, with the departure
        // already settled, and preparing one now would move the new
        // lane's reports on the rerun where the run that didn't crash
        // moved none, then re-prepare under the resume round and patch
        // a fresh nonce into this journal alone. A pending revive from
        // an earlier phase keeps its departure instead: its phase is
        // certain only under the revive's locks, so the loop decides
        // resume there, and clearing the marker here would let a
        // delegate report land under the old generation before the
        // loop ever checked the nonce. There the attempt is restored
        // from the journal, or prepared when a crash fell before any
        // marker stood.
        let revive_departure = if !severing {
            None
        } else if handoff_pending {
            // The whole token set the new generation replaced, from
            // the journal's own old record where it stands: a severed
            // candidate kept no former tokens to read them from, and
            // a marker for an older token is stranded either way.
            let old_token = prior
                .as_ref()
                .and_then(|doc| doc["replace"]["departure"]["old_token"].as_str())
                .unwrap_or(&record.token)
                .to_owned();
            let mut tokens = BTreeSet::from([old_token]);
            if let Some(old) = prior.as_ref().and_then(|doc| {
                serde_json::from_value::<AgentRecord>(doc["old_record"].clone()).ok()
            }) {
                tokens.insert(old.token.clone());
                tokens.extend(old.former_tokens());
            }
            let _lifecycle = self.lock(name)?;
            let _cap = self.cap_leaf_lock()?;
            super::coordination::clear_departures_for_tokens(&self.registry, &tokens)?;
            None
        } else {
            if departure.borrow().is_none() {
                let recorded = prior.as_ref().and_then(|doc| {
                    DepartureAttempt::from_journal(
                        name,
                        &doc["replace"]["departure"],
                        Some(journal_path.clone()),
                    )
                });
                match recorded {
                    Some(attempt) if self.departure_stands(&attempt.nonce, &attempt.token)? => {
                        *departure.borrow_mut() = Some(attempt);
                    }
                    _ => {
                        // No active record mid-publication and a published
                        // candidate both prepare nobody; the revive entry
                        // proves that under its locks, and preparing a
                        // lane with no live record would refuse here.
                        let active = self.read_record(name).ok();
                        let journal = journals(&self.registry)?
                            .into_iter()
                            .find(|j| j.name == name);
                        let shape = journal.as_ref().map(|j| match &active {
                            Some(r) if r.token == j.old_token => JournalActive::OldRecord,
                            Some(_) => JournalActive::Published,
                            None => JournalActive::NoRecord,
                        });
                        if rerun_departure(prior.as_ref().and_then(|d| d["phase"].as_str()), shape)
                            != RerunDeparture::PrepareNobody
                            && active.is_some()
                        {
                            let preparation = self.prepare_departure(
                                name,
                                &record.token,
                                unix_seconds(),
                                Some(&journal_path),
                                journal.as_ref().map(|_| name),
                            )?;
                            *departure.borrow_mut() = Some(DepartureAttempt::from_preparation(
                                name,
                                preparation,
                                Some(journal_path.clone()),
                            )?);
                        }
                    }
                }
            }
            departure.borrow().as_ref().map(|attempt| {
                std::cell::RefCell::new(DepartureAttempt {
                    name: attempt.name.clone(),
                    nonce: attempt.nonce.clone(),
                    token: attempt.token.clone(),
                    restart_journal: attempt.restart_journal.clone(),
                    moved: attempt.moved.clone(),
                    warnings: attempt.warnings.clone(),
                    unreadable: attempt.unreadable.clone(),
                })
            })
        };
        // A lane that died after its handoff journal was kept
        // comes back through this rerun. It used to assume the
        // harness still ran, so the journal fenced bare revive,
        // restart and restore while the one verb that could touch
        // it only drained a dead pane and kept the journal. A
        // pending revive journal beside it finishes here too, as
        // it does in the earlier phases. The revive follows
        // ordinary revive rules, so a pane that's gone lands in a
        // fresh tab rather than failing the switch's reuse promise
        // about a launch that already happened.
        let handoff_revive = handoff_pending
            && (revive_pending || self.revive_liveness(&record) == ProcessLiveness::Dead);
        if handoff_pending {
            // The journal takes its handoff form at this record's
            // token before anything revives the lane, rather than
            // only after a revive returns. A crash between the
            // original revive and that later move — the designed
            // "landed in another pane" error returns before it
            // too — leaves the only copy in `exited` under the
            // original token, and `handoff_pending` reads it as a
            // handoff only while no revive stands. A dead lane's
            // rerun then started a revive beside that copy, and a
            // crash inside it erased both facts at once: the
            // standing revive flipped `handoff_pending` off, and
            // the claim's ownership proof wants `handoff` at the
            // revive's old token, which neither the phase nor the
            // path satisfied, so the lane wedged with no verb at
            // `ready`. Moving the journal here carries the
            // ownership and the departure decision together. The
            // claim already proved this journal the lane's own
            // under its locks and refused every stranger reserving
            // its names, so a handoff standing away from a pending
            // revive still refuses there and never reaches this
            // move; a journal already in handoff form isn't
            // rewritten.
            journal_path = self.move_switch_journal_to_handoff(&journal_path, &record.token)?;
        }
        if handoff_pending && !handoff_revive {
            // The harness already runs in the pane; only the slot
            // rebind or handoff is owed, so nothing is revived again.
        } else if journals(&self.registry)?.iter().any(|j| j.name == name) {
            // Our own revive journal: revive_with_mode resumes it.
        } else if require_reuse && !handoff_revive {
            let (plan, _) = self.preflight_revive(&target, startup_timeout, None)?;
            if plan.options.reuse_pane.as_deref() != Some(&pane) {
                return Err(fail(
                    "the recorded pane did not prove reusable; the switch journal and shell remain",
                ));
            }
        }
        let mut result = if handoff_pending && !handoff_revive {
            json!({"name": name, "action": if replace.is_some() {
                "replace-handoff-retried"
            } else { "harness-switch-handoff-retried" }})
        } else {
            self.revive_with_mode_departure(
                name,
                false,
                Some(&record.token),
                startup_timeout,
                false,
                false,
                None,
                true,
                Some(&journal_path),
                revive_departure.as_ref(),
            )?
        };
        let new = self.load(name)?;
        if severing && new.token != record.token {
            // Success means the new token is minted, owed rename or
            // brief notwithstanding, since an owed rename is journal
            // work that isn't done and the marker protects nothing once
            // the new generation stands. Every token that generation
            // replaced clears, under the lane's lifecycle lock and the
            // cap leaf as a cancel does; the debt amendment already
            // cleared them in the ordinary case, and this is what
            // covers a debt that couldn't amend.
            let _lifecycle = self.lock(name)?;
            let _cap = self.cap_leaf_lock()?;
            super::coordination::clear_departures_for_tokens(
                &self.registry,
                &std::iter::once(record.token.clone())
                    .chain(record.former_tokens())
                    .collect(),
            )?;
            if let Some(attempt) = revive_departure.as_ref() {
                result["departure"] = json!({"moved": attempt.borrow().moved_document(),
                    "warnings": attempt.borrow().warnings,
                    "unreadable": attempt.borrow().unreadable});
            }
        }
        if require_reuse && !handoff_revive && new.pane_id.as_deref() != Some(&pane) {
            return Err(fail(
                "switch revive landed in another pane; journal remains",
            ));
        }
        {
            // The revive minted a new token, so move the journal under
            // it before any owed work starts. A crash during the
            // rebind or handoff then leaves the same reachable rerun a
            // returned error does, and success deletes it below. A
            // journal this call just wrote that won't read back is an
            // error, never a rerun printed over nothing, and a
            // journal already at the new token still takes the
            // `handoff` phase, which the old path comparison skipped.
            journal_path = self.move_switch_journal_to_handoff(&journal_path, &new.token)?;
        }
        if let Some(tab) = &new.tab_id {
            let _ = self.client.rename_tab(tab, name);
        }
        let mut notes = Vec::new();
        if new.slot.is_some() {
            // This operation's handoff journal still reserves the
            // name, so the public command would refuse the very
            // rebind the journal owes.
            if let Err(e) = self.rebind_slot_as_owner(name) {
                notes.push(format!("slot rebind owed: {e}"));
            }
        }
        if handoff_pending {
            // The rerun a kept journal asks for, doing the queue
            // work that journal was kept for. It used to build a
            // bare result with no orientation and no queue fields,
            // so the checks below found nothing to judge and a
            // cancelled or failed barrier let the notice deliver
            // and the journal go over an untaught conversation.
            // Now the teaching and the brief are ensured as
            // barriers — a brief a watcher already delivered keeps
            // its phase, which is also what clears a recorded
            // `brief_owed` on its own — and a replace drains once
            // before anything is judged. A switch needs no drain
            // here, because its handoff send below makes one.
            let queue = self.queue(name)?;
            if let (Some(prompt), Some(id)) = (&first_prompt, &brief_id) {
                let (orientation, gap) =
                    self.ensure_replace_brief(&new, &queue, &fresh, prompt, id, &taught_name)?;
                separate_orientation = orientation;
                orientation_gap = gap;
                if !new.paused {
                    if let Err(error) = self.drain(
                        name,
                        DrainOptions {
                            ready_timeout: Duration::from_secs(60),
                            deliver_while_working: true,
                            // A drain types what's queued and stamps nothing.
                            ..DrainOptions::of_kind(agent::SendKind::Ordinary)
                        },
                    ) {
                        result["queued_drain_error"] = json!(error.to_string());
                    }
                }
            } else {
                separate_orientation =
                    Some(self.queue_orientation_barrier(&new, &queue, &fresh, name)?);
            }
        }
        // One inspection covers the settled filings this handoff
        // made. A pending, held or in-flight item still keeps the journal,
        // because a drain can land it and inspection isn't a word
        // about work nobody has answered yet.
        let inspected =
            orientation_inspected || replace.is_some_and(|options| options.brief_inspected);
        let mut cleared = Vec::new();
        if replace.is_some() {
            // Both described the old task, so neither may steer the new
            // one. Clearing twice is harmless, which is what makes the
            // owed-handoff rerun simple.
            match crate::progress_metric::clear(&self.registry, name) {
                Ok(true) => cleared.push("progress metric"),
                Ok(false) => {}
                Err(error) => notes.push(format!("progress metric clearing owed: {error}")),
            }
            if crate::landing_queue::drop_hold(
                &crate::landing_queue::path(&self.registry),
                name,
                unix_seconds(),
            )
            .map(|(found, _)| found)
            .unwrap_or(false)
            {
                cleared.push("landing hold");
            }
        } else {
            let brief = format!(
                "[agentctl harness switch] You are {name}, now running {} in the same pane. Your previous {} conversation{} did not carry over; name, queue, slot and chat bindings did. Background shells, monitors, crons and goals from before are gone, so re-arm what the work needs.",
                new.harness,
                from,
                from_session
                    .as_deref()
                    .map(|s| format!(" ({s})"))
                    .unwrap_or_default()
            );
            let notice_id = format!("harness-switch-{}", &fresh[..8.min(fresh.len())]);
            if let Err(e) = self.send_identified(
                name,
                &brief,
                DrainOptions {
                    ready_timeout: Duration::from_secs(60),
                    ..DrainOptions::of_kind(agent::SendKind::Brief)
                },
                Some(&notice_id),
                None,
            ) {
                // A notice pending behind the teaching's barrier is
                // queued, and saying otherwise invites a duplicate.
                // The queue itself decides which words are true.
                let state = self
                    .queue(name)
                    .ok()
                    .and_then(|queue| agent::receipt(&queue, &notice_id).ok())
                    .map(|(receipt, _)| receipt);
                let note = match state.as_ref().and_then(|r| r["state"].as_str()) {
                    Some("pending" | "held" | "inflight") => Some(format!(
                        "the handoff notice ({notice_id}) is queued and {} ({}); it \
                         drains after the teaching, and may sit behind the carried \
                         queue: {e}",
                        state.as_ref().unwrap()["state"]
                            .as_str()
                            .unwrap_or_default(),
                        state.as_ref().unwrap()["reason"]
                            .as_str()
                            .unwrap_or("the pane wouldn't take it yet"),
                    )),
                    // A delivered notice owes nothing, whatever the
                    // duplicate send said, and a settled one is part
                    // of what the operator inspected.
                    Some("delivered") => None,
                    Some("failed" | "cancelled") if inspected => None,
                    Some("unknown") | None => Some(format!("handoff notice not queued: {e}")),
                    Some(other) => Some(format!(
                        "the handoff notice ({notice_id}) is {other}: {e}; inspect \
                         the pane and rerun that switch with --orientation-inspected \
                         to close this journal"
                    )),
                };
                notes.extend(note);
            }
        }
        // The teaching and the brief are judged from the queue
        // itself, after every drain this run made. Result fields
        // can't decide it: a handoff rerun hasn't got the revive's
        // fields at all, a crash between the journal moving to
        // `handoff` and `brief_owed` being recorded left absent
        // fields reading as clean, and a brief a watcher delivered
        // hours ago still needed `--brief-inspected` while the
        // journal's old note stood. An undelivered teaching keeps
        // the journal, because success here used to delete the
        // only record that a fresh conversation hadn't been taught.
        if orientation_gap.is_none() {
            orientation_gap = result["orientation_gap"].as_str().map(str::to_owned);
        }
        if result["orientation"]["message_id"].as_str().is_none() {
            if let Some(id) = &separate_orientation {
                result["orientation"] = json!({"message_id": id});
            }
        }
        let queue = self.queue(name)?;
        if result["orientation"]["message_id"].as_str().is_some() {
            rejudge_orientation(&mut result["orientation"], &queue, new.paused);
            let orientation = result["orientation"].clone();
            if orientation["delivered"] != true {
                let id = orientation["message_id"].as_str().unwrap_or_default();
                let state = orientation["state"].as_str().unwrap_or("unknown");
                let settled = matches!(state, "failed" | "cancelled" | "unknown");
                if inspected && settled {
                    // The operator's word, kept in the result so a
                    // closed journal doesn't read as a taught lane.
                    result["orientation"]["inspected"] = json!(true);
                } else {
                    notes.push(format!(
                        "the fresh conversation's orientation ({}) is {}, not \
                         delivered ({}); {}{}",
                        id,
                        state,
                        orientation["reason"]
                            .as_str()
                            .or(orientation["detail"].as_str())
                            .unwrap_or("the pane wouldn't take it yet"),
                        if barrier_holds(&queue, id) {
                            "nothing behind its barrier types first"
                        } else {
                            "its barrier no longer holds the queue, so work behind it can type"
                        },
                        if settled && replace.is_some() {
                            "; inspect the pane and rerun that replace with the \
                             same brief and --brief-inspected, which covers the \
                             teaching and the brief, to close this journal"
                        } else if settled {
                            "; inspect the pane and rerun that switch with \
                             --orientation-inspected to close this journal"
                        } else {
                            ", and this journal stands until a rerun finds the \
                             teaching delivered, since cancelling or releasing \
                             it keeps the journal owed"
                        },
                    ));
                }
            }
        }
        if let Some(id) = &brief_id {
            let standing = standing_queue_item(&queue, id)?;
            let receipt = agent::receipt(&queue, id).ok().map(|(receipt, _)| receipt);
            match standing.as_ref().map(|(state, _)| *state) {
                Some(agent::QueueMessageState::Processed) => {}
                Some(agent::QueueMessageState::Pending | agent::QueueMessageState::Inflight) => {
                    notes.push(format!(
                        "the brief ({id}) wasn't carried and delivered cleanly ({}); \
                         it stands {} in the queue behind its barrier, and nothing \
                         behind it types first",
                        result["archived_prompts_error"]
                            .as_str()
                            .or(result["queued_drain_error"].as_str())
                            .or_else(|| receipt.as_ref().and_then(|r| r["reason"].as_str()))
                            .unwrap_or("still pending"),
                        receipt
                            .as_ref()
                            .and_then(|r| r["state"].as_str())
                            .unwrap_or("pending"),
                    ));
                }
                Some(agent::QueueMessageState::Failed) if !inspected => {
                    notes.push(format!(
                        "the brief ({id}) is still owed: it's filed failed ({}), so \
                         it may have crossed the submission boundary, and {}; inspect \
                         the pane and rerun with --brief-inspected",
                        receipt
                            .as_ref()
                            .and_then(|r| r["reason"].as_str())
                            .unwrap_or("no reason recorded"),
                        if barrier_holds(&queue, id) {
                            "its failed barrier keeps holding the queue"
                        } else {
                            "an operator already released its barrier, so the queue can type"
                        },
                    ));
                }
                Some(agent::QueueMessageState::Cancelled) if !inspected => {
                    notes.push(format!(
                        "the brief ({id}) is still owed: it was set aside untyped \
                         ({}), so the fresh conversation never got its task; inspect \
                         the pane and rerun with --brief-inspected",
                        receipt
                            .as_ref()
                            .and_then(|r| r["detail"].as_str())
                            .or_else(|| receipt.as_ref().and_then(|r| r["reason"].as_str()))
                            .unwrap_or("no reason recorded"),
                    ));
                }
                Some(_) => {}
                None if !inspected => {
                    notes.push(format!(
                        "the brief ({id}) is still owed: no queue holds it, so it may \
                         sit in the archive after a failed carry; inspect the pane \
                         and rerun with --brief-inspected"
                    ));
                }
                None => {}
            }
        }
        if !notes.is_empty() && replace.is_some() {
            notes.push(format!(
                "rerun `agentctl replace {name}` with the same brief to finish the owed work"
            ));
        } else if !notes.is_empty() {
            notes.push(format!(
                "rerun `agentctl restart {name} --switch-profile {} --expected-token {}` to finish the owed handoff",
                profile_name.as_deref().unwrap_or_default(),
                token_marker(&new.token)
            ));
        }
        // Some harnesses name their conversation only once a turn
        // runs: a real fresh Codex had no rollout at launch and one by
        // the handoff. Retry held capture before judging it absent.
        {
            // The post-brief precedent (#916, #2731): the lifecycle
            // and identity locks cover reload, capture, the
            // duplicate-owner guard and the save, so a peer's rollout
            // is never bound and no concurrent claim or record change
            // is lost under a stale copy.
            let _lifecycle = self.lock(name)?;
            let mut live = self.load(name)?;
            if live.native_session.is_none() && !live.extra.contains_key(NATIVE_SESSION_UNKNOWN) {
                if let Ok(_identity_lock) = self.identity_lock() {
                    let before = live.clone();
                    if let Some(warning) = capture_held_session(&mut live) {
                        eprintln!("agentctl: warning: {warning}");
                    }
                    if let Some(warning) = self.guard_duplicate_capture(&mut live, &before) {
                        eprintln!("agentctl: warning: {warning}");
                    }
                    if live.native_session.is_some()
                        || live.extra.contains_key(NATIVE_SESSION_UNKNOWN)
                    {
                        // The handoff journal still pins this name
                        // for the operation finishing it here.
                        self.save_as_owner(&live)?;
                    }
                }
            }
        }
        let mut effective = name.to_owned();
        let mut renamed = None;
        if let Some(new_name) = replace.and_then(|o| o.new_name.clone()) {
            if name == new_name {
                effective = new_name;
            } else if self.load(name).is_ok() {
                let bindings = replace
                    .map(|o| o.bindings)
                    .unwrap_or(RenameBindings::Refuse);
                // The replace journal reserves both names for this
                // move. No lock stands here — the capture block
                // above dropped its own — so the rename takes
                // binding, the sorted name locks and identity in
                // the one global order, carries the bindings this
                // replace chose, and still refuses a revive
                // journal or a departure, which this operation
                // doesn't own.
                match self.rename_with_bindings_for_replace(
                    name,
                    &new_name,
                    None,
                    bindings,
                    &[],
                    &journal_path,
                ) {
                    Ok(result) => {
                        renamed = Some(result);
                        effective = new_name;
                    }
                    Err(error) => notes.push(format!(
                        "rename to {new_name} owed: {error}; rerun `agentctl replace {name} \
                         --name {new_name}` with the same brief"
                    )),
                }
            } else {
                effective = new_name;
            }
        }
        if replace.is_some()
            && !notes.iter().any(|n| n.contains("rename to"))
            && !replace.is_some_and(|o| o.keep_bindings || o.bindings == RenameBindings::Move)
        {
            // Delete-and-new equivalence: revive keeps former tokens so
            // bindings and edges survive a revival, and a new task must
            // not inherit either. The rename runs first, while its
            // binding scan can still see them.
            let mut live = self.load(&effective)?;
            if live.extra.remove("former_tokens").is_some() {
                // `effective` may be the journal's new name rather
                // than the one it started under, and that journal
                // reserves both for this same operation.
                self.save_as_owner(&live)?;
                cleared.push("chat bindings and former tokens");
            }
        }
        let brief_delivered = brief_id.as_ref().is_some_and(|id| {
            self.queue(&effective).is_ok_and(|queue| {
                standing_queue_item(&queue, id).is_ok_and(|item| {
                    item.is_some_and(|(state, _)| state == agent::QueueMessageState::Processed)
                })
            })
        });
        if replace.is_some() && journal_path.exists() {
            if notes
                .iter()
                .any(|n| n.contains("still owed") || n.contains("wasn't carried"))
            {
                let owed = json!(notes);
                Self::record_in_replace_journal(&journal_path, "the brief it still owes", |doc| {
                    doc["replace"]["brief_owed"] = owed
                })?;
            } else if brief_delivered {
                // The queue cleared the debt, so the journal stops
                // claiming it even when other owed work keeps the
                // journal standing.
                Self::record_in_replace_journal(&journal_path, "the delivered brief", |doc| {
                    if let Some(replace) = doc["replace"].as_object_mut() {
                        replace.remove("brief_owed");
                    }
                })?;
            }
        }
        if notes.is_empty() {
            // The duplicates go first, then the marker, then this
            // run's journal, because each order the two halves used
            // alone manufactures a shape of its own. Removing only
            // this run's copy left the duplicate a crash during the
            // journal move had made, fencing a lane no rerun could
            // close, and a copy that won't go has to stop the sweep
            // while the handoff and the marker both still stand.
            // Clearing the marker as owner before `journal_path`
            // goes means a crash between the two reruns a handoff
            // journal that carries the facts itself and has nothing
            // left to clear, where removing it first could strand
            // the marker beside no journal at all, with no rerun
            // left to name. A failed unlink stays visible all the
            // same, rather than a clean result standing over a
            // journal that still fences the lane.
            let closed =
                match self.close_switch_journal_copies(&self.load(&effective)?, &journal_path) {
                    Ok(()) => {
                        let mut done = self.load(&effective)?;
                        done.extra.remove("harness_switch");
                        self.save_as_owner(&done)?;
                        match fs::remove_file(&journal_path) {
                            Ok(()) => Ok(()),
                            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                            Err(error) => Err(error),
                        }
                    }
                    Err(error) => Err(error),
                };
            match closed {
                Ok(()) => {}
                Err(error) => notes.push(format!(
                    "the handoff finished, but its journals couldn't all be removed \
                     ({error}); rerun {} to close them",
                    if replace.is_some() {
                        format!("`agentctl replace {effective}` with the same brief")
                    } else {
                        format!(
                            "`agentctl restart {effective} --switch-profile {} \
                             --expected-token {}`",
                            profile_name.as_deref().unwrap_or_default(),
                            token_marker(&self.load(&effective)?.token)
                        )
                    }
                )),
            }
        }
        let live = self.load(&effective)?;
        let mut warnings: Vec<String> = Vec::new();
        // An absent capture isn't a failed switch, but the next revive
        // of a sessionless record blocks by name. Say so now, while the
        // operator can still bind the session the pane is running.
        if live.native_session.is_none() {
            warnings.push(format!(
                "no native session was captured for {name}; its next revive will block until `agentctl bind-session {name} <id>` names the running conversation"
            ));
        }
        if replace.is_some() {
            warnings.extend(prefix_warning(&effective, &live.harness));
            let delivered = brief_delivered;
            if let Some(gap) = &orientation_gap {
                warnings.push(gap.clone());
                result["orientation_gap"] = json!(gap);
            }
            result["action"] = json!("replaced");
            result["replace"] = json!({
                "from": from, "from_session": from_session,
                "harness": live.harness, "profile": profile_name,
                "session": live.effective_native_session().map(|n| n.value),
                "brief_message_id": brief_id,
                "brief_delivered": delivered,
                "orientation_gap": orientation_gap,
                "handoff": replace.is_some_and(|o| o.handoff.is_some()),
                "pending_cancelled": *cancelled.borrow(),
                "arrivals_cancelled": arrivals_cancelled,
                "forced": *forced.borrow(),
                "exit": exit_notes,
                "renamed": renamed,
                "recycled": recycled,
                "cleared": cleared,
                "purpose": live.purpose(),
                "previous_pane_id": pane,
                "same_pane": live.pane_id.as_deref() == Some(&pane),
                "presentation": if live.pane_id.as_deref() == Some(&pane) {
                    "the same pane and tab"
                } else {
                    "a fresh tab, because the launch carries profile environment a reused shell cannot receive; the old pane is closed"
                },
            });
        }
        if !warnings.is_empty() {
            result["warnings"] = json!(warnings);
        }
        result["name"] = json!(effective);
        result["harness_switch"] = switch;
        result["pane_id"] = json!(live.pane_id.clone().unwrap_or_else(|| pane.clone()));
        result["notes"] = json!(notes);
        Ok(result)
    }

    /// Restart one live agent in its own pane (R1 restart-when-idle): wait
    /// for an idle turn with nothing queued, exit the harness gracefully,
    /// then revive in the same pane with the recorded session. Refuses with
    /// no state changed when the session is unknown or contradicts the
    /// running argv, when queued input is in flight, when Muse's
    /// panel lists background items, or when Claude's background-task
    /// exit dialog appears.
    pub fn restart(
        &self,
        agent_name: &str,
        when_idle: bool,
        wait_timeout: Duration,
        startup_timeout: Duration,
    ) -> Result<Value> {
        self.restart_stopping(
            agent_name,
            when_idle,
            wait_timeout,
            startup_timeout,
            false,
            false,
            false,
        )
    }

    /// [`Self::restart`], optionally stopping the background items
    /// Muse's panel lists and accepting Claude's exit-dialog
    /// stop-tasks choice, for operator-confirmed stale tasks (lesson 18,
    /// #2838 agentctl-model-failure-idle),
    /// and optionally relaunching from the profile's current definition
    /// instead of the recorded launch (#1023 agentctl-restart-profile-refresh).
    #[allow(clippy::too_many_arguments)]
    pub fn restart_stopping(
        &self,
        agent_name: &str,
        when_idle: bool,
        wait_timeout: Duration,
        startup_timeout: Duration,
        stop_background_tasks: bool,
        refresh_profile: bool,
        discard_queued_input: bool,
    ) -> Result<Value> {
        // A rerun whose own relaunch left a revive journal (#2838):
        // every ordinary load refuses that journal, so the restart
        // journal at `exited` for the revive's old generation is what
        // proves this restart owns it. The old record comes from the
        // revive's stopped artifact, and the revive below resumes its
        // own journal; any other pending revive keeps the load's
        // refusal.
        let resuming_revive = journals(&self.registry)?
            .into_iter()
            .find(|journal| journal.name == agent_name)
            .filter(|journal| {
                fs::read(
                    self.registry
                        .join(".restarts")
                        .join(format!("{}.json", journal.old_token)),
                )
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|doc| {
                    doc["name"] == agent_name
                        && doc["phase"] == "exited"
                        && doc["old_token"].as_str() == Some(journal.old_token.as_str())
                        && !doc.get("harness_switch").is_some_and(Value::is_object)
                })
            });
        let mut record = match &resuming_revive {
            Some(journal) => {
                let (mut old, _) = stopped_artifact(&self.registry, journal)?;
                old.lifecycle = "running".to_owned();
                old
            }
            None => self.load(agent_name)?,
        };
        // Restart journal (R1 gap 2): planned -> exiting -> exited ->
        // removed on success, so an interrupted restart is visible and
        // resumable. `exiting` is written with the captured notes
        // before `/exit` is typed (#2838), so no interruption during
        // the exit can lose what it stopped; an older build knows only
        // `exited` and redoes a live `exiting` exit from its own
        // capture. Read before the debt settlement, which has to
        // know exactly which journal this run already owns, and
        // before the preflight, which a resumed restart whose own
        // relaunch left a revive journal must pass. This reader is
        // already narrow — the lane's own name and token, no switch
        // object, `exiting` or `exited` — and the exact bytes ride
        // into the settlement, which exempts the path only while
        // they still stand there. The amendment changes neither
        // name nor token, so the recorded phase still names this
        // lane after it.
        let journal_path = self
            .registry
            .join(".restarts")
            .join(format!("{}.json", record.token));
        let prior_bytes = fs::read(&journal_path).ok();
        let prior_journal = prior_bytes
            .as_ref()
            .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
            .filter(|doc| {
                doc["name"] == agent_name
                    && doc["old_token"].as_str() == Some(record.token.as_str())
                    && !doc.get("harness_switch").is_some_and(Value::is_object)
                    && matches!(doc["phase"].as_str(), Some("exiting" | "exited"))
            });
        let own_prior = prior_journal
            .as_ref()
            .and(prior_bytes)
            .and_then(|bytes| OwnRestartJournal::proved(&journal_path, agent_name, bytes));
        let prior_phase = prior_journal
            .as_ref()
            .and_then(|doc| doc["phase"].as_str().map(str::to_owned));
        // A debt an earlier revive left settles before anything exits,
        // and one that won't settle refuses here. Left standing, the
        // relaunch below would meet the shortcut after `/exit`,
        // settle the debt and launch nothing over a bare shell. The
        // record reloads afterwards, since the amendment may have
        // rejudged the edge this restart is about to plan from.
        if resuming_revive.is_none()
            && self.settle_debts_before_exit(agent_name, "the restart", own_prior.as_ref())?
        {
            record = self.load(agent_name)?;
        }
        if record.agentcloud.is_some() {
            return self.restart_cloud(agent_name);
        }
        let Some(pane) = record.pane_id.clone() else {
            return Err(fail(format!(
                "agent '{agent_name}' has no recorded pane to restart in"
            )));
        };
        if !matches!(
            record.harness.as_str(),
            "muse" | "claude" | "codex" | "agy" | "pi"
        ) {
            return Err(fail(format!(
                "restart supports Muse, Claude, Codex, agy, and Pi, not {:?}",
                record.harness
            )));
        }
        // Before the recorded session is read, the exit, and a
        // profile refresh that rebuilds the spec around one of the
        // ids (#1603 agentctl-orphaned-harness). A revive journal
        // this restart resumes was already launched, so its chosen
        // conversation stands, as in candidate checking.
        if resuming_revive.is_none() {
            refuse_session_disagreement(&record, "restart")?;
        }
        let recorded = record
            .effective_native_session()
            .map(|native| native.value)
            .or_else(|| record.session_value.clone())
            .or_else(|| record.resume.clone());
        let derived = self
            .client
            .foreground_session(&pane, &record.harness)
            .ok()
            .flatten();
        let session = match (recorded, derived) {
            (Some(a), Some(b)) if a != b => {
                return Err(fail(format!(
                    "running argv resumes {b:?}, which contradicts the recorded session {a:?}; refusing to restart"
                )));
            }
            (Some(a), _) => a,
            (None, Some(b)) => b,
            (None, None) => {
                return Err(fail(format!(
                    "no recorded or running session for '{agent_name}'; refusing to restart without one"
                )));
            }
        };
        // A sole goal pin or wrapper session (#2731) is no recorded
        // session above, but it still vetoes the running argv's
        // (#1603 agentctl-orphaned-harness), named by field below,
        // before any exit. A resumed journal and an explicit fresh
        // mark already chose their conversation.
        if resuming_revive.is_none() && fresh_revive(&record).is_none() {
            let differing = record.differing_session_selectors(&session);
            if !differing.is_empty() {
                return Err(fail(format!(
                    "running session {session:?} contradicts the recorded session for \
                     '{agent_name}' ({}); refusing to restart",
                    differing
                        .iter()
                        .map(|(field, value)| format!("{field} is {value:?}"))
                        .collect::<Vec<_>>()
                        .join(", ")
                )));
            }
        }
        // Preflight BEFORE exit (R1 gap 1): every refusal revive could
        // raise must surface while the harness is still running, so a
        // refused restart changes nothing. The launch plan checks
        // lifecycle/mode/backend/adapter/harness, the recorded cwd, and
        // profile/policy drift; a pending revive journal also refuses,
        // unless this restart's own journal is already at `exited`:
        // that revive is its interrupted relaunch, and the rerun
        // finishes it through the journal, report, and re-arm notice
        // instead of bypassing them (#2838).
        if prior_phase.as_deref() != Some("exited")
            && journals(&self.registry)?
                .iter()
                .any(|journal| journal.name == agent_name)
        {
            return Err(fail(format!(
                "agent '{agent_name}' has an interrupted revive; run `agentctl revive {agent_name}` to finish it before restarting"
            )));
        }
        // With --refresh-profile, preflight the launch the refreshed record asks for: the same
        // profile read that rewrites the record once the harness is out.
        // A resumed relaunch was already planned (and any profile
        // refresh applied) before its revive journal was written, so
        // neither is decided again here.
        let (profile_changes, planned) = if resuming_revive.is_some() {
            (None, None)
        } else if refresh_profile {
            let (refreshed, changed) = self.refreshed_from_profile(&record)?;
            let plan =
                self.revive_launch_plan(&refreshed, startup_timeout, Some(pane.clone()), None)?;
            (Some(changed), Some(plan.native.value))
        } else {
            let plan =
                self.revive_launch_plan(&record, startup_timeout, Some(pane.clone()), None)?;
            (None, Some(plan.native.value))
        };
        // The plan itself is a selector this restart must agree with
        // (#1603 agentctl-orphaned-harness): a running argv naming a
        // conversation no field records leaves discovery, or an
        // auto-fresh Muse, free to choose another one, and the
        // recorded selectors alone cannot veto it. Refuse while the
        // harness still runs. An explicit fresh mark already chose
        // its conversation, as a resumed journal did.
        if fresh_revive(&record).is_none() {
            if let Some(planned) = planned.as_deref().filter(|planned| *planned != session) {
                return Err(fail(format!(
                    "restart session {session:?} for '{agent_name}' is not the conversation \
                     revive would resume ({planned:?}); refusing to restart it on another \
                     one: record the running session with `agentctl bind-session \
                     {agent_name} {session}`, then restart again"
                )));
            }
        }
        // Agreeing is not enough: that pin, not a second discovery
        // after the idle wait, is what the revive below resumes.
        let planned = planned.filter(|_| fresh_revive(&record).is_none());
        let identity = if record.anchors_with_harness_identity() {
            record.harness_anchor().cloned()
        } else {
            record.custom_process_identity.clone()
        };
        let alive = identity
            .as_ref()
            .is_some_and(|id| self.client.process_liveness(id) == ProcessLiveness::Alive)
            || self
                .client
                .pane_info(&pane)
                .is_ok_and(|info| info.agent.as_deref() == Some(&record.harness));
        // `exited` means the harness is out. `exiting` with it gone
        // means the interruption landed during or just after the exit:
        // resume on the journalled notes either way. `exiting` with it
        // still alive means the exit never took, so the rerun exits
        // afresh and its own capture replaces the journalled one.
        let resumed = prior_phase.as_deref() == Some("exited")
            || (prior_phase.as_deref() == Some("exiting") && !alive);
        let recaptured = prior_phase.as_deref() == Some("exiting") && alive;
        let write_journal = |phase: &str, notes: &ExitNotes| -> Result<()> {
            agent::create_private_directory(
                &self.registry.join(".restarts"),
                "restart journal directory",
                false,
                false,
            )?;
            let root = pin_directory(&self.registry.join(".restarts"), agent_name)?;
            let doc = json!({
                "schema": "agentctl-restart/v1",
                "name": agent_name,
                "old_token": record.token,
                "session": session,
                "phase": phase,
                "discarded_queued_input": notes.discarded_queued_input,
                // Additive (#2838): an older build reads the journal's
                // phase and name and ignores this key.
                "stopped_background_items": notes.stopped_background_items.clone().unwrap_or_default(),
                "started_at": SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or_default(),
            });
            let content = document_bytes(&doc)?;
            atomic_replace_bytes(&root, &format!("{}.json", record.token), &content)
                .map_err(|error| *error.error)?;
            Ok(())
        };
        // A resumed restart reports what the interrupted exit recorded:
        // the panel is gone with the harness, so the journal is the
        // only list of what it stopped.
        let journalled = |key: &str| -> Vec<String> {
            prior_journal
                .as_ref()
                .and_then(|doc| doc[key].as_array())
                .map(|rows| {
                    rows.iter()
                        .filter_map(|row| row.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut notes = ExitNotes {
            discarded_queued_input: journalled("discarded_queued_input"),
            stopped_background_items: Some(journalled("stopped_background_items")),
        };
        if recaptured {
            // The panel in front of this exit is the one it stops,
            // under this rerun's own flags; the journal on disk keeps
            // the old list until the new capture replaces it at
            // `exiting`.
            notes = ExitNotes {
                discarded_queued_input: Vec::new(),
                stopped_background_items: Some(Vec::new()),
            };
        }
        // One fence for the claim, the before-exit recheck, and both
        // later writes. It reclassifies the file at this generation's
        // path every time, which is what stops the path exemption
        // from covering a switch journal that happens to sit there,
        // and a journal the strict reader can't pin to anyone — an
        // ordinary planned one for another name — still refuses,
        // since writing would land over somebody else's journal. A
        // departure refuses unconditionally, resumed restarts
        // included: keeping a live lane alive beside a marker would
        // relaunch a lane whose span already moved, and a marker
        // beside an exited journal can only come from an older build,
        // since a stop refuses a standing journal.
        let fence_journal = || -> Result<()> {
            let standing = match fs::read(&journal_path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(fail(error.to_string())),
            };
            let own = standing
                .as_ref()
                .and_then(|bytes| serde_json::from_slice::<Value>(bytes).ok())
                .is_some_and(|doc| {
                    doc["schema"] == "agentctl-restart/v1"
                        && doc["name"] == agent_name
                        && doc["old_token"].as_str() == Some(record.token.as_str())
                        && !doc.get("harness_switch").is_some_and(Value::is_object)
                });
            self.refuse_stranger_journals(
                "the restart",
                &[agent_name, record.name.as_str()],
                own.then_some(journal_path.as_path()),
                resuming_revive.as_ref().map(|_| agent_name),
                None,
            )
            .map_err(|error| {
                // The claim's sweep already ran, so a switch that
                // survives it names its own rerun here rather than
                // the generic one. A switch at this path isn't the
                // journal this restart owns, whatever generation
                // the filename names.
                self.named_switch_refusal(
                    error,
                    &record.name,
                    &record.token,
                    "a plain restart",
                    own.then_some(journal_path.as_path()),
                )
            })?;
            if standing.is_some() && !own {
                return Err(fail(
                    "a restart journal at this generation's path isn't this \
                     restart's ordinary journal; finish that operation first",
                ));
            }
            self.refuse_departure_pin("the restart", agent_name, &record.token)
        };
        // The claim, after the preflight and the liveness probe, so a
        // preflight refusal still changes nothing. The stale sweep
        // runs inside the lock and takes ordinary journals alone:
        // today's condition deleted switch and replace journals
        // outright, since those name `token` rather than `old_token`
        // and the comparison read as different every time. Sweeping
        // precedes the stranger check, because a resumed revive may
        // have no live record for the strict reader to judge staleness
        // against. An ordinary planned journal pins nobody by design,
        // so this claim isn't a reservation across the idle wait; the
        // before-exit hook under the exit's lock is where the fence
        // binds again.
        {
            let _lock = self.lock(agent_name)?;
            if resuming_revive.is_none() {
                let current = self.read_record(agent_name)?;
                if current.token != record.token || current.pane_id != record.pane_id {
                    return Err(fail(format!(
                        "'{agent_name}' was replaced since its restart was planned; \
                         nothing was exited"
                    )));
                }
            }
            if let Ok(entries) = fs::read_dir(self.registry.join(".restarts")) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path == journal_path {
                        continue;
                    }
                    let stale = fs::read(&path)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                        .is_some_and(|doc| {
                            doc["schema"] == "agentctl-restart/v1"
                                && !doc.get("harness_switch").is_some_and(Value::is_object)
                                && doc["name"] == agent_name
                                && doc["old_token"]
                                    .as_str()
                                    .is_some_and(|token| token != record.token)
                        });
                    if stale {
                        let _ = fs::remove_file(&path);
                    }
                }
            }
            fence_journal()?;
            if alive && !resumed && !recaptured {
                write_journal("planned", &notes)?;
            }
            if !alive && !resumed {
                // Already out, with nothing captured: journal it before
                // the relaunch anyway, so a relaunch that leaves a
                // revive journal is still this restart's to finish.
                write_journal("exited", &notes)?;
            }
        }
        if alive && !resumed {
            self.exit_to_shell_stopping(
                &record,
                when_idle,
                wait_timeout,
                stop_background_tasks,
                discard_queued_input,
                false,
                &mut notes,
                &|_| Ok(()),
                &|notes| {
                    // A debt that appeared during the idle wait
                    // refuses under the exit's lock, before the
                    // journal says `exiting` and before anything is
                    // typed; amending one takes binding first, so
                    // this lock is no place to settle it.
                    fence_journal()?;
                    if resuming_revive.is_none() {
                        self.refuse_standing_revive_debt(agent_name)?;
                    }
                    write_journal("exiting", notes)
                },
                None,
            )?;
            {
                let _lock = self.lock(agent_name)?;
                fence_journal()?;
                write_journal("exited", &notes)?;
            }
        }
        let stopped_background_items = notes.stopped_background_items.take().unwrap_or_default();
        // The pane shows its shell before a Muse runtime has ended, and revive refuses a pinned
        // process it still sees alive: wait for the harness to be provably gone (#1023).
        // A resumed revive journal already carries that proof, and its
        // candidate may be the process now in the pane.
        if (alive || resumed) && resuming_revive.is_none() {
            if let Some(identity) = identity.as_ref() {
                self.await_harness_gone(agent_name, identity)?;
            }
        }
        if resumed && prior_phase.as_deref() == Some("exiting") {
            // The harness is proved gone (#2838): promote before
            // relaunch, so a revive journal that relaunch leaves is
            // still this restart's to finish on a rerun.
            let _lock = self.lock(agent_name)?;
            fence_journal()?;
            write_journal(
                "exited",
                &ExitNotes {
                    discarded_queued_input: notes.discarded_queued_input.clone(),
                    stopped_background_items: Some(stopped_background_items.clone()),
                },
            )?;
        }
        let old_pid = identity.as_ref().map(|id| id.pid);
        // The harness is out from here on: a relaunch that fails says so and how to finish,
        // rather than leaving a bare shell behind a raw revive error (#1023).
        let relaunch = || -> Result<Value> {
            if profile_changes.is_some() {
                // This restart journalled `exited` before the
                // relaunch, so its own journal reserves the name
                // the refresh has to rewrite.
                self.refresh_profile_as(agent_name, Some(&journal_path))?;
            }
            let result = self.revive_with_mode(
                agent_name,
                false,
                Some(&record.token),
                startup_timeout,
                false,
                false,
                planned.as_deref(),
                false,
                Some(&journal_path),
            )?;
            if result["action"] == "revive-debt" {
                return Err(fail(
                    "a revive debt appeared during the exit and settled instead of \
                     launching; rerun the restart",
                ));
            }
            Ok(result)
        };
        let result = relaunch().map_err(|error| {
            fail(format!(
                "restart of '{agent_name}' exited its harness but could not relaunch it, so its pane holds a shell: {error}; once the cause is fixed, rerun `agentctl restart {agent_name}` with the same flags, rather than a bare revive: it resumes from the restart journal, so the report and re-arm notice still name what the exit stopped"
            ))
        })?;
        // Queued prompts survive the restart window (#1413): revive carried them into the
        // new generation with their own ids and drained them, so a restart replays nothing
        // under fresh ids. The report maps each carried id to itself.
        let replayed: Vec<Value> = result["queued_carried"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter_map(|row| {
                        let id = row["id"].as_str()?;
                        let lane = row["lane"].as_str()?;
                        Some(json!({"old_id": id, "new_id": id, "lane": lane}))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let drained = self.drain(
            agent_name,
            DrainOptions {
                ready_timeout: Duration::from_secs(60),
                deliver_while_working: true,
                // A drain types what's queued and stamps nothing.
                ..DrainOptions::of_kind(agent::SendKind::Ordinary)
            },
        );
        let drain_report = match &drained {
            Ok(queue) => json!({
                "delivered": queue.delivered,
                "pending": queue.pending,
                "outcome": format!("{:?}", queue.outcome),
            }),
            Err(error) => json!({"error": error.to_string()}),
        };
        // The journal goes below, once the re-arm notice has had its
        // drain and the teaching's actual state is known.
        let restart_journal = if resumed && prior_phase.as_deref() == Some("exiting") {
            "resumed-exiting"
        } else if resumed {
            "resumed-after-exit"
        } else if recaptured {
            "exiting-recaptured-completed"
        } else if alive {
            "planned-exited-completed"
        } else {
            "not-needed-harness-already-out"
        };
        let new_record = self.load(agent_name)?;
        let new_pane = new_record.pane_id.clone().unwrap_or_default();
        let renamed = self
            .client
            .rename_agent(&new_pane, agent_name)
            .map(|()| true)
            .unwrap_or(false);
        // Other registries can pin the same pane under another name (R1b);
        // re-pin each record that names this pane with the same proof.
        let mut peers = Vec::new();
        let config_path = self.registry.join("restore.json");
        if let Ok(bytes) = fs::read(&config_path) {
            if let Ok(config) = serde_json::from_slice::<crate::restore::RestoreConfig>(&bytes) {
                for entry in &config.also_registered {
                    let peer = Self::new(self.client, Path::new(&entry.registry));
                    if let Ok(peer) = peer {
                        if let Ok(peer_record) = peer.load(&entry.name) {
                            if peer_record.pane_id.as_deref() == Some(new_pane.as_str()) {
                                peer.auto_repin_resumed(&entry.name);
                                let repinned = peer
                                    .load(&entry.name)
                                    .map(|after| {
                                        let identity = if after.anchors_with_harness_identity() {
                                            after.harness_anchor().cloned()
                                        } else {
                                            after.custom_process_identity.clone()
                                        };
                                        identity.is_some_and(|id| {
                                            self.client.process_liveness(&id)
                                                == ProcessLiveness::Alive
                                        })
                                    })
                                    .unwrap_or(false);
                                peers.push(json!({
                                    "registry": entry.registry,
                                    "name": entry.name,
                                    "repinned": repinned,
                                }));
                            }
                        }
                    }
                }
            }
        }
        let slot = if new_record.slot.is_some() {
            // The public command is right here, unlike the revive
            // and handoff rebinds: this restart removed its own
            // journal above and holds no lifecycle lock, so the
            // command's lock and pin check judge whatever landed
            // meanwhile.
            match self.rebind_slot(agent_name) {
                Ok(_) => json!("transferred"),
                Err(error) => json!({"owed": error.to_string()}),
            }
        } else {
            Value::Null
        };
        let stopped = if stopped_background_items.is_empty() {
            "re-arm what your restart note listed".to_owned()
        } else {
            format!(
                "these panel items were stopped at the restart, so re-arm what is still wanted:\n{}",
                stopped_background_items
                    .iter()
                    .map(|item| format!("  - {item}"))
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let notice = format!(
            "You were restarted in place (same pane, session {session}). Background shells, monitors, internal subagents, and session-only crons did NOT survive: {stopped}. Your slot ownership was {}.",
            if slot == json!("transferred") {
                "transferred to the new process"
            } else {
                "not transferred; check the restart report"
            }
        );
        let notice_id = format!("restart-{}", &session[..8.min(session.len())]);
        // A paused lane refuses an ordinary send, so its re-arm
        // notice queues internally behind whatever barrier orders
        // the queue; it used to vanish, and the lane resumed never
        // having been told what its restart stopped.
        let notified = match self.queue_notice_if_paused(
            agent_name,
            &notice,
            &notice_id,
            agent::SendKind::RestartNotice,
        ) {
            Ok(true) => true,
            Ok(false) => self
                .send_identified(
                    agent_name,
                    &notice,
                    DrainOptions {
                        ready_timeout: Duration::from_secs(60),
                        ..DrainOptions::of_kind(agent::SendKind::RestartNotice)
                    },
                    Some(&notice_id),
                    None,
                )
                .map(|_| true)
                .unwrap_or(false),
            Err(_) => false,
        };
        // A fresh mark's teaching, rejudged after every drain this
        // restart made. The restart journal goes either way: it
        // stands under the old token, so keeping it fenced nothing
        // and the next restart's stale sweep deleted it whether or
        // not the teaching had landed. The barrier is the fence,
        // and the note says exactly that.
        let mut orientation = result.get("orientation").cloned().unwrap_or(Value::Null);
        let mut notes_out: Vec<String> = Vec::new();
        if orientation["message_id"].as_str().is_some() {
            if let Ok(queue) = self.queue(agent_name) {
                rejudge_orientation(&mut orientation, &queue, new_record.paused);
            }
            if orientation["delivered"] != true {
                let id = orientation["message_id"].as_str().unwrap_or_default();
                let holds = self
                    .queue(agent_name)
                    .map(|queue| barrier_holds(&queue, id))
                    .unwrap_or(false);
                notes_out.push(format!(
                    "the fresh conversation's orientation ({}) is {}, not \
                     delivered ({}); {}",
                    id,
                    orientation["state"].as_str().unwrap_or("unknown"),
                    orientation["reason"]
                        .as_str()
                        .or(orientation["detail"].as_str())
                        .unwrap_or("the pane wouldn't take it yet"),
                    if holds {
                        "its barrier keeps everything behind it from typing first \
                         until a drain lands it or an operator answers it"
                    } else {
                        "its barrier no longer holds the queue, so work behind it can type"
                    },
                ));
            }
        }
        let _ = fs::remove_file(&journal_path);
        Ok(json!({
            "name": agent_name,
            "action": "restarted",
            "pane_id": new_pane,
            "previous_pane_id": pane,
            "harness_pid": new_record.custom_process_identity.as_ref().or(new_record.harness_identity.as_ref()).map(|id| id.pid),
            "previous_harness_pid": old_pid,
            "session": session,
            "token": result["token"],
            "renamed": renamed,
            "slot_owner": slot,
            "notified": notified,
            "restart_journal": restart_journal,
            "discarded_queued_input": notes.discarded_queued_input,
            "stopped_background_items": stopped_background_items,
            // A plain restart now refreshes through its revive (#1928), so
            // report that refresh's changed fields when no explicit
            // --refresh-profile ran.
            "profile_refresh": match &profile_changes {
                Some(changed) => json!(changed),
                None => result["profile_refresh"]["fields"].clone(),
            },
            "replayed_prompts": replayed,
            "queued_delivered": result["queued_delivered"],
            "queued_archived": result["queued_archived"],
            "drain": drain_report,
            "orientation": orientation,
            "notes": notes_out,
            "peers": peers,
        }))
    }

    /// Wait for the pinned harness process `identity` to be provably dead after its pane returned
    /// to a shell. A process still alive after a grace period has left its pane, so its tree is
    /// ended, runtime first, as a resume restart does (#920). Refused, with the harness already
    /// out of the pane, when its death cannot be proved (#1023 agentctl-restart-profile-refresh).
    fn await_harness_gone(&self, agent_name: &str, identity: &CustomProcessIdentity) -> Result<()> {
        let settle = |within: Duration| {
            let deadline = std::time::Instant::now() + within;
            loop {
                let liveness = self.client.process_liveness(identity);
                if liveness == ProcessLiveness::Dead || std::time::Instant::now() >= deadline {
                    return liveness;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        };
        if settle(HARNESS_EXIT_GRACE) == ProcessLiveness::Dead {
            return Ok(());
        }
        self.client.end_harness(identity, Duration::from_secs(15))?;
        match settle(Duration::from_secs(5)) {
            ProcessLiveness::Dead => Ok(()),
            liveness => Err(fail(format!(
                "'{agent_name}' left its pane, but its harness process {} is {} after being ended; \
                 its pane holds a shell; once it is gone, rerun `agentctl restart {agent_name}` with the same flags, rather than a bare revive: it resumes from the restart journal",
                identity.pid,
                if liveness == ProcessLiveness::Alive {
                    "still alive"
                } else {
                    "of unprovable state"
                },
            ))),
        }
    }

    /// Exit every running agent at an idle turn boundary and record what
    /// restore needs to bring the identical layout back (R3 gentle
    /// shutdown): per lane, its pane and recorded session. The caller is
    /// never exited; run this from an external helper.
    pub fn shutdown_team(&self, caller: &str, wait_timeout: Duration) -> Result<Value> {
        let names = crate::subagents::control::restore_agent_names(&self.registry);
        let mut rows = Vec::new();
        for name in &names {
            if name == caller {
                rows.push(json!({"name": name, "action": "skipped", "reason": "the caller is never exited"}));
                continue;
            }
            let record = match self.load(name) {
                Ok(record) => record,
                Err(error) => {
                    rows.push(
                        json!({"name": name, "action": "failed", "reason": error.to_string()}),
                    );
                    continue;
                }
            };
            if record.lifecycle != "running" || record.agentcloud.is_some() {
                continue;
            }
            // Reporting only (#2731): the sole census session, or none
            // when fields disagree; exit_to_shell selects nothing.
            let session = record.one_recorded_session().ok().flatten();
            if record.pane_id.is_none() {
                rows.push(json!({"name": name, "action": "failed", "reason": "no recorded pane", "session": session}));
                continue;
            }
            // The exit fences every journal it doesn't own, so an
            // owed handoff fails this row rather than stranding the
            // switch. The note names the rerun that finishes it,
            // which a bare failed row wouldn't.
            let mut row = match self.exit_to_shell(&record, true, wait_timeout) {
                Ok(()) => {
                    json!({"name": name, "action": "exited", "pane_id": record.pane_id, "session": session})
                }
                Err(error) => {
                    json!({"name": name, "action": "failed", "reason": error.to_string(), "pane_id": record.pane_id, "session": session})
                }
            };
            self.note_owed_switch_journal(&record, &mut row);
            rows.push(row);
        }
        Ok(json!({"caller": caller, "agents": rows}))
    }

    /// Restart every agent managed by `caller`, workers first and never the
    /// caller itself (R2 team restart). Finished lanes are skipped, not
    /// restarted; each lane reports restarted / skipped / failed with why.
    pub fn restart_team(
        &self,
        caller: &str,
        when_idle: bool,
        wait_timeout: Duration,
        startup_timeout: Duration,
    ) -> Result<Value> {
        let (nodes, designated, registry) = self.control_view()?;
        let team = crate::subagents::control::descendants(
            &nodes,
            &registry,
            designated.as_deref(),
            caller,
        );
        let mut rows = Vec::new();
        for name in &team {
            let record = match self.load(name) {
                Ok(record) => record,
                Err(error) => {
                    rows.push(
                        json!({"name": name, "action": "failed", "reason": error.to_string()}),
                    );
                    continue;
                }
            };
            if record.lifecycle != "running" {
                rows.push(json!({
                    "name": name, "action": "skipped",
                    "reason": format!("lifecycle is {}, not running; finished lanes are stopped, not restarted", record.lifecycle),
                }));
                continue;
            }
            match self.restart(name, when_idle, wait_timeout, startup_timeout) {
                Ok(result) => rows.push(json!({
                    "name": name, "action": "restarted",
                    "pane_id": result["pane_id"], "session": result["session"],
                })),
                Err(error) => rows
                    .push(json!({"name": name, "action": "failed", "reason": error.to_string()})),
            }
        }
        Ok(json!({
            "caller": caller,
            "restarted": rows.iter().filter(|row| row["action"] == "restarted").count(),
            // Every lane restart refused, by name, beside the count (#948).
            "refused_lanes": rows
                .iter()
                .filter(|row| row["action"] == "failed")
                .filter_map(|row| row["name"].as_str().map(|name| json!(name)))
                .collect::<Vec<_>>(),
            "agents": rows,
        }))
    }

    /// [`Self::revive`], and with `abandon_candidate` (`revive --abandon-candidate`, #899) an
    /// interrupted revive whose candidate cannot be proved alive or dead is marked failed too,
    /// unless a harness process runs for it. A candidate proved dead is abandoned either way.
    ///
    /// A revive keeps the old queue's queued prompts (#1413 revive-keeps-queued-messages):
    /// pending items move into the new generation's queue with their ids and order, and are
    /// drained once the new pane is ready. Only an item that cannot be delivered on its own
    /// terms is archived undelivered: expired or cancelled items are set aside in
    /// `cancelled/` with their reason, an item already in flight whose outcome is unknown is
    /// quarantined in `failed/` as possibly submitted (reported, never retyped), and an
    /// already-failed item stays failed. The result names them all: `queued_carried`,
    /// `queued_delivered`, `queued_pending`, `queued_archived` (also spelled
    /// `archived_prompts` for older readers) and `queued_uncertain`.
    pub fn revive_with(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
        abandon_candidate: bool,
    ) -> Result<Value> {
        self.revive_with_mode(
            agent_name,
            dry_run,
            expected_token,
            startup_timeout,
            abandon_candidate,
            false,
            None,
            false,
            None,
        )
    }

    // A restart's planned conversation rides beside the revive flags
    // (#1603 agentctl-orphaned-harness); a pending journal ignores it.
    #[allow(clippy::too_many_arguments)]
    fn revive_with_mode(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
        abandon_candidate: bool,
        recorded_only: bool,
        planned: Option<&str>,
        // Whether the debt shortcut is fenced out, which only a
        // switch or replace does: a plain restart owns a journal too
        // and still needs the shortcut to report a settled debt.
        own_journal: bool,
        // Exactly the restart journal the caller owns, if any.
        own_restart: Option<&Path>,
        // No caller says whether a fresh conversation gets taught
        // (owner 358): the journal knows why it's fresh, and a
        // caller flag let a bare revive or a restore that finished
        // a replace teach it a second time under its old name.
    ) -> Result<Value> {
        self.revive_with_mode_departure(
            agent_name,
            dry_run,
            expected_token,
            startup_timeout,
            abandon_candidate,
            recorded_only,
            planned,
            own_journal,
            own_restart,
            None,
        )
    }

    /// [`Self::revive_with_mode`] for a severing replace, whose departure
    /// nonce, restart journal and evicted-token transaction one bounded
    /// loop owns together.
    #[allow(clippy::too_many_arguments)]
    fn revive_with_mode_departure(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
        abandon_candidate: bool,
        recorded_only: bool,
        planned: Option<&str>,
        own_journal: bool,
        own_restart: Option<&Path>,
        departure: Option<&std::cell::RefCell<DepartureAttempt>>,
    ) -> Result<Value> {
        let (mut result, finished) = self.revive_once(
            agent_name,
            dry_run,
            expected_token,
            startup_timeout,
            abandon_candidate,
            recorded_only,
            planned,
            own_journal,
            own_restart,
            departure,
        )?;
        let Some(finished) = finished.filter(|_| !dry_run) else {
            return Ok(result);
        };
        // The teaching, its notice and the carry are already durable:
        // finish_revive queued and carried them under the locks, before
        // the journal went. All that's left here is one drain and an
        // honest report of where each item stands. A paused record
        // doesn't drain, because the managed drain refuses one; its
        // barrier waits in the queue and orders everything behind it
        // whenever someone resumes the lane.
        let carry = finished.carry;
        let carried_ids: Vec<String> = carry
            .carried
            .iter()
            .filter_map(|row| row["id"].as_str().map(str::to_owned))
            .collect();
        result["queued_carried"] = json!(carry.carried);
        result["queued_archived"] = json!(carry.archived);
        result["archived_prompts"] = result["queued_archived"].clone();
        result["queued_uncertain"] = json!(carry.uncertain);
        let paused = self.load(agent_name).is_ok_and(|record| record.paused);
        let mut delivered: Vec<String> = Vec::new();
        let mut drain_error: Option<String> = None;
        if paused {
            result["queued_drain"] = json!({
                "delivered": [],
                "pending": self.queue(agent_name).ok()
                    .and_then(|queue| agent_queue::queue::pending_identifiers(&queue).ok())
                    .unwrap_or_default(),
                "outcome": "paused",
                "detail": "the agent is paused, so nothing drained; the queue waits, \
                           ordered, until it resumes",
            });
        } else if !carried_ids.is_empty()
            || finished.orientation.is_some()
            || finished.brief_id.is_some()
        {
            match self.drain(
                agent_name,
                DrainOptions {
                    ready_timeout: Duration::from_secs(60),
                    deliver_while_working: true,
                    // A drain types what's queued and stamps nothing.
                    ..DrainOptions::of_kind(agent::SendKind::Ordinary)
                },
            ) {
                Ok(queue) => {
                    delivered = queue
                        .delivered
                        .iter()
                        .filter(|id| carried_ids.contains(id))
                        .cloned()
                        .collect();
                    result["queued_drain"] = json!({
                        "delivered": queue.delivered,
                        "pending": queue.pending,
                        "cancelled": queue.cancelled,
                        "quarantined": queue.quarantined,
                        "blocked": queue.blocked,
                        "outcome": format!("{:?}", queue.outcome),
                    });
                }
                Err(error) => {
                    drain_error = Some(error.to_string());
                    result["queued_drain_error"] = json!(error.to_string());
                }
            }
        }
        // Queued delivered and pending are read from the queue, not from
        // the drain's lists alone: a bare drain or an earlier interrupted
        // attempt may have settled an item, and a filed item isn't
        // pending however the drain that filed it reported.
        let queue = self.queue(agent_name).ok();
        if let Some(queue) = &queue {
            delivered = carried_ids
                .iter()
                .filter(|id| {
                    matches!(
                        agent::message_state(queue, id),
                        Ok(Some(agent::QueueMessageState::Processed))
                    )
                })
                .cloned()
                .collect();
        }
        result["queued_pending"] = json!(carried_ids
            .iter()
            .filter(|id| {
                queue.as_ref().is_some_and(|queue| {
                    matches!(
                        agent::message_state(queue, id),
                        Ok(Some(
                            agent::QueueMessageState::Pending | agent::QueueMessageState::Inflight
                        ))
                    )
                })
            })
            .collect::<Vec<_>>());
        result["queued_delivered"] = json!(delivered);
        if let Some((id, notice)) = finished.orientation {
            let mut orientation = json!({"message_id": id});
            if let Some(notice) = notice {
                orientation["notice_message_id"] = json!(notice);
            }
            if let Some(queue) = &queue {
                rejudge_orientation(&mut orientation, queue, paused);
            }
            if orientation["delivered"] != true && !paused {
                if let Some(error) = &drain_error {
                    orientation["error"] = json!(error);
                }
            }
            result["orientation"] = orientation;
        }
        if let Some(gap) = finished.orientation_gap {
            result["orientation_gap"] = json!(gap);
        }
        let _ = finished.fresh;
        // The strict fence refused a switch this revive didn't
        // own under its locks, so one standing now landed after
        // them. Beside exactly the caller's journal, the result
        // still says the handoff is owed rather than reading clean
        // over it. `own_journal` only fences the debt shortcut, so
        // it isn't the question here.
        if let Ok(record) = self.load(agent_name) {
            self.note_owed_switch_journal_beside(&record, &mut result, own_restart);
        }
        Ok(result)
    }

    /// The recorded wrapper session of a headless record, in the plan's
    /// native-session vocabulary. The record's own conversation fields
    /// stand empty for a headless lane, so a plan that read only those
    /// would name no session at all.
    fn headless_plan_session(record: &AgentRecord) -> Option<NativeSession> {
        // A pending placeholder names no conversation to plan on.
        record
            .recorded_headless_session()
            .map(|session| NativeSession::new(&record.harness, session, "asserted"))
    }

    /// What `run-headless` would refuse about `record`, asked before a
    /// launch exists so a dry run and a restore plan say it by name.
    ///
    /// This is deliberately not a second copy of the wrapper's launch:
    /// declared arguments, masked paths, session writers and the box
    /// itself stay `run-headless`'s to render and judge on every start.
    /// What's judged here is what makes a relaunch the wrong answer
    /// altogether — a harness this build can't drive, a conversation
    /// the record doesn't settle, a lane somebody else is mid-operation
    /// on, a harness still running without its wrapper — plus the slot,
    /// re-proved through the slot manager exactly as the wrapper will
    /// re-prove it, so a moved mount refuses the plan rather than
    /// killing a unit.
    fn preflight_headless_revive(
        &self,
        record: &AgentRecord,
        planned: Option<&str>,
        own_restart: Option<&Path>,
    ) -> Result<()> {
        if let Some(refusal) = headless_refusal(&record.harness) {
            return Err(fail(refusal));
        }
        // A fresh mark names a conversation a pane candidate would
        // start on. Nothing headless reads it, so honouring the revive
        // would relaunch the old session and call it fresh.
        if fresh_revive(record).is_some() {
            return Err(fail(format!(
                "headless agent {:?} carries a fresh-revive mark, which no wrapper launch \
                 reads; a headless lane moves to a fresh session with `agentctl turnover {}`",
                record.name, record.name
            )));
        }
        refuse_session_disagreement(record, "revive")?;
        let session = record.headless_session()?;
        if let Some(planned) = planned.filter(|planned| *planned != session) {
            return Err(fail(format!(
                "refusing to revive {:?} on session {session:?}: its restart planned \
                 {planned:?} before the exit, and agentctl will not choose another \
                 conversation",
                record.name
            )));
        }
        // Every journal this revive doesn't own, in one strict
        // reading: a rename journal pins the exact bytes it's about
        // to rejudge, and a switch, replace, or ordinary restart
        // journal in any phase belongs to the route that wrote it.
        // The archived branch would otherwise rename the directory
        // back before meeting anything that said so. A departure
        // isn't fenced, deliberately: bringing a lane back
        // supersedes its departure, and the rejudgement clears its
        // current and former tokens under the lock.
        self.refuse_stranger_journals("revive", &[&record.name], own_restart, None, None)
            .map_err(|error| {
                self.named_switch_refusal(
                    error,
                    &record.name,
                    &record.token,
                    "a bare revive",
                    own_restart,
                )
            })?;
        if record.reasoning_effort.is_none() {
            return Err(fail(format!(
                "no reasoning effort declared for headless agent {:?}: record one with \
                 agentctl set-effort {} LEVEL",
                record.name, record.name
            )));
        }
        if !Path::new(&record.cwd).is_dir() {
            return Err(fail(format!(
                "the recorded starting directory {} of {:?} is unavailable",
                record.cwd, record.name
            )));
        }
        // The wrapper refuses a second writer on its session anyway;
        // saying so here keeps a live orphan harness from reading as a
        // wrapper that died on launch.
        if let Some(identity) = record
            .harness_identity
            .as_ref()
            .filter(|identity| self.client.process_liveness(identity) == ProcessLiveness::Alive)
        {
            return Err(fail(format!(
                "the harness a previous wrapper of {:?} started (pid {}) is still running \
                 without its wrapper; stop it before reviving another on the same session",
                record.name, identity.pid
            )));
        }
        self.prove_recorded_headless_slot(record)
    }

    /// The wrapper state a revive may act on (#3328).
    ///
    /// `wrapper_state_at` refuses a wrapper serving another session,
    /// but only when both sides name one, so an answer naming no
    /// session — or a record that hasn't got a usable one — read as
    /// alive with nothing tying the socket to this lane. Alive here
    /// needs the agreement itself.
    fn judged_wrapper_state(
        record: &AgentRecord,
        directory: &Path,
    ) -> super::headless::WrapperState {
        use super::headless::WrapperState;
        match super::headless::wrapper_state_at(record, directory) {
            WrapperState::Alive(answer) => {
                if super::headless::wrapper_serves_record(record, directory, &answer) {
                    WrapperState::Alive(answer)
                } else {
                    WrapperState::Blocked(format!(
                        "something answers the control socket of {:?} without agreeing on \
                         its session (the record names {}, the answer names {}); refusing to \
                         treat it as this agent or to launch beside it",
                        record.name,
                        super::headless::recorded_session_words(record),
                        answer["session"].as_str().unwrap_or("none")
                    ))
                }
            }
            state => state,
        }
    }

    /// Why a pending pane journal blocks a headless revive of
    /// `agent_name`, when one stands. No launch this build makes writes
    /// one beside a headless record, and finishing it would publish a
    /// candidate nobody proved. The archived judgement asks this too,
    /// before it renames anything back.
    fn pane_journal_block(&self, agent_name: &str) -> Result<Option<String>> {
        Ok(journals(&self.registry)?
            .iter()
            .any(|journal| journal.name == agent_name)
            .then(|| {
                format!(
                    "an interrupted pane revive of {agent_name:?} is pending beside its \
                     headless record; inspect the journal before reviving it"
                )
            }))
    }

    /// The live harness of `agent_name`, asked of the runtime it has
    /// and nothing else (#3328 review).
    ///
    /// Restore needs a pid rather than a yes, because only a harness
    /// that already owns its slot can retire a reboot hold. A wrapper
    /// sitting in harness backoff answers its socket fine while naming
    /// no child, so reading `Alive` alone dropped the hold on a lane
    /// that wasn't back in its slot at all. A full dry-run plan is
    /// still the wrong tool here: it would preflight a dead lane, slot
    /// manager included, to answer a question about life alone. A
    /// pending journal proves nothing either way, since the plan for
    /// that lane isn't an alive skip.
    pub(crate) fn live_harness_pid(&self, agent_name: &str) -> Option<u64> {
        let record = self.read_record(agent_name).ok()?;
        if record.lifecycle != "running"
            || !journals(&self.registry)
                .is_ok_and(|all| !all.iter().any(|journal| journal.name == agent_name))
        {
            return None;
        }
        if record.is_headless() {
            let directory = self.directory(agent_name).ok()?;
            match Self::judged_wrapper_state(&record, &directory) {
                super::headless::WrapperState::Alive(answer) => answer["harness_pid"].as_u64(),
                _ => None,
            }
        } else if self.revive_liveness(&record) == ProcessLiveness::Alive {
            Self::liveness_identity(&record).map(|identity| identity.pid)
        } else {
            None
        }
    }

    /// The state a headless revive acts on: the wrapper's own state,
    /// with a dead wrapper's preflight refusal folded into blocked.
    /// `directory` is where the record sits, so an archived lane is
    /// judged before anything renames it back.
    fn headless_revive_state(
        &self,
        record: &AgentRecord,
        directory: &Path,
        planned: Option<&str>,
        own_restart: Option<&Path>,
    ) -> super::headless::WrapperState {
        use super::headless::WrapperState;
        match Self::judged_wrapper_state(record, directory) {
            WrapperState::Dead => {
                match self.preflight_headless_revive(record, planned, own_restart) {
                    Ok(()) => WrapperState::Dead,
                    Err(error) => WrapperState::Blocked(error.to_string()),
                }
            }
            state => state,
        }
    }

    /// Revive a headless lane by relaunching its wrapper in place
    /// (#3328 headless-slot-box).
    ///
    /// The pane machinery below mints a generation because a pane, a
    /// terminal anchor and a queue all have to move to a launch
    /// agentctl proved dead first. None of that stands here. The record
    /// already names the session, the slot and the working directory,
    /// the queue never left the directory the wrapper drains, and
    /// `run-headless` re-renders the declared arguments and re-proves
    /// the slot on every start — so there's no new token to publish, no
    /// candidate to journal, and no queue to carry. That also makes the
    /// pane gates the wrong tool rather than a gate to relax: a death
    /// proof about an owned pane can't say anything true about a
    /// wrapper, and a launch plan that boxes a pane would box the wrong
    /// process, since only the harness child belongs in the box.
    ///
    /// A dry run launches nothing and clears nothing, the recorded stop
    /// included. A real revive that finds the wrapper alive or blocked
    /// is an error rather than a row, as the pane path errors: restore
    /// and `revive --all` plan first and only launch what the plan
    /// said to revive, so an `Ok` that launched nothing would count as a
    /// lane brought back.
    #[allow(clippy::too_many_arguments)]
    fn revive_headless(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        abandon_candidate: bool,
        planned: Option<&str>,
        own_restart: Option<&Path>,
        // The lifecycle lock an archived revive already holds across
        // its judgement and rename, when it holds one. A live revive
        // passes `None` and takes the lock at its own judgement.
        held: Option<LifecycleLock>,
    ) -> Result<Value> {
        use super::headless::WrapperState;
        let record = self.read_record(agent_name)?;
        if expected_token.is_some_and(|value| !token_matches(value, &record.token)) {
            return Err(fail("agent was replaced before revive"));
        }
        if let Some(reason) = self.pane_journal_block(agent_name)? {
            return if dry_run {
                Ok(self.revive_plan_document(
                    &record,
                    "blocked",
                    &reason,
                    Self::headless_plan_session(&record).as_ref(),
                ))
            } else {
                Err(fail(reason))
            };
        }
        if abandon_candidate {
            return Err(fail(format!(
                "agent {agent_name:?} has no interrupted revive candidate to abandon"
            )));
        }
        // As the pane plan does: a live wrapper doesn't make an
        // owed handoff a skip restore may walk past. Exactly the
        // caller's journal stands beside the question, since a
        // plain restart owns one too and still mayn't revive
        // through a switch.
        if let Some(reason) = self.switch_journal_refusal_beside(
            &record.name,
            &record.token,
            "a bare revive",
            own_restart,
        ) {
            return if dry_run {
                Ok(self.revive_plan_document(
                    &record,
                    "blocked",
                    &reason,
                    Self::headless_plan_session(&record).as_ref(),
                ))
            } else {
                Err(fail(reason))
            };
        }
        let directory = self.directory(agent_name)?;
        if dry_run {
            if record.lifecycle != "running" {
                return Ok(self.revive_plan_document(
                    &record,
                    "skip",
                    "record lifecycle is not running",
                    Self::headless_plan_session(&record).as_ref(),
                ));
            }
            return Ok(
                match self.headless_revive_state(&record, &directory, planned, own_restart) {
                    WrapperState::Alive(answer) => {
                        // The reason stays word for word the pane skip's:
                        // restore's resume proof and the watch pass match
                        // on it, and a wrapper in backoff is a lane that
                        // already came back.
                        let mut plan = self.revive_plan_document(
                            &record,
                            "skip",
                            "recorded harness process is alive",
                            Self::headless_plan_session(&record).as_ref(),
                        );
                        if let Some(slot_owner) =
                            self.live_slot_owner(&record, answer["harness_pid"].as_u64())
                        {
                            plan["slot_owner"] = slot_owner;
                        }
                        plan
                    }
                    WrapperState::Blocked(reason) => self.revive_plan_document(
                        &record,
                        "blocked",
                        &reason,
                        Self::headless_plan_session(&record).as_ref(),
                    ),
                    WrapperState::Dead => self.revive_plan_document(
                        &record,
                        "revive",
                        "the headless wrapper is not running and its recorded launch is verified",
                        Self::headless_plan_session(&record).as_ref(),
                    ),
                },
            );
        }
        // Judged under the lifecycle lock, and the lock goes into the
        // launch (#3328 review). This used to drop it here, on the
        // claim that two revives would meet at `headless.lock`. They
        // don't: the systemd path writes the unit, reloads, enables
        // and then restarts unconditionally, so the slower of two
        // revives that both judged the lane dead could restart a
        // wrapper that had already drained a queue item into a turn,
        // and a stop-plus-start could replace the generation in the
        // same window. The socket wait gives the lock back as soon as
        // somebody holds `headless.lock`, which is early enough for
        // the spawn hook's five-second grace in the ordinary case and
        // still leaves its retry loop to cover a slow probe.
        let lock = match held {
            Some(lock) => lock,
            None => self.lock(agent_name)?,
        };
        let record = self.read_record(agent_name)?;
        if !record.is_headless()
            || expected_token.is_some_and(|value| !token_matches(value, &record.token))
        {
            return Err(fail("agent was replaced before revive"));
        }
        if record.lifecycle != "running" {
            return Err(fail("record lifecycle is not running"));
        }
        // The pane journal question again under the lock, since one
        // could have landed while it was waited for, and the stranger
        // fence beside it: the preflight only runs for a dead wrapper,
        // so an alive or blocked one would otherwise skip both.
        if let Some(reason) = self.pane_journal_block(agent_name)? {
            return Err(fail(reason));
        }
        self.refuse_stranger_journals("revive", &[agent_name], own_restart, None, None)
            .map_err(|error| {
                self.named_switch_refusal(
                    error,
                    agent_name,
                    &record.token,
                    "a bare revive",
                    own_restart,
                )
            })?;
        match self.headless_revive_state(&record, &directory, planned, own_restart) {
            WrapperState::Dead => {}
            WrapperState::Alive(answer) => {
                return Err(fail(format!(
                    "recorded harness process is alive — the headless wrapper of {agent_name:?} \
                     answers its control socket ({}), so there's nothing to revive; stop it \
                     first with `agentctl stop {agent_name}` if it should come back differently",
                    answer["status"].as_str().unwrap_or("running")
                )));
            }
            WrapperState::Blocked(reason) => return Err(fail(reason)),
        }
        let token = record.token.clone();
        let slot = record.slot.clone();
        // A live headless record drops its finished stamp and has its
        // edge rejudged as explicit writes under this same lifecycle
        // lock, before `launch_wrapper` consumes the record. There's
        // no journal here to owe a debt to.
        let mut record = record;
        let carried = self.rejudge_revive_edge_under_lifecycle(&mut record)?;
        // Every pin this revive doesn't own was fenced above, under
        // this lock: a pane journal blocks it, the strict fence
        // refuses a rename journal and every restart journal that
        // isn't exactly this operation's, and the rejudgement cleared
        // the lane's departure markers, which a revive deliberately
        // supersedes.
        // What can still stand is a journal this revive is meant to
        // finish through — its own switch or replace, or an
        // ordinary restart that journalled `exited` before asking
        // for the relaunch — so the guarded save would refuse the
        // very work the journal exists to resume.
        self.save_as_owner(&record)?;
        let launched = self.launch_wrapper(agent_name, lock)?;
        let record = self.read_record(agent_name)?;
        if record.token != token || !record.is_headless() {
            return Err(fail(
                "agent was replaced while its wrapper launched; the wrapper now serving the \
                 name isn't the generation this revive judged",
            ));
        }
        let mut result = self.status_record(&record)?;
        result["revived"] = json!(true);
        result["carried_edge"] = carried;
        result["wrapper_launched_pid"] = json!(launched);
        // No archive rides along, so the queue carry above stays out of
        // it: the queue is where the new wrapper already drains it.
        if let Some(slot) = slot {
            // The socket answers before the first harness spawns, and
            // the wrapper binds each spawn on a thread of its own, so
            // this launch can't honestly call the slot transferred.
            // A refused bind is recorded owed on the record, where
            // status and doctor keep naming it.
            result["slot_owner"] = json!({"starting": format!(
                "the relaunched wrapper binds slot {slot} to its harness as it spawns one; a \
                 refused bind stands owed in `agentctl status {agent_name}`"
            )});
        }
        Ok(result)
    }

    /// The cheap revive refusals, in one place so the round and
    /// the recorded-only gate can't drift: an invalid timeout or
    /// token wins over anything the registry then says.
    fn revive_entry_guards(
        &self,
        agent_name: &str,
        expected_token: Option<&str>,
        startup_timeout: Duration,
    ) -> Result<()> {
        name(agent_name)?;
        if startup_timeout.is_zero() || startup_timeout > Duration::from_secs(300) {
            return Err(fail("startup timeout must be between 0 and 300 seconds"));
        }
        if expected_token.is_some_and(|value| !expected_token_valid(value)) {
            return Err(fail("expected-token is invalid"));
        }
        agent::validate_private_directory(&self.registry, "agent registry", false)
    }

    /// A recorded-only revive's refusal, judged with nothing held
    /// and nothing written.
    ///
    /// This used to stand inside the round, before that round's own
    /// locks, and the debt shortcut and the evicted-token
    /// transaction the loop grew in front of it quietly took the
    /// promise away: a session-less lane met its refusal only after
    /// the transaction had created the binding and designation
    /// locks, and one with a standing debt met no refusal at all,
    /// since the shortcut amended the debt and answered success.
    /// Lock files are writes here, and a missing lock file isn't a
    /// free lock, so the answer isn't an existing-only lock; it's
    /// judging first, which is the shape the replace claim already
    /// uses. The gate can only refuse, so the race it opens is
    /// benign both ways — a session bound a moment later costs a
    /// repeat, and a lane that loses its session after passing
    /// still meets the refusals under the lifecycle and identity
    /// locks, which stay exactly where they were. What no ordering
    /// can promise is "exactly as found" against a concurrent
    /// writer; the contract is that a lane session-less when the
    /// command starts isn't touched.
    ///
    /// A headless lane passes, since its wrapper session is the
    /// recorded conversation and that branch refuses an unusable
    /// one itself. A journal judges by its stopped artifact rather
    /// than the live record, because mid-publication there is no
    /// live record and the artifact is what holds the session.
    fn refuse_recorded_only_discovery(&self, agent_name: &str) -> Result<()> {
        if self
            .read_record(agent_name)
            .is_ok_and(|record| record.is_headless())
        {
            return Ok(());
        }
        let pending = journals(&self.registry)?
            .into_iter()
            .find(|journal| journal.name == agent_name);
        let has_recorded = match &pending {
            Some(journal) => stopped_artifact(&self.registry, journal)
                .is_ok_and(|(old, _)| has_recorded_conversation(&old)),
            None => self
                .read_record(agent_name)
                .is_ok_and(|record| has_recorded_conversation(&record)),
        };
        if has_recorded {
            Ok(())
        } else {
            Err(fail(
                "no recorded native session; recorded-only revive refuses discovery",
            ))
        }
    }

    /// One bounded loop owns the nonce, the journal and the
    /// evicted-token transaction together, since the transaction runs
    /// before the locks the second nonce check stands under. The
    /// internal entry takes the round's form as an explicit input and
    /// answers resume, abandoned or finished through an internal
    /// marker rather than recursing itself; a dry run answers before
    /// any of it, since a dry run takes no locks.
    #[allow(clippy::too_many_arguments)]
    fn revive_once(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
        abandon_candidate: bool,
        recorded_only: bool,
        planned: Option<&str>,
        own_journal: bool,
        own_restart: Option<&Path>,
        departure: Option<&std::cell::RefCell<DepartureAttempt>>,
    ) -> Result<(Value, Option<FinishedQueue>)> {
        if dry_run {
            return self.revive_round(
                agent_name,
                true,
                expected_token,
                startup_timeout,
                abandon_candidate,
                recorded_only,
                planned,
                own_journal,
                own_restart,
                &RoundAttempt::default(),
            );
        }
        name(agent_name)?;
        // Before the debt shortcut and before every round, so a
        // session-less lane meets its refusal with the registry
        // exactly as found, lock files included. The entry guards
        // ride along only here, since an ordinary revive's debt
        // rerun already answers before them and shouldn't change.
        if recorded_only {
            self.revive_entry_guards(agent_name, expected_token, startup_timeout)?;
            self.refuse_recorded_only_discovery(agent_name)?;
        }
        // The debt shortcut comes before the rounds too, not only
        // inside the entry: a rerun carrying the old expected token
        // is the very rerun the journal's error asked for, and the
        // evicted transaction would refuse that token before the
        // entry ever saw the debt. A replace's own journal fences it
        // out, as it does inside.
        if !own_journal {
            if let Some(settled) =
                self.revive_debt_shortcut_beside(agent_name, false, own_restart)?
            {
                return Ok((settled, None));
            }
        }
        let mut rounds = RoundLoop::new(
            if departure.is_some() {
                RoundForm::Ordinary
            } else {
                RoundForm::Plain
            },
            abandon_candidate,
        );
        loop {
            // A mismatch or an abandoned candidate doesn't walk back
            // into the transaction with a record that changed
            // meanwhile.
            if recorded_only {
                self.refuse_recorded_only_discovery(agent_name)?;
            }
            let mut attempt = RoundAttempt {
                form: Some(rounds.form),
                ..Default::default()
            };
            match rounds.form {
                RoundForm::Plain => {
                    // A journal's phase is certain only under the locks,
                    // so a plain revive judges there first. A standing
                    // journal abandons or finishes under the entry's own
                    // locks; no journal drops them, runs the transaction
                    // with nothing held, and the entry retakes them to
                    // compare pins.
                    let journal = self.revive_journal_standing_under_locks(agent_name)?;
                    attempt.judged_no_journal = !journal;
                    if !journal {
                        attempt.pins =
                            self.evicted_transaction_if_minting(agent_name, expected_token)?;
                    }
                }
                RoundForm::Ordinary | RoundForm::Resume => {
                    let cell = departure.expect("a replace round carries its departure");
                    {
                        let mut state = cell.borrow_mut();
                        let standing = self.departure_stands(&state.nonce, &state.token)?;
                        if !standing || rounds.form == RoundForm::Resume {
                            // Each round checks or re-prepares with nothing
                            // held. A resume round rewrites the restart
                            // journal with the new nonce and old token in
                            // the round rather than on success, since a
                            // crash between the marker write and the
                            // rewrite leaves a journal naming a nonce that
                            // won't stand again, and the rerun's first
                            // round is what repairs it.
                            state.reprepare(self)?;
                        }
                        attempt.departure = Some((state.nonce.clone(), state.token.clone()));
                    }
                    if rounds.form.runs_evicted_transaction() {
                        // The same locked judgement a plain revive
                        // makes, and for the same reason: an ordinary
                        // round is only a minting round when no journal
                        // stands. A standing journal's candidate already
                        // truncated the tokens, so the transaction has
                        // nothing to settle, and running it anyway
                        // refused the very rerun the journal asks for —
                        // a published candidate answers to the new token
                        // while a severing replace rerun still carries
                        // the old one it expected. Skipping it weakens
                        // nothing. The entry rejudges the journal under
                        // its own locks, fences every stranger beside it
                        // on this route, and compares the expected token
                        // with the journal's old token: an active old record
                        // answers resume, and no record or a published
                        // one finishes the cleanup it still owes. A
                        // journal that goes away in the gap leaves no
                        // pins, so the entry answers unjudged and the
                        // loop judges the record ordinarily, transaction
                        // included, rather than minting unpinned; one
                        // that appears after a no-journal judgement is
                        // the mismatch below.
                        let journal = self.revive_journal_standing_under_locks(agent_name)?;
                        attempt.judged_no_journal = !journal;
                        if !journal {
                            attempt.pins =
                                self.evicted_transaction_if_minting(agent_name, expected_token)?;
                        }
                    }
                }
            }
            let (value, finished) = match self.revive_round(
                agent_name,
                false,
                expected_token,
                startup_timeout,
                rounds.abandon_candidate,
                recorded_only,
                planned,
                own_journal,
                own_restart,
                &attempt,
            ) {
                Ok(done) => done,
                // A round that abandons and a minting round that then
                // refuses are one command to the operator, and the
                // refusal alone would read as though nothing had
                // happened. That's the explicit escape's ordinary
                // ending beside a standing journal, so the error
                // says the attempt went and what still fences the
                // relaunch, in the error's own kind.
                Err(error) => {
                    let Some(abandoned) = &rounds.abandoned else {
                        return Err(error);
                    };
                    let reason = format!(
                        "the interrupted revive's candidate was abandoned and the attempt \
                         kept as evidence ({}), and the relaunch after it then refused: \
                         {error}",
                        abandoned["evidence"].as_str().unwrap_or_default()
                    );
                    return Err(match error {
                        AgentError::Refused(_) => refused(reason),
                        AgentError::Delivery(_) => fail(reason),
                        other => other,
                    });
                }
            };
            let outcome = match value["__revive_round"].as_str() {
                Some("resume") => RoundOutcome::Resume,
                Some("abandoned") => RoundOutcome::Abandoned(value["evidence"].clone()),
                Some("mismatch") => RoundOutcome::Mismatch(
                    value["reason"]
                        .as_str()
                        .unwrap_or("the round's pins changed")
                        .to_owned(),
                ),
                Some("unjudged") => RoundOutcome::Unjudged(
                    value["reason"]
                        .as_str()
                        .unwrap_or("no transaction judged this record")
                        .to_owned(),
                ),
                _ => RoundOutcome::Finished(value),
            };
            match rounds.advance(outcome) {
                NextRound::Run(_) => continue,
                NextRound::Done(result) => return Ok((result, finished)),
                NextRound::Exhausted { reason, abandoned } => {
                    // A stale expected token refused inside the entry
                    // rather than spending rounds, so exhausting them
                    // always names a repeat, with the abandoned evidence
                    // when the last round abandoned and no final result
                    // stands to carry it.
                    return Err(fail(format!(
                        "the revive of {agent_name:?} didn't settle in three rounds ({reason}){}; \
                         rerun `agentctl revive {agent_name}`",
                        abandoned
                            .map(|e| format!("; the candidate it abandoned: {e}"))
                            .unwrap_or_default()
                    )));
                }
            }
        }
    }

    /// Whether a revive journal stands for `agent_name`, judged under
    /// the lifecycle and identity locks the entry itself takes, since
    /// only there is a journal's phase certain. The locks drop with the
    /// answer: the evicted-token transaction runs with nothing held,
    /// and the entry retakes them to compare pins and the nonce.
    fn revive_journal_standing_under_locks(&self, agent_name: &str) -> Result<bool> {
        let _lifecycle = self.lock(agent_name)?;
        let _identity = self.identity_lock()?;
        self.revive_journal_standing(&[agent_name])
    }

    /// The evicted-token transaction, only for a revive that will call
    /// `succeed`: a live interactive record, whatever lifecycle it
    /// stands in, since the entry below mints from any of them that
    /// passes its preflight. A round that judged a pending journal
    /// under its locks never comes here — a plain or an ordinary one
    /// no more than a resume — since its candidate already truncated
    /// the tokens, and the live record may already answer to the
    /// published token rather than the expected old one. The
    /// transaction itself still clears its evictions when a journal
    /// lands in the gap, before the entry's mismatch sends the round
    /// around to meet that journal properly.
    fn evicted_transaction_if_minting(
        &self,
        agent_name: &str,
        expected_token: Option<&str>,
    ) -> Result<Option<super::coordination::EvictedTokenPins>> {
        let Ok(record) = self.read_record(agent_name) else {
            return Ok(None);
        };
        if record.is_headless() {
            return Ok(None);
        }
        if expected_token.is_some_and(|value| !token_matches(value, &record.token)) {
            return Err(fail("agent was replaced before revive"));
        }
        self.revive_evicted_token_transaction(agent_name, expected_token)
    }

    /// The internal revive entry: the real pane revive, with the
    /// headless branch staying where it is. It takes the locks itself
    /// and compares the judged pins and nonce under them; the guards a
    /// replace loop would hand it are the lifecycle and identity locks
    /// it takes here, because the exit's guards dropped with the exit.
    #[allow(clippy::too_many_arguments)]
    fn revive_round(
        &self,
        agent_name: &str,
        dry_run: bool,
        expected_token: Option<&str>,
        startup_timeout: Duration,
        abandon_candidate: bool,
        recorded_only: bool,
        planned: Option<&str>,
        own_journal: bool,
        own_restart: Option<&Path>,
        round: &RoundAttempt,
    ) -> Result<(Value, Option<FinishedQueue>)> {
        self.revive_entry_guards(agent_name, expected_token, startup_timeout)?;
        // The recorded-only refusal is the one thing ahead of the
        // debt: settling a session-less lane's debt and answering
        // success is the opposite of leaving it exactly as found.
        if recorded_only {
            self.refuse_recorded_only_discovery(agent_name)?;
        }
        // A standing debt settles before anything else judges the lane:
        // the journal's error told the operator to rerun with the old
        // token, and the harness is alive by then, so the expected-token
        // and liveness checks would refuse the very rerun that was
        // asked for. A standing journal still wins inside the shortcut.
        if !own_journal {
            if let Some(settled) =
                self.revive_debt_shortcut_beside(agent_name, dry_run, own_restart)?
            {
                return Ok((settled, None));
            }
        }
        // A headless lane branches before the journal and proof
        // machinery (#3328), so the CLI, `revive --all`, an archived
        // revive, restore and the watch pass all judge a wrapper the
        // same way. A recorded-only revive needs no extra gate here:
        // the wrapper session is the recorded conversation, and the
        // branch refuses a record that hasn't got a usable one instead
        // of discovering anything. A name with no record falls through,
        // since a pane journal mid-publication is exactly that shape.
        if self
            .read_record(agent_name)
            .is_ok_and(|record| record.is_headless())
        {
            // A headless revive only ever resumes its recorded
            // session, so it starts nothing fresh to orient.
            return self
                .revive_headless(
                    agent_name,
                    dry_run,
                    expected_token,
                    abandon_candidate,
                    planned,
                    own_restart,
                    None,
                )
                .map(|result| (result, None));
        }
        let pending = journals(&self.registry)?
            .into_iter()
            .find(|journal| journal.name == agent_name);
        if dry_run {
            if let Some(journal) = pending {
                if expected_token.is_some_and(|value| !token_matches(value, &journal.old_token)) {
                    return Err(fail("agent was replaced before revive"));
                }
                let (mut old, stopped) = stopped_artifact(&self.registry, &journal)?;
                old.lifecycle = "running".to_owned();
                // A plan asks the same fence the real revive binds
                // under its locks, as a snapshot, and it judges the
                // candidate first for the same reason the real run
                // does: the fence's words depend on what this revive
                // would do. Finishing or automatically abandoning a
                // pending revive beside a stranger both belong to
                // the operation that owns that journal, so the row
                // blocks by name rather than promising a launch
                // restore would act on. An operator's explicit
                // `--abandon-candidate` is the one exception the
                // real run keeps, since it's the only way past an
                // unproven candidate and the owning routes pass no
                // such flag; that abandonment launches nothing, and
                // the relaunch after it meets the fence again, so
                // its plan blocks too while saying what the flag
                // still does.
                let stranger = self
                    .refuse_stranger_journals(
                        "revive",
                        &[agent_name],
                        own_restart,
                        Some(agent_name),
                        None,
                    )
                    .err();
                let blocked = |reason: String| {
                    let mut plan = self.revive_plan_document(&old, "blocked", &reason, None);
                    plan["transaction_phase"] = json!(journal.phase);
                    plan
                };
                let fenced = |error: AgentError, action: &str| {
                    self.named_switch_refusal(error, agent_name, &old.token, action, own_restart)
                        .to_string()
                };
                if let Some(check) = self.abandonable(&journal)? {
                    // Abandonment leaves the old record untouched (#1603
                    // agentctl-orphaned-harness), so its explicit fresh
                    // mark is the relaunch's durable pin. The dead
                    // candidate's own id is not: a discovered or
                    // auto-fresh relaunch plans again.
                    let fresh = fresh_revive(&old)
                        .map(|(session, _)| NativeSession::new(&old.harness, &session, "asserted"));
                    let live = matches!(check, CandidateCheck::Live(_)) && abandon_candidate;
                    let abandon = match (check, abandon_candidate) {
                        (CandidateCheck::Dead(evidence), _)
                        | (CandidateCheck::NotOurs(evidence), _)
                        | (CandidateCheck::Unproven(evidence), true) => Some(format!(
                            "the interrupted revive's candidate is abandoned ({evidence}): \
                             the attempt is kept as evidence and the agent launches again"
                        )),
                        (CandidateCheck::Live(evidence), true) => Some(format!(
                            "the interrupted revive's candidate is not abandoned: {evidence}"
                        )),
                        (CandidateCheck::Unproven(evidence), false) => {
                            self.failed_candidate_pane(&journal)?.map(|pane| {
                                format!(
                                    "the interrupted revive's candidate is abandoned \
                                     ({evidence}; its launch failed in pane {pane}, which \
                                     this revive opened and closes): the attempt is kept as \
                                     evidence and the agent launches again"
                                )
                            })
                        }
                        _ => None,
                    };
                    let mut plan = match (abandon, stranger) {
                        (Some(reason), _) if live => blocked(reason),
                        (Some(_), Some(error)) if abandon_candidate => blocked(format!(
                            "`--abandon-candidate` marks the interrupted revive's candidate \
                             failed and keeps the attempt as evidence, and the relaunch \
                             after it then refuses: {}",
                            fenced(error, "a bare revive")
                        )),
                        (Some(_), Some(error)) => blocked(fenced(error, ABANDON_AND_RELAUNCH)),
                        (Some(reason), None) => {
                            self.revive_plan_document(&old, "revive", &reason, fresh.as_ref())
                        }
                        (None, Some(error)) => blocked(fenced(error, "a bare revive")),
                        (None, None) => self.pending_revive_plan(&journal, &old, &stopped),
                    };
                    plan["transaction_phase"] = json!(journal.phase);
                    self.note_owed_switch_journal_beside(&old, &mut plan, own_restart);
                    return Ok((plan, None));
                }
                if abandon_candidate {
                    return Err(fail(format!(
                        "the interrupted revive of {agent_name:?} is past launching ({}); it has \
                         no candidate to abandon",
                        journal.phase
                    )));
                }
                if let Some(error) = stranger {
                    let mut plan = blocked(fenced(error, "a bare revive"));
                    // Restore reads this row, so the owed handoff
                    // rides it in notes as well as in the reason.
                    self.note_owed_switch_journal_beside(&old, &mut plan, own_restart);
                    return Ok((plan, None));
                }
                let mut plan = self.pending_revive_plan(&journal, &old, &stopped);
                self.note_owed_switch_journal_beside(&old, &mut plan, own_restart);
                return Ok((plan, None));
            }
            if abandon_candidate {
                return Err(fail(format!(
                    "agent {agent_name:?} has no interrupted revive candidate to abandon"
                )));
            }
            let record = self.read_record(agent_name)?;
            if expected_token.is_some_and(|value| !token_matches(value, &record.token)) {
                return Err(fail("agent was replaced before revive"));
            }
            // The plan says what the real revive would refuse, in
            // every liveness: restore and `revive --all` act on
            // this row, and a live skip or a dead revive here let
            // a restore mark the lane fresh, or simply walk past
            // the handoff it still owed. Exactly the caller's
            // journal stands beside the question; `own_journal`
            // only fences the debt shortcut, and a plain restart
            // owns a journal without owning a switch.
            if let Some(reason) = self.switch_journal_refusal_beside(
                &record.name,
                &record.token,
                "a bare revive",
                own_restart,
            ) {
                return Ok((
                    self.revive_plan_document(&record, "blocked", &reason, None),
                    None,
                ));
            }
            if record.lifecycle != "running" {
                return Ok((
                    self.revive_plan_document(
                        &record,
                        "skip",
                        "record lifecycle is not running",
                        None,
                    ),
                    None,
                ));
            }
            if self.revive_liveness(&record) == ProcessLiveness::Alive {
                let mut plan = self.revive_plan_document(
                    &record,
                    "skip",
                    "recorded harness process is alive",
                    None,
                );
                if let Some(slot_owner) = self.live_slot_owner(&record, None) {
                    plan["slot_owner"] = slot_owner;
                }
                return Ok((plan, None));
            }
            if let Err(error) =
                self.refuse_stranger_journals("revive", &[agent_name], own_restart, None, None)
            {
                return Ok((
                    self.revive_plan_document(&record, "blocked", &error.to_string(), None),
                    None,
                ));
            }
            return Ok((
                match self.preflight_revive(&record, startup_timeout, planned) {
                    Ok((launch, _proof)) => {
                        // An auto-fresh id this plan minted is not the
                        // one a real revive would mint (#1603
                        // agentctl-orphaned-harness), and the record it
                        // was minted for names no usable conversation, so the
                        // row names none.
                        let mut plan = self.revive_plan_document(
                            &record,
                            "revive",
                            "recorded harness is dead and recovery policy is verified",
                            (!launch.ephemeral_native).then_some(&launch.native),
                        );
                        if let Some(report) = self.planned_profile_refresh(&record) {
                            plan["profile_refresh"] = report;
                        }
                        plan
                    }
                    Err(error) => {
                        self.revive_plan_document(&record, "blocked", &error.to_string(), None)
                    }
                },
                None,
            ));
        }
        let _name = self.lock(agent_name)?;
        let _identity = self.identity_lock()?;
        // The nonce's second check, under this revive's own locks: the
        // harness wait, slot recycle and `queue_first` held no lifecycle
        // lock, and a cancel there could let a delegate land a report
        // under the old generation.
        if let Some((nonce, token)) = &round.departure {
            if !self.departure_stands(nonce, token)? {
                return Ok((
                    json!({"__revive_round": "mismatch",
                    "reason": "the departure marker was cancelled between the exit and the revive"}),
                    None,
                ));
            }
        }
        let pending = journals(&self.registry)?
            .into_iter()
            .find(|journal| journal.name == agent_name);
        if pending.is_some() && round.judged_no_journal {
            // A journal appeared in the transaction gap, so the round
            // restarts its whole judgement and meets that journal
            // without a transaction next time, a plain revive and a
            // severing replace alike.
            return Ok((
                json!({"__revive_round": "mismatch",
                "reason": "a revive journal appeared during the evicted-token transaction"}),
                None,
            ));
        }
        if let Some(mut journal) = pending {
            // Only under the locks is the phase certain. An active old
            // record beside a ready journal returns to the loop in its
            // resume form; no active record mid-publication finishes
            // without preparing anybody, and a published candidate
            // still owes its cleanup and debt, so both fall through.
            if round.form == Some(RoundForm::Ordinary)
                && self
                    .read_record(agent_name)
                    .is_ok_and(|r| r.token == journal.old_token)
            {
                return Ok((json!({"__revive_round": "resume"}), None));
            }
            if expected_token.is_some_and(|value| !token_matches(value, &journal.old_token)) {
                return Err(fail("agent was replaced before revive"));
            }
            let (old, _) = stopped_artifact(&self.registry, &journal)?;
            if recorded_only && !has_recorded_conversation(&old) {
                return Err(fail(
                    "no recorded native session; recorded-only revive refuses discovery",
                ));
            }
            let old_path = self.directory(agent_name)?;
            let old_path = if fs::symlink_metadata(&old_path).is_ok()
                && self.read_record(agent_name)?.token == journal.old_token
            {
                old_path
            } else {
                self.registry
                    .join("archive")
                    .join(format!("{}-{}", journal.name, journal.old_token))
            };
            let queue = queue_locks_at(&old_path)?;
            let pane = self.pane_lock(&journal.proof.pane_id)?;
            // Judged whole before anything mutates, the failed
            // pane included, because the fence's words depend on
            // what this revive would do and a refusal mayn't leave
            // a closed pane behind it.
            let check = self.abandonable(&journal)?;
            let failed_pane = match &check {
                Some(CandidateCheck::NotOurs(_)) => self.failed_candidate_pane(&journal)?,
                Some(CandidateCheck::Unproven(_)) if !abandon_candidate => {
                    self.failed_candidate_pane(&journal)?
                }
                _ => None,
            };
            let would_abandon = match (&check, abandon_candidate) {
                (Some(CandidateCheck::Dead(_) | CandidateCheck::NotOurs(_)), _) => true,
                (Some(CandidateCheck::Unproven(_)), true) => true,
                (Some(CandidateCheck::Unproven(_)), false) => failed_pane.is_some(),
                _ => false,
            };
            if !abandon_candidate {
                // The pending branch fenced nothing at all, so a
                // bare revive finished or abandoned a switch's,
                // replace's, or restart's revive journal and left
                // the owning operation to discover a lane it didn't
                // relaunch. This revive owns its revive journal and
                // the restart journal its caller named, a crash copy
                // of that operation included, and the journal's own
                // rerun may therefore finish or abandon the
                // candidate under it. A departure stays deliberate
                // here too: a severing replace owns its marker and
                // checked the nonce above, and a bare revive
                // supersedes one, with the debt amendment clearing
                // the old set. An explicit `--abandon-candidate` is
                // the one exception, since it's the only way past an
                // unproven candidate and the owning routes pass no
                // such flag: abandoning launches nothing, and the
                // minting round after it fences the stranger again,
                // so the operator reruns the owning route. Automatic
                // abandonment earns no such pass, because nobody
                // asked this revive to end the attempt.
                self.refuse_stranger_journals(
                    "revive",
                    &[agent_name],
                    own_restart,
                    Some(agent_name),
                    None,
                )
                .map_err(|error| {
                    self.named_switch_refusal(
                        error,
                        agent_name,
                        &journal.old_token,
                        if would_abandon {
                            ABANDON_AND_RELAUNCH
                        } else {
                            "a bare revive"
                        },
                        own_restart,
                    )
                })?;
            }
            let abandoned = match check {
                Some(CandidateCheck::Dead(evidence)) => {
                    Some(self.abandon_revive(&journal, &evidence, abandon_candidate)?)
                }
                // The pane holds a different harness or conversation than
                // the candidate's. A pane this revive opened itself is
                // closed first (the wrong runtime there is this attempt's
                // own launch); any other pane is foreign and never
                // touched (#1138).
                Some(CandidateCheck::NotOurs(evidence)) => {
                    let evidence = match failed_pane {
                        Some(pane) => {
                            self.client.close_pane(&pane)?;
                            format!("{evidence}; pane {pane}, which this revive opened, was closed")
                        }
                        None => evidence,
                    };
                    Some(self.abandon_revive(&journal, &evidence, abandon_candidate)?)
                }
                Some(CandidateCheck::Unproven(evidence)) if abandon_candidate => {
                    Some(self.abandon_revive(&journal, &evidence, true)?)
                }
                Some(CandidateCheck::Unproven(evidence)) => match failed_pane {
                    // The launch reported that its harness never
                    // came up, no pinned harness process is alive
                    // and Herdr sees no agent there, so whatever
                    // still runs in the pane is this attempt's own
                    // (#920). Closing it ends that, which makes the
                    // attempt as dead as #899's dead candidates.
                    Some(pane) => {
                        self.client.close_pane(&pane)?;
                        Some(self.abandon_revive(
                            &journal,
                            &format!(
                                "{evidence}; its launch failed and its harness never came \
                                 up in pane {pane}, which this revive opened, so that \
                                 pane was closed"
                            ),
                            false,
                        )?)
                    }
                    None => None,
                },
                Some(CandidateCheck::Live(evidence)) if abandon_candidate => {
                    return Err(fail(format!(
                        "the interrupted revive candidate of {agent_name:?} is not abandoned: \
                         {evidence}; `agentctl revive {agent_name}` verifies and publishes a live \
                         candidate"
                    )));
                }
                None if abandon_candidate => {
                    return Err(fail(format!(
                        "the interrupted revive of {agent_name:?} is past launching ({}); it has \
                         no candidate to abandon",
                        journal.phase
                    )));
                }
                _ => None,
            };
            let Some(abandoned) = abandoned else {
                let (mut result, finished) = self.finish_revive(&mut journal, &old, own_restart)?;
                // Every guard drops before the amendment, which comes
                // back in global order. Holding lifecycle while waiting
                // for designation would deadlock against an org write
                // queued behind this revive.
                drop((pane, queue, _identity, _name));
                self.amend_after_finish(agent_name, &mut result, own_restart);
                return Ok((result, finished));
            };
            // The attempt is out of the way. The outcome carries the
            // abandoned evidence back to the loop, which clears
            // `abandon_candidate` and restarts the whole judgement
            // rather than only rerunning the transaction.
            drop((pane, queue, _identity, _name));
            return Ok((
                json!({"__revive_round": "abandoned", "evidence": abandoned}),
                None,
            ));
        }
        if abandon_candidate {
            return Err(fail(format!(
                "agent {agent_name:?} has no interrupted revive candidate to abandon"
            )));
        }
        let record = self.read_record(agent_name)?;
        if expected_token.is_some_and(|value| !token_matches(value, &record.token)) {
            return Err(fail("agent was replaced before revive"));
        }
        // A minting round compares pins, always. The transaction
        // hands them back whether or not anything evicted, so no
        // pins here means this record wasn't the one it judged — it
        // appeared in the gap, or a resume round's journal went
        // away under it. Nothing mints on a judgement made about
        // somebody else either way, but no pins isn't a mismatch:
        // the loop judges the record ordinarily in this same round
        // rather than repeating a resume form that could only meet
        // the same missing pins again.
        match &round.pins {
            Some(pins) if Self::evicted_pins_stand(&record, pins) => {}
            Some(_) => {
                return Ok((
                    json!({"__revive_round": "mismatch",
                    "reason": "the record changed after the evicted-token transaction judged it"}),
                    None,
                ));
            }
            None => {
                return Ok((
                    json!({"__revive_round": "unjudged",
                    "reason": "no evicted-token transaction judged this record, so this \
                               round won't mint from it"}),
                    None,
                ));
            }
        }
        if recorded_only && !has_recorded_conversation(&record) {
            return Err(fail(
                "no recorded native session; recorded-only revive refuses discovery",
            ));
        }
        // Every journal this mint doesn't own, under lifecycle and
        // identity. The loose switch reader this replaces let an
        // ordinary exiting journal, a same-harness handoff owing slot
        // and rename work, a malformed document, and a second journal
        // beside the first all through. A departure isn't fenced:
        // the candidate carries a new token and the debt amendment
        // clears the old set, which is what bringing a lane back
        // means.
        self.refuse_stranger_journals("revive", &[agent_name], own_restart, None, None)
            .map_err(|error| {
                self.named_switch_refusal(
                    error,
                    agent_name,
                    &record.token,
                    "a bare revive",
                    own_restart,
                )
            })?;
        let (plan, proof) = self.preflight_revive(&record, startup_timeout, planned)?;
        let pinned = self.pinned_agent_directory(agent_name)?;
        let original = self.record_bytes(&pinned)?;
        let snapshot: AgentRecord =
            match nested::decode_bytes(&original, &pinned.path.join("agent.json")) {
                Some(record) => record?,
                None => serde_json::from_slice(&original)
                    .map_err(|_| fail("invalid revive source record"))?,
            };
        if snapshot != record {
            return Err(fail("revive source record changed during preflight"));
        }
        // The fresh candidate carries its rejudged edge, so the check
        // runs before the journal exists, in a brief cap-leaf scope
        // taken before the queue and pane locks rather than under them.
        // The finished stamp drops with it; the park rides raw.
        let carrier = self.rejudged_revive_carrier(&record)?;
        let _queue = self.queue_locks(agent_name)?;
        let _pane = self.pane_lock(&proof.pane_id)?;
        if self.record_bytes(&pinned)? != original
            || self.revive_liveness(&record) != ProcessLiveness::Dead
            || self.revive_proof(
                &record,
                Some(reproof_session(&record, &proof, &plan.native.value)),
            )? != proof
        {
            return Err(fail(
                "revive source generation or runtime changed before launch",
            ));
        }
        let destination = self
            .registry
            .join("archive")
            .join(format!("{}-{}", record.name, record.token));
        if fs::symlink_metadata(&destination).is_ok() {
            return Err(fail("revive archive already exists"));
        }
        let root = self.registry.join(".revives");
        agent::create_private_directory(&root, "revive journal directory", false, false)?;
        agent::sync_directory(&self.registry)?;
        let operation = root.join(&record.token);
        self.preserve_unlaunched_setup(
            &record,
            &operation,
            &pinned,
            &original,
            &proof,
            &plan.native.value,
            plan.fresh.as_ref(),
        )?;
        DirBuilder::new()
            .mode(0o700)
            .create(&operation)
            .map_err(|error| fail(error.to_string()))?;
        agent::sync_directory(&root)?;
        checkpoint("operation-created")?;
        let new_path = operation.join("new");
        DirBuilder::new()
            .mode(0o700)
            .create(&new_path)
            .map_err(|error| fail(error.to_string()))?;
        agent::sync_directory(&operation)?;
        checkpoint("stage-created")?;
        let new_directory = pin_directory(&new_path, agent_name)?;
        let operation_pinned = pin_directory(&operation, agent_name)?;
        let mut stopped: Value =
            serde_json::from_slice(&original).map_err(|_| fail("invalid revive source record"))?;
        stopped["lifecycle"] = json!("stopped");
        let stopped_bytes = document_bytes(&stopped)?;
        atomic_replace_bytes(&operation_pinned, "stopped.json", &stopped_bytes)
            .map_err(|error| *error.error)?;
        checkpoint("stopped-prepared")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| fail(error.to_string()))?
            .as_secs_f64();
        let new_token = new_journal_id()?;
        let mut candidate = record.clone();
        candidate.adapter = revived_adapter(&record).to_owned();
        // The new generation is a flat schema-1 record whatever form the old one had.
        candidate.nested = None;
        // Edges naming the old generation still reach the new one, and its own edges survive.
        candidate.succeed(
            &record,
            self.token_referenced(&record.token) || record.extra.contains_key("harness_switch"),
        );
        // A replace publishes its candidate already severed (#3137), so
        // no live successor ever answers to the old token during the
        // relaunch or its queue drain.
        if record
            .extra
            .get("harness_switch")
            .is_some_and(|m| m["sever_bindings"] == true)
        {
            candidate.extra.remove("former_tokens");
        }
        candidate.storage_directory = Some(StorageDirectory {
            path: new_path,
            device: new_directory.device,
            inode: new_directory.inode,
        });
        candidate.token = new_token.clone();
        candidate.created_at = now;
        candidate.lifecycle = "starting".to_owned();
        candidate.workspace_id = None;
        candidate.tab_id = None;
        candidate.pane_id = None;
        candidate.terminal_id = None;
        candidate.harness_identity = None;
        candidate.anchor_rule = None;
        candidate.custom_process_identity = None;
        candidate.foreign_shell_identity = None;
        candidate.session_agent = None;
        candidate.session_value = None;
        candidate.runtime_home = None;
        candidate.pane_reported_by_agentctl = false;
        candidate.startup_warning = None;
        candidate.effective_reasoning_effort = None;
        // #2838: no previous generation's resolved model survives the
        // relaunch; launch capture reads the harness's own record again.
        candidate.resolved_model = None;
        candidate.error = None;
        candidate.goal_delivery = None;
        candidate.goal_session_id = None;
        candidate.goal_command = None;
        candidate.goal_messages.clear();
        candidate.goal_message_id = None;
        // The plan's fresh attempt, not only a mark: an auto-fresh
        // Muse candidate staged the minted id as asserted
        // selectors, which verification then couldn't agree with
        // the selector-free launch (owner 358).
        let observed_fresh = plan.fresh.is_some()
            && !crate::harness::adapter(&candidate.harness).is_some_and(|a| a.assigns_session_id());
        candidate.resume = (!observed_fresh).then(|| plan.native.value.clone());
        candidate.native_session = (!observed_fresh)
            .then(|| NativeSession::new(&plan.native.agent, &plan.native.value, "asserted"));
        // A healed slot project (#1140) replaces the self-referential
        // recording in the new generation and its launch spec.
        if let Some(healed) = &plan.healed_slot_project {
            candidate.slot_project = Some(healed.clone());
        }
        candidate.arguments = plan.arguments;
        if let Some(refreshed) = &plan.refreshed {
            candidate.model = refreshed.model.clone();
            candidate.reasoning_effort = refreshed.reasoning_effort.clone();
            candidate.environment_names = refreshed.environment_names.clone();
        }
        // `succeed` copied the old edges back on, so the carrier the
        // cap-leaf scope judged lands after it: a pure field copy, with
        // no lock taken under the queue and pane locks.
        super::coordination::apply_carried_revive_edge(&mut candidate, &carrier);
        candidate
            .extra
            .insert("revived_from".to_owned(), json!(record.token));
        // The fresh conversation is this generation's own; its next revive resumes it.
        candidate.extra.remove(FRESH_REVIVE);
        let previous_label = record
            .launch_spec
            .as_ref()
            .and_then(|spec| spec["workspace_label"].as_str().map(str::to_owned));
        candidate.launch_spec = Some(launch_spec::build(launch_spec::SpecFields {
            source: "revive",
            captured_at: now,
            harness: &candidate.harness,
            executable: plan.relay_executable.as_deref(),
            argv: &candidate.arguments,
            cwd: &candidate.cwd,
            profile: candidate.profile.as_deref(),
            environment_names: &candidate.environment_names,
            slot: candidate.slot.as_deref(),
            slot_project: candidate.slot_project.as_deref(),
            slot_isolation: candidate.slot_isolation.as_deref(),
            slot_path: candidate.slot_path.as_deref(),
            slot_checkout_alias: candidate.slot_checkout_alias.as_deref(),
            workspace_label: previous_label.as_deref(),
            native_session: (!observed_fresh).then_some((&plan.native.value, "asserted")),
        })?);
        if candidate.args_override.is_some() {
            if let Some(spec) = candidate
                .launch_spec
                .as_mut()
                .and_then(|spec| spec.as_object_mut())
            {
                spec.insert(
                    "schema".to_owned(),
                    Value::String(launch_spec::SCHEMA_SET.to_owned()),
                );
            }
        }
        // The candidate sits in this operation's staged directory,
        // and a switch or restart journal may already reserve the
        // name when this revive is its relaunch. Every later
        // candidate write below stands under the revive journal
        // itself, so they all take the owner form for the same
        // reason; none of them touches another lane's record.
        self.save_as_owner(&candidate)?;
        checkpoint("candidate-prepared")?;
        let mut journal = Journal {
            unknown: Default::default(),
            expected_bytes: Vec::new(),
            schema: SCHEMA.to_owned(),
            name: agent_name.to_owned(),
            old_token: record.token.clone(),
            new_token,
            phase: "launching".to_owned(),
            started_at: now,
            old_directory_device: pinned.device,
            old_directory_inode: pinned.inode,
            new_directory_device: new_directory.device,
            new_directory_inode: new_directory.inode,
            old_record_sha256: digest(&original),
            stopped_record_sha256: digest(&stopped_bytes),
            ready_record_sha256: None,
            proof,
            fresh: plan.fresh.clone(),
        };
        self.write_revive_journal(None, &mut journal)?;
        checkpoint("launching")?;
        let exclusion = CensusExclusion::new(&record, &journal.proof);
        if let Err(error) = self.launch(
            &mut candidate,
            &plan.options,
            plan.project_workspace.as_deref(),
            plan.slot_command.as_deref(),
            plan.relay_command.as_deref(),
            Some(&exclusion),
        ) {
            candidate.lifecycle = "launch_failed".to_owned();
            candidate.error = Some(if plan.options.environment.is_empty() {
                error.to_string()
            } else {
                format!(
                    "launch failed with profile environment ({}); details omitted from status",
                    launch_failure_class(&error.to_string())
                )
            });
            self.save_as_owner(&candidate)?;
            return Err(fail(format!("revive launch of {agent_name:?} is incomplete; staged artifacts and journal retained; inspect the candidate before rerunning `agentctl revive {agent_name}`")));
        }
        checkpoint("launched")?;
        self.verify_candidate(&candidate, &record, &journal.proof, journal.fresh.as_ref())?;
        // Pane reuse (#744): the candidate already relaunched in the old pane,
        // so the idle-shell proof cannot be re-derived; it was proved at launch.
        let reused = candidate.pane_id.as_deref() == Some(journal.proof.pane_id.as_str());
        let proof_stands = reused || {
            let current = self.revive_proof(&record, None)?;
            current == journal.proof || orphan_proof_fell_back(&journal.proof, &record, &current)
        };
        if self.record_bytes(&pinned)? != original || !proof_stands {
            return Err(fail(
                "revive source changed after candidate launch; journal retained",
            ));
        }
        let before = journal.clone();
        journal.ready_record_sha256 = Some(digest(&self.record_bytes(&new_directory)?));
        journal.phase = "ready".to_owned();
        self.write_revive_journal(Some(&before), &mut journal)?;
        checkpoint("ready")?;
        let (mut result, finished) = self.finish_revive(&mut journal, &record, own_restart)?;
        drop((_pane, _queue, _identity, _name));
        self.amend_after_finish(agent_name, &mut result, own_restart);
        Ok((result, finished))
    }

    /// Carry the archived queue into the new generation (#1413): pending items move with
    /// their ids and `queued_at` order, expired or cancelled items are set aside in the new
    /// `cancelled/` with their reason, in-flight items (outcome unknown) are quarantined in
    /// the new `failed/` as possibly submitted, and already-failed items stay failed.
    ///
    /// The caller still holds the old queue's locks, and the new queue's
    /// delivery lock stands for the whole carry, so no drain can read a
    /// half-copied item. A rerun after a crash finds its own earlier
    /// carry standing and reports it as carried again, rather than
    /// calling it a duplicate and losing it from the drain's account.
    /// `fresh` says the new conversation isn't the old one: its pending
    /// delivery-order items are set aside as superseded, because the old
    /// teaching mustn't hold or teach this conversation, while a resumed
    /// conversation keeps them, since it still hasn't been taught. A
    /// dependent whose slash was processed before the carry keeps its
    /// order whole; processed items don't carry, and a missing dependency
    /// releases it. `brief` names this conversation's own replace
    /// brief and its barrier sequence: it's the one delivery-order
    /// item a fresh carry mustn't supersede, and a copy an older
    /// build queued as an ordinary prompt takes its barrier as it
    /// carries, pending and failed alike. A tombstone comes over
    /// only when the new queue still gives it work, or when neither
    /// queue has seen its identifier: the carry itself settles most
    /// of what a tombstone named, and copying it anyway left a
    /// spent tombstone no drain could clear.
    fn carry_over_queue(
        &self,
        agent_name: &str,
        archive: &Path,
        fresh: bool,
        orientation_id: Option<&str>,
        brief: Option<(&str, u32)>,
    ) -> Result<QueueCarry> {
        use agent_queue::queue::QueueDirectories;
        let old_root = archive.join("queue");
        let old = QueueDirectories::new(&old_root);
        let new_root = self.queue(agent_name)?;
        let new = agent_queue::queue::prepare(&new_root)?;
        let _delivery = agent::lock_managed_queue(&new_root)?;
        let now = agent_queue::queue::unix_seconds();
        let mut carry = QueueCarry::default();
        let row = |document: &serde_json::Map<String, Value>, id: &str, lane: &str| {
            let text = document.get("text").and_then(Value::as_str).unwrap_or("");
            json!({
                "id": id,
                "sender": crate::failed_digest::sender_of(document, text),
                "first_line": crate::failed_digest::first_line_of(text),
                "lane": lane,
            })
        };
        let ordered = |document: &serde_json::Map<String, Value>, id: &str| {
            let mut document = document.clone();
            if brief.is_some_and(|(brief_id, _)| brief_id == id) {
                document.insert(
                    agent_queue::queue::DELIVERY_ORDER.to_owned(),
                    json!({"kind": "barrier", "sequence": brief.unwrap().1}),
                );
                for key in [
                    agent_queue::queue::NOT_AFTER,
                    "pacing_tier",
                    "pacing_reason",
                    "pacing_owed_since",
                    "pacing_entry_count",
                ] {
                    document.remove(key);
                }
            }
            document
        };
        // A fresh carry supersedes the old conversation's ordering
        // items in every phase it would otherwise copy. A failed
        // barrier keeps holding its queue, so copying the old
        // teaching's failure whole would hold this conversation
        // behind a barrier nobody minted for it.
        let supersedes = |document: &serde_json::Map<String, Value>, id: &str| {
            fresh
                && document.contains_key(agent_queue::queue::DELIVERY_ORDER)
                && !brief.is_some_and(|(brief_id, _)| brief_id == id)
        };
        let supersede =
            |document: &serde_json::Map<String, Value>, id: &str, lane: &str| -> Result<Value> {
                agent_queue::queue::prepare_lane(&new_root, &new.cancelled)?;
                let detail = match orientation_id {
                    Some(new_teaching) => format!(
                        "superseded by {new_teaching}: a fresh conversation gets its \
                     own teaching, so the old delivery order doesn't hold it"
                    ),
                    None => "superseded by the fresh conversation's own first \
                         prompt, so the old delivery order doesn't hold it"
                        .to_owned(),
                };
                let mut aside = document.clone();
                aside.insert("delivery_state".to_owned(), json!("cancelled"));
                aside.insert("cancel_reason".to_owned(), json!("superseded"));
                aside.insert("cancel_detail".to_owned(), json!(detail.clone()));
                if let Some(new_teaching) = orientation_id {
                    aside.insert(
                        agent_queue::queue::SUPERSEDED_BY.to_owned(),
                        json!(new_teaching),
                    );
                }
                aside.insert("cancelled_at".to_owned(), json!(now));
                aside.insert("archived_by_revive".to_owned(), json!(true));
                let target = new.cancelled.join(format!("{id}.json"));
                if !target.exists()
                    && agent_queue::queue::message_state(&new_root, id)
                        .map(|state| state.is_none())
                        .unwrap_or(false)
                {
                    agent::atomic_json(&target, &Value::Object(aside))?;
                }
                let mut archived_row = row(document, id, lane);
                archived_row["reason"] = json!("superseded");
                archived_row["detail"] = json!(detail);
                Ok(archived_row)
            };
        // Already-failed items stay failed, with their original sidecar.
        // The dated archives an acknowledgement moves filings to carry
        // their barriers and this conversation's brief too, in the
        // same-named directory: acknowledging a digest is tidying, so
        // it mustn't drop a hold the gate still ranks, and a judged
        // brief only the archive held would otherwise read as missing
        // to the switch rerun, which would queue it again. Ordinary
        // acknowledged failures have no force left and stay forensic.
        // `failed/` wins a duplicated id, and a release stamp rides
        // inside the document, so a cancel still releases afterwards.
        let mut failed_seen: BTreeSet<String> = BTreeSet::new();
        for (index, directory) in agent_queue::queue::failed_directories(&old)
            .into_iter()
            .enumerate()
        {
            let acknowledged = index > 0;
            let Ok(paths) = agent_queue::queue::json_paths(&directory) else {
                continue;
            };
            for path in paths {
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                if !failed_seen.insert(id.to_owned()) {
                    continue;
                }
                let Ok(document) = agent_queue::queue::load_message(&path) else {
                    continue;
                };
                if id.starts_with(crate::failed_digest::DIGEST_ID_PREFIX)
                    || document.get(crate::failed_digest::DIGEST_FLAG) == Some(&Value::Bool(true))
                {
                    continue;
                }
                let is_brief = brief.is_some_and(|(brief_id, _)| brief_id == id);
                if acknowledged
                    && !is_brief
                    && agent_queue::queue::delivery_barrier_rank(&document, id).is_none()
                {
                    continue;
                }
                if supersedes(&document, id) {
                    carry.archived.push(supersede(&document, id, "failed")?);
                    continue;
                }
                let target_directory = if acknowledged {
                    let name = directory
                        .file_name()
                        .expect("a dated archive has a directory name");
                    let target = new_root.join(name);
                    agent_queue::queue::prepare_lane(&new_root, &target)?;
                    target
                } else {
                    new.failed.clone()
                };
                let target = target_directory.join(format!("{id}.json"));
                // A copy already standing in the new queue is this
                // carry's own earlier attempt, or a brief the finish
                // found there; a second copy would split the id.
                if !target.exists() && standing_queue_item(&new_root, id)?.is_none() {
                    agent::atomic_json(&target, &Value::Object(ordered(&document, id)))?;
                    let sidecar = PathBuf::from(format!("{}.error", path.display()));
                    if sidecar.exists() {
                        let _ = fs::copy(
                            &sidecar,
                            PathBuf::from(format!("{}.error", target.display())),
                        );
                    }
                }
                let mut archived_row = row(&document, id, "failed");
                archived_row["reason"] = json!("failed");
                archived_row["detail"] =
                    json!("already failed before revive; kept failed, never replayed");
                carry.archived.push(archived_row);
            }
        }
        // In-flight items may have been typed into the old pane: uncertain, never retyped.
        if let Ok(paths) = agent_queue::queue::json_paths(&old.inflight) {
            for path in paths {
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let Ok(document) = agent_queue::queue::load_message(&path) else {
                    continue;
                };
                if supersedes(&document, id) {
                    carry.archived.push(supersede(&document, id, "inflight")?);
                    continue;
                }
                let target = new.failed.join(format!("{id}.json"));
                if !target.exists() {
                    agent::atomic_json(&target, &Value::Object(ordered(&document, id)))?;
                    agent_queue::queue::failed_metadata(
                        &target,
                        "possibly_submitted",
                        "archived by revive, outcome unknown: the prompt was in flight to the \
                         old pane and may have been typed; it is never replayed",
                    )?;
                }
                let mut uncertain_row = row(&document, id, "inflight");
                uncertain_row["reason"] = json!("uncertain");
                uncertain_row["detail"] = json!(
                    "in flight to the old pane; outcome unknown, reported and never replayed"
                );
                carry.uncertain.push(uncertain_row.clone());
                carry.archived.push(uncertain_row);
            }
        }
        // Pending items, oldest first: deliverable ones are copied in, the rest set aside.
        // The lanes are walked directly (not through the merged pending order) so one
        // unreadable lane directory cannot silently drop the other lane's items.
        let mut pending: Vec<PathBuf> = Vec::new();
        for directory in [&old.inbox, &old.inbox_v2] {
            if let Ok(paths) = agent_queue::queue::json_paths(directory) {
                pending.extend(paths);
            }
        }
        pending.sort_by_key(|path| {
            let queued_at = agent_queue::queue::load_message(path)
                .ok()
                .and_then(|document| {
                    document
                        .get("queued_at")
                        .and_then(Value::as_f64)
                        .map(|seconds| seconds.to_bits())
                });
            (queued_at.is_none(), queued_at.unwrap_or(0), path.clone())
        });
        {
            for path in pending {
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let lane = if path.parent() == Some(old.inbox_v2.as_path()) {
                    "inbox.v2"
                } else {
                    "inbox"
                };
                let Ok(document) = agent_queue::queue::load_message(&path) else {
                    let target = new.failed.join(format!("{id}.json"));
                    if !target.exists() {
                        let _ = fs::copy(&path, &target);
                        agent_queue::queue::failed_metadata(
                            &target,
                            "invalid_message",
                            "archived by revive, not delivered: the queued item could not be read",
                        )?;
                    }
                    carry.archived.push(json!({
                        "id": id, "sender": "unknown", "first_line": "", "lane": lane,
                        "reason": "invalid", "detail": "queued item could not be read",
                    }));
                    continue;
                };
                if let Some((reason, detail)) = agent_queue::queue::set_aside_reason(
                    &old,
                    id,
                    &document,
                    agent_queue::queue::now_millis(),
                ) {
                    agent_queue::queue::prepare_lane(&new_root, &new.cancelled)?;
                    let mut aside = document.clone();
                    aside.insert("delivery_state".to_owned(), json!("cancelled"));
                    aside.insert("cancel_reason".to_owned(), json!(reason));
                    aside.insert("cancel_detail".to_owned(), json!(detail));
                    aside.insert("cancelled_at".to_owned(), json!(now));
                    aside.insert("archived_by_revive".to_owned(), json!(true));
                    let target = new.cancelled.join(format!("{id}.json"));
                    if !target.exists() {
                        agent::atomic_json(&target, &Value::Object(aside))?;
                    }
                    let mut archived_row = row(&document, id, lane);
                    archived_row["reason"] = json!(reason);
                    archived_row["detail"] = json!(detail);
                    carry.archived.push(archived_row);
                    continue;
                }
                if supersedes(&document, id) {
                    carry.archived.push(supersede(&document, id, lane)?);
                    continue;
                }
                let target_directory =
                    if lane == "inbox.v2" && !brief.is_some_and(|(brief_id, _)| brief_id == id) {
                        agent_queue::queue::prepare_lane(&new_root, &new.inbox_v2)?;
                        &new.inbox_v2
                    } else {
                        &new.inbox
                    };
                let target = target_directory.join(format!("{id}.json"));
                match agent_queue::queue::message_state(&new_root, id) {
                    // This carry's own earlier attempt, found by a rerun
                    // after a crash inside the journal, or an item a bare
                    // drain already settled: it's carried either way, and
                    // the report judges it from where it stands.
                    Ok(Some(
                        agent_queue::queue::MessageState::Pending
                        | agent_queue::queue::MessageState::Inflight
                        | agent_queue::queue::MessageState::Processed,
                    )) => {
                        carry.carried.push(row(&document, id, lane));
                        continue;
                    }
                    Ok(Some(_)) => {
                        let mut archived_row = row(&document, id, lane);
                        archived_row["reason"] = json!("duplicate");
                        archived_row["detail"] = json!(
                            "the new queue already holds this id settled; the archived \
                             copy was not replayed"
                        );
                        carry.archived.push(archived_row);
                        continue;
                    }
                    _ => {}
                }
                if !target.exists() {
                    agent::atomic_json(&target, &Value::Object(ordered(&document, id)))?;
                }
                carry.carried.push(row(&document, id, lane));
            }
        }
        // Items already set aside in the old queue stay set aside, with their reason.
        if let Ok(paths) = agent_queue::queue::json_paths(&old.cancelled) {
            for path in paths {
                let Some(id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let Ok(document) = agent_queue::queue::load_message(&path) else {
                    continue;
                };
                let target = new.cancelled.join(format!("{id}.json"));
                if !target.exists() {
                    agent_queue::queue::prepare_lane(&new_root, &new.cancelled)?;
                    agent::atomic_json(&target, &Value::Object(document.clone()))?;
                }
                let mut archived_row = row(&document, id, "cancelled");
                archived_row["reason"] = document
                    .get("cancel_reason")
                    .cloned()
                    .unwrap_or_else(|| json!("cancelled"));
                archived_row["detail"] = document
                    .get("cancel_detail")
                    .cloned()
                    .unwrap_or_else(|| json!("set aside before revive"));
                carry.archived.push(archived_row);
            }
        }
        // Processed items don't carry, with one exception: this
        // conversation's own replace brief. The switch journal
        // still stands beside it, and a rerun that couldn't find
        // the brief in the new queue would queue a delivered task
        // again. It keeps its document whole, barrier or not.
        if let Some((id, _)) = brief {
            let path = old.processed.join(format!("{id}.json"));
            if path.is_file() && standing_queue_item(&new_root, id)?.is_none() {
                let document = agent_queue::queue::load_message(&path).map_err(|error| {
                    fail(format!(
                        "the delivered replace brief ({id}) can't be carried: {error}"
                    ))
                })?;
                agent_queue::queue::prepare_lane(&new_root, &new.processed)?;
                agent::atomic_json(
                    &new.processed.join(format!("{id}.json")),
                    &Value::Object(document.clone()),
                )?;
                carry.carried.push(row(&document, id, "processed"));
            }
        }
        // A tombstone comes over only when the new queue still
        // gives it work — a live copy it stops, or a barrier filing
        // whose release it records — or when neither queue has seen
        // its identifier, since a tombstone for an id not yet
        // arrived keeps its force here. Judging the new queue alone
        // would resurrect the rest as unknown ones: a processed
        // item doesn't carry, and neither does an ordinary
        // acknowledged failure. Everything else the loops above
        // have already settled, and copying its tombstone beside
        // the cancelled or failed copy they just made left an
        // orphan no drain had an item to clear it with.
        if let Ok(paths) = agent_queue::queue::json_paths(&old.cancel) {
            for path in paths {
                let Ok(id) = agent_queue::queue::message_id_from_path(&path) else {
                    continue;
                };
                use agent_queue::queue::TombstoneState;
                let keeps_its_force = match agent_queue::queue::tombstone_state(&new, &id) {
                    TombstoneState::Live | TombstoneState::FailedBarrier => true,
                    TombstoneState::Unknown => {
                        agent_queue::queue::tombstone_state(&old, &id) == TombstoneState::Unknown
                    }
                    TombstoneState::Spent => false,
                };
                if !keeps_its_force {
                    continue;
                }
                let target = new
                    .cancel
                    .join(path.file_name().expect("listed path has filename"));
                if !target.exists() {
                    agent_queue::queue::prepare_lane(&new_root, &new.cancel)?;
                    let _ = fs::copy(&path, &target);
                }
            }
        }
        // An older build's carry may already have poisoned this
        // queue, and declining to copy wouldn't remove what's
        // standing. The delivery lock still stands, so the rerun
        // heals it here.
        agent_queue::queue::sweep_spent_tombstones(&new)?;
        Ok(carry)
    }

    /// The independent check of `journal`'s candidate (#899), or `None` when the attempt is past
    /// launching or its old generation is no longer the active record: only a revive interrupted
    /// while launching, before anything was published, can be abandoned.
    fn abandonable(&self, journal: &Journal) -> Result<Option<CandidateCheck>> {
        if journal.phase != "launching" || journal.ready_record_sha256.is_some() {
            return Ok(None);
        }
        let active = optional_record_at(&self.directory(&journal.name)?, &journal.name)?;
        if !active.is_some_and(|(pinned, record, _)| {
            record.token == journal.old_token
                && same_journal_directory(pinned.inode, journal.old_directory_inode)
        }) {
            return Ok(None);
        }
        let stage_path = operation_directory(&self.registry, journal).join("new");
        let (pinned, candidate, _) = read_record_at(&stage_path, &journal.name)?;
        if candidate.token != journal.new_token
            || !same_journal_directory(pinned.inode, journal.new_directory_inode)
        {
            return Err(fail("staged revive generation changed"));
        }
        self.check_candidate(&candidate).map(Some)
    }

    /// Whether a harness can be running for `candidate`: its pinned process alive, or Herdr
    /// seeing an agent in its pane, is live; its pane gone, or holding only an idle shell with
    /// no child process, is dead; anything else is unproven, including a candidate that recorded
    /// no pane, since a harness it started before recording one cannot be checked.
    fn check_candidate(&self, candidate: &AgentRecord) -> Result<CandidateCheck> {
        let identity = if candidate.anchors_with_harness_identity() {
            candidate.harness_anchor()
        } else {
            candidate.custom_process_identity.as_ref()
        };
        if let Some(identity) = identity {
            if self.client.process_liveness(identity) == ProcessLiveness::Alive {
                return Ok(CandidateCheck::Live(format!(
                    "its {} process {} is alive",
                    candidate.harness, identity.pid
                )));
            }
        }
        let Some(pane) = candidate.pane_id.as_deref() else {
            return Ok(CandidateCheck::Unproven(
                "the candidate recorded no pane, so a harness it may have started cannot be \
                 checked"
                    .to_owned(),
            ));
        };
        if !self.client.panes()?.iter().any(|row| row.pane_id == pane) {
            return Ok(CandidateCheck::Dead(format!("its pane {pane} is gone")));
        }
        if let Ok(info) = self.client.pane_info(pane) {
            if let Some(kind) = info.agent.clone() {
                // An unanchored candidate can never be verified against
                // whatever runs here; when that runtime is provably a
                // different harness or conversation it is not the
                // candidate's at all (#1138).
                if candidate_unanchored(candidate) {
                    if let Some(evidence) = foreign_pane_evidence(candidate, &info, pane) {
                        return Ok(CandidateCheck::NotOurs(evidence));
                    }
                }
                return Ok(CandidateCheck::Live(format!(
                    "Herdr reports {kind} running in its pane {pane}"
                )));
            }
        }
        if self.client.pane_is_idle_shell(pane)? {
            return Ok(CandidateCheck::Dead(format!(
                "its pane {pane} holds only an idle shell with no child process, so no harness \
                 runs there; the pane is left open"
            )));
        }
        Ok(CandidateCheck::Unproven(format!(
            "its pane {pane} runs a process agentctl cannot identify as a harness or an idle shell"
        )))
    }

    /// The pane of a candidate whose launch failed, when this revive opened
    /// that pane itself (#920 revive-repeat-incomplete), read-only. A
    /// candidate relaunched in the old pane is never closed: that pane is
    /// the old generation's. The caller closes it only once every fence
    /// has passed, so a refusal can't leave a closed pane behind it.
    fn failed_candidate_pane(&self, journal: &Journal) -> Result<Option<String>> {
        let stage_path = operation_directory(&self.registry, journal).join("new");
        let (_, candidate, _) = read_record_at(&stage_path, &journal.name)?;
        let Some(pane) = candidate.pane_id.as_deref() else {
            return Ok(None);
        };
        // `starting` counts too (#1138): a revive killed mid-launch (a boot
        // is exactly that) never lived to stamp `launch_failed`.
        if !matches!(candidate.lifecycle.as_str(), "launch_failed" | "starting")
            || pane == journal.proof.pane_id
        {
            return Ok(None);
        }
        let opened_here = self.client.panes()?.iter().any(|row| {
            row.pane_id == pane
                && Some(&row.tab_id) == candidate.tab_id.as_ref()
                && Some(&row.workspace_id) == candidate.workspace_id.as_ref()
        });
        Ok(opened_here.then(|| pane.to_owned()))
    }

    /// Mark `journal`'s attempt failed (#899): its journal and operation directory move, whole,
    /// into `.revives/.abandoned/TOKEN-SECONDS/` beside `abandoned.json`, which records the
    /// evidence and whether the operator asked (`explicit`). The old generation and its queue
    /// are untouched, so the next revive launches as if the attempt had never begun.
    fn abandon_revive(&self, journal: &Journal, evidence: &str, explicit: bool) -> Result<Value> {
        let root = self.registry.join(".revives");
        let parent = root.join(ABANDONED);
        agent::create_private_directory(&parent, "abandoned revive directory", false, false)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| fail(error.to_string()))?;
        let destination = parent.join(format!("{}-{}", journal.old_token, now.as_secs()));
        agent::create_private_directory(&destination, "abandoned revive attempt", false, false)?;
        let mut record = json!({
            "name": journal.name,
            "old_token": journal.old_token,
            "new_token": journal.new_token,
            "phase": journal.phase,
            "started_at": journal.started_at,
            "abandoned_at": now.as_secs_f64(),
            "explicit": explicit,
            "evidence": evidence,
        });
        agent::atomic_json(&destination.join("abandoned.json"), &record)?;
        let moved = |from: PathBuf, to: PathBuf| {
            fs::rename(&from, &to).map_err(|error| {
                fail(format!(
                    "cannot move {} into {}: {error}",
                    display_token_shapes(&from.display().to_string()),
                    display_token_shapes(&to.display().to_string())
                ))
            })
        };
        // The journal goes first: if the second move fails, the operation directory is left as
        // orphaned set-up, which the next revive inspects before it launches.
        moved(
            root.join(format!("{}.json", journal.old_token)),
            destination.join("journal.json"),
        )?;
        moved(
            operation_directory(&self.registry, journal),
            destination.join("operation"),
        )?;
        agent::sync_directory(&destination)?;
        agent::sync_directory(&root)?;
        record["kept_at"] = json!(destination);
        Ok(record)
    }

    /// Anchor a launch-failed revive candidate whose harness still runs in the candidate's own
    /// pane, as `launch` anchors one that passed its readiness check: the pinned custom process
    /// must still be the pane's foreground program, or a native harness Herdr reports there is
    /// pinned now. Returns whether the candidate is anchored; nothing changes otherwise.
    fn reanchor_failed_candidate(&self, candidate: &mut AgentRecord) -> Result<bool> {
        let Some(pane) = candidate.pane_id.clone() else {
            return Ok(false);
        };
        let Ok(info) = self.client.pane_info(&pane) else {
            return Ok(false);
        };
        if Some(&info.workspace_id) != candidate.workspace_id.as_ref() || info.terminal_id.is_none()
        {
            return Ok(false);
        }
        // The conversation the pane reports, as `launch` records it, and only the requested one.
        let mut reported = candidate.clone();
        if reported.capture_native_session(&info).is_err() {
            return Ok(false);
        }
        reported.session_agent.clone_from(&info.session_agent);
        reported.session_value.clone_from(&info.session_value);
        if candidate.anchors_with_harness_identity() {
            if info.agent.as_deref() != Some(candidate.harness.as_str()) {
                return Ok(false);
            }
            let mut anchored = reported;
            if self.anchor_fresh(&mut anchored, info.terminal_id).is_err()
                || anchored.harness_anchor().is_none()
            {
                return Ok(false);
            }
            *candidate = anchored;
            return Ok(true);
        }
        let Some(identity) = candidate.custom_process_identity.clone() else {
            return Ok(false);
        };
        if self
            .client
            .verify_custom_harness(&pane, &candidate.harness, Some(&identity))
            .is_err()
        {
            return Ok(false);
        }
        reported.terminal_id = info.terminal_id;
        *candidate = reported;
        Ok(true)
    }

    fn finish_revive(
        &self,
        journal: &mut Journal,
        old: &AgentRecord,
        // Exactly the restart journal the caller claimed and the
        // stranger fence exempted, if any. A replace's brief lives
        // there, and nowhere else may supply it.
        own_restart: Option<&Path>,
    ) -> Result<(Value, Option<FinishedQueue>)> {
        let (_, stopped) = stopped_artifact(&self.registry, journal)?;
        let mut active_path = self.directory(&journal.name)?;
        let archive_path = self
            .registry
            .join("archive")
            .join(format!("{}-{}", journal.name, journal.old_token));
        let stage_path = operation_directory(&self.registry, journal).join("new");
        let active = match fs::symlink_metadata(&active_path) {
            Ok(_) => Some(read_record_at(&active_path, &journal.name)?),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(fail(error.to_string())),
        };
        let already_published = active
            .as_ref()
            .is_some_and(|(_, record, _)| record.token == journal.new_token);
        if already_published {
            match fs::symlink_metadata(&stage_path) {
                Ok(_) => return Err(fail(
                    "published revive still has a conflicting staged generation; journal retained",
                )),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(fail(error.to_string())),
            }
        }
        if !already_published {
            let (staged, mut candidate, mut staged_bytes) =
                read_record_at(&stage_path, &journal.name)?;
            if !same_journal_directory(staged.inode, journal.new_directory_inode)
                || candidate.token != journal.new_token
            {
                return Err(fail("staged revive generation changed"));
            }
            // A launch whose readiness check failed after its harness started (#920: a Muse
            // idle at its editor whose header had scrolled off) leaves a candidate with no
            // terminal anchor, so it could never be verified. When the harness still runs in
            // the candidate's own pane, anchor it now as the launch would have.
            if candidate.lifecycle == "launch_failed"
                && candidate.terminal_id.is_none()
                && self.reanchor_failed_candidate(&mut candidate)?
            {
                candidate.storage_directory = Some(StorageDirectory {
                    path: stage_path.clone(),
                    device: staged.device,
                    inode: staged.inode,
                });
                self.save_as_owner(&candidate)?;
                staged_bytes = artifact_bytes(&staged, "agent.json")?;
            }
            // A candidate interrupted before it anchored, whose harness
            // still lives in its pane on the recorded session, is pinned
            // and published instead of blocking forever (#1934); every
            // other unverifiable candidate keeps the refusal.
            if let Err(error) =
                self.verify_candidate(&candidate, old, &journal.proof, journal.fresh.as_ref())
            {
                // Pinning re-proves pane, harness and session before it
                // changes anything, and verification runs again after
                // it; only an unpinned candidate may attempt it.
                if Self::candidate_unpinned(&candidate)
                    && self.pin_live_candidate(&mut candidate, old).is_ok()
                {
                    candidate.storage_directory = Some(StorageDirectory {
                        path: stage_path.clone(),
                        device: staged.device,
                        inode: staged.inode,
                    });
                    self.save_as_owner(&candidate)?;
                    staged_bytes = artifact_bytes(&staged, "agent.json")?;
                    self.verify_candidate(&candidate, old, &journal.proof, journal.fresh.as_ref())
                        .map_err(|_| error)?;
                } else {
                    return Err(fail(format!(
                        "interrupted revive candidate is not independently verified; refusing another launch; no automatic relaunch; journal and diagnostics retained at {}; use `agentctl revive {} --dry-run` and `agentctl revive {}`; if the candidate never started, `agentctl revive {} --abandon-candidate` marks it failed and launches again (refused while a harness runs for it)",
                        display_token_shapes(&stage_path.join("agent.json").display().to_string()), journal.name, journal.name, journal.name
                    )));
                }
            }
            if candidate.lifecycle != "running" {
                if journal.ready_record_sha256.is_some() {
                    return Err(fail(
                        "ready revive candidate lifecycle changed; journal retained",
                    ));
                }
                candidate.lifecycle = "running".to_owned();
                candidate.error = None;
                candidate.storage_directory = Some(StorageDirectory {
                    path: stage_path.clone(),
                    device: staged.device,
                    inode: staged.inode,
                });
                self.save_as_owner(&candidate)?;
                staged_bytes = artifact_bytes(&staged, "agent.json")?;
            }
            if journal.ready_record_sha256.is_none() {
                let before = journal.clone();
                journal.ready_record_sha256 = Some(digest(&staged_bytes));
                journal.phase = "ready".to_owned();
                self.write_revive_journal(Some(&before), journal)?;
            }
            if journal.ready_record_sha256.as_deref() != Some(&digest(&staged_bytes)) {
                return Err(fail("verified revive candidate record changed"));
            }
            if let Some((pinned, record, bytes)) = active {
                if record.token != journal.old_token
                    || !same_journal_directory(pinned.inode, journal.old_directory_inode)
                {
                    return Err(fail(
                        "active agent generation changed before revive publication",
                    ));
                }
                let hash = digest(&bytes);
                if hash != journal.old_record_sha256 && hash != journal.stopped_record_sha256 {
                    return Err(fail("original revive record changed before retirement"));
                }
                if hash == journal.old_record_sha256 {
                    let mut logical: Value = serde_json::from_slice(&bytes)
                        .map_err(|_| fail("invalid original revive record"))?;
                    logical["lifecycle"] = json!("stopped");
                    if logical
                        != serde_json::from_slice::<Value>(&stopped)
                            .map_err(|_| fail("invalid stopped revive record"))?
                    {
                        return Err(fail(
                            "prepared stopped record differs from original recovery metadata",
                        ));
                    }
                }
                // Pane reuse (#744): the candidate already relaunched in this pane,
                // so the idle-shell proof cannot be re-derived; it was proved at launch.
                // An orphan candidate that failed its proof falls back to the
                // missing proof (#2882): no snapshot of its changed pane.
                let reused = candidate.pane_id.as_deref() == Some(journal.proof.pane_id.as_str());
                let fell_back = !reused && {
                    let current = self.revive_proof(old, None)?;
                    if current != journal.proof
                        && !orphan_proof_fell_back(&journal.proof, old, &current)
                    {
                        return Err(fail("original idle shell proof changed before retirement"));
                    }
                    orphan_proof_fell_back(&journal.proof, old, &current)
                };
                if journal.proof.kind == "idle_shell" && !reused && !fell_back {
                    let text = self.bounded_terminal_text(&journal.proof.pane_id)?;
                    let output = document_bytes_with_limit(
                        &json!({ "text":text, "captured_at":journal.started_at,
                            "pane_id":journal.proof.pane_id, "retirement_shell_identity":journal.proof.shell,
                        }),
                        MAX_SNAPSHOT_BYTES,
                    )?;
                    atomic_replace_bytes(&pinned, "output.json", &output)
                        .map_err(|error| *error.error)?;
                }
                if self.record_bytes(&pinned)? != bytes
                    || (!reused && {
                        let current = self.revive_proof(old, None)?;
                        current != journal.proof
                            && !orphan_proof_fell_back(&journal.proof, old, &current)
                    })
                {
                    return Err(fail("revive source changed immediately before retirement"));
                }
                atomic_replace_bytes(&pinned, "agent.json", &stopped)
                    .map_err(|error| *error.error)?;
                checkpoint("stopped")?;
                agent::create_private_directory(
                    &self.registry.join("archive"),
                    "agent archive",
                    false,
                    false,
                )?;
                self.publish_pinned_directory(&pinned, &archive_path, &stopped)?;
                checkpoint("archived")?;
            } else {
                let (archived, record, bytes) = read_record_at(&archive_path, &journal.name)?;
                if record.token != journal.old_token
                    || bytes != stopped
                    || !same_journal_directory(archived.inode, journal.old_directory_inode)
                {
                    return Err(fail(
                        "revive archive does not contain the proved old generation",
                    ));
                }
            }
            self.verify_candidate(&candidate, old, &journal.proof, journal.fresh.as_ref())?;
            // The old generation has left its directory, so the new one is published in layout 2
            // whichever layout the old one used (#593 registry-agents-subdir).
            self.prepare_layout()?;
            active_path = self.directory(&journal.name)?;
            publish_candidate(&staged, &active_path, &staged_bytes)?;
            checkpoint("published")?;
        }
        let (active, mut candidate, bytes) = read_record_at(&active_path, &journal.name)?;
        if candidate.token != journal.new_token
            || !same_journal_directory(active.inode, journal.new_directory_inode)
            || journal.ready_record_sha256.as_deref() != Some(&digest(&bytes))
        {
            return Err(fail("published revive generation changed"));
        }
        let (archived, archived_record, archive_bytes) =
            read_record_at(&archive_path, &journal.name)?;
        if archived_record.token != journal.old_token
            || archive_bytes != stopped
            || !same_journal_directory(archived.inode, journal.old_directory_inode)
        {
            return Err(fail("published revive has no exact stopped archive"));
        }
        if journal.phase != "published" {
            let before = journal.clone();
            journal.phase = "published".to_owned();
            self.write_revive_journal(Some(&before), journal)?;
        }
        // Pane reuse (#744): the candidate relaunched in the old idle shell, so the
        // pane and tab stay; the old presentation proof no longer describes them.
        let reused = candidate.pane_id.as_deref() == Some(journal.proof.pane_id.as_str());
        let current = if reused {
            journal.proof.clone()
        } else {
            self.revive_proof(old, None)?
        };
        // An adopted agent's pane was never agentctl's to close, even as an idle shell.
        // Nor does cleanup close through a read-snapshotting client
        // or outside the record's own workspace (#2882): the pane is
        // left standing, as the restore sweep leaves its gated
        // closes, rather than acted on through snapshot reads or in
        // a foreign workspace.
        let keep_pane = reused
            || (old.is_foreign() && current.kind != "missing")
            || (current.kind != "missing"
                && (self.client.snapshots_reads()
                    || old.workspace_id.as_deref() != Some(journal.proof.workspace_id.as_str())));
        if current.kind != "missing" && !keep_pane {
            if current != journal.proof {
                return Err(fail(
                    "stale pane shell generation changed; revive cleanup journal retained",
                ));
            }
            self.client.close_pane(&journal.proof.pane_id).map_err(|_| fail(format!("revive published but stale pane close is uncertain; rerun `agentctl revive {} --expected-token {}`", journal.name, token_marker(&journal.old_token))))?;
            checkpoint("closed")?;
            // The closed pane must no longer prove present (#2882): a
            // fresh proof naming another orphan candidate is the
            // non-chosen duplicate restore's sweep and tidy own. A
            // fresh proof naming the old recorded pane refuses too:
            // the recorded seat proves present again, so the stale
            // presentation cleanup guards is not gone.
            let after_close = self.revive_proof(old, None)?;
            if after_close.kind != "missing"
                && (after_close.pane_id == journal.proof.pane_id
                    || old.pane_id.as_deref() == Some(after_close.pane_id.as_str()))
            {
                return Err(fail(
                    "stale pane closure is not verified; revive journal retained",
                ));
            }
        }
        let panes = self.client.panes()?;
        validate_census(&panes)?;
        // A restored entry proved gone (#2662) leaves its pane and tab objects in the
        // census with no process behind them: exactly that pane item, in its recorded
        // tab, does not count as the tab reappearing (lifecycle paths close panes,
        // never whole tabs). Any other appearance — the pane under a different tab, a
        // sibling in the tab — still does. By cleanup the name sits on the candidate,
        // so the live proof is gone with it; the journal recorded it at preflight.
        let gone_entry = journal.proof.gone_entry || self.recorded_pane_gone_entry(old);
        let tab_closed = !panes.iter().any(|pane| {
            pane.tab_id == journal.proof.tab_id
                && !(gone_entry
                    && pane.pane_id == journal.proof.pane_id
                    && pane.tab_id == journal.proof.tab_id)
        });
        // A missing proof already proves the recorded pane absent
        // (#2882): panes a surviving recorded tab still holds are
        // replacement panes for restore's sweep and tidy, not the
        // stale presentation revive cleanup guards.
        if !tab_closed && !keep_pane && current.kind != "missing" {
            return Err(fail(
                "stale revive tab reappeared during cleanup; journal retained",
            ));
        }
        if artifact_bytes(&active, "agent.json")? != bytes {
            return Err(fail("published revive record changed during cleanup"));
        }
        if artifact_bytes(&archived, "agent.json")? != stopped {
            return Err(fail(
                "old revive archive changed during cleanup; journal retained",
            ));
        }
        let root = pin_directory(&self.registry.join(".revives"), &journal.name)?;
        if artifact_bytes(&root, &format!("{}.json", journal.old_token))? != journal.expected_bytes
        {
            return Err(fail("revive journal changed before cleanup completion"));
        }
        // A journal an older build wrote names no fresh start, but
        // its stopped record still carries an explicit mark; only an
        // old auto-fresh attempt stays unrecognised, as it was. The
        // candidate still has to agree, since a published candidate
        // skips verification and a resumed one mustn't be taught.
        let fresh = journal
            .fresh
            .clone()
            .or_else(|| fresh_start_for_candidate(old, &candidate));
        // The queue work, inside the journal and under the locks the
        // caller still holds (owner 358). Queueing the teaching after
        // the journal went lost it to any crash or slow pane in
        // between, and a send couldn't queue it at all for a paused
        // lane; carrying out there had the same hole, with no lock on
        // either queue. Here an enqueue or carry failure propagates
        // and leaves the journal standing, so the rerun finishes the
        // work instead of finding nothing to revisit. The new queue's
        // binding and delivery locks are taken while the old pane lock
        // stands, which can't cycle: the lifecycle lock excludes every
        // managed drain of either queue, and a bare drain yields its
        // pane when delivery is held. The journal decides the
        // teaching, never the caller. A replace's brief carries
        // its orientation under the new name, so this mustn't queue
        // a generic barrier under the old name beside it, whoever
        // the fence let finish the journal; every other fresh start
        // gets the generic teaching here.
        let mut orientation: Option<(String, Option<String>)> = None;
        let mut orientation_gap: Option<String> = None;
        let mut brief_order: Option<(String, u32)> = None;
        if let Some(fresh_start) = fresh.as_ref() {
            let new_queue = self.queue(&candidate.name)?;
            if fresh_start.reason == "replace" {
                // Exactly the journal this caller claimed, never the
                // loose switch reader. The revive already fenced
                // strangers under these locks, exempting only
                // `own_restart`, so a bare revive or a restore that
                // reaches here beside a standing switch journal was
                // refused before it could finish anything, and the
                // loose reader could still supply a brief the fence
                // never judged: it skips what it can't parse, takes
                // the first match, and matches another lane's planned
                // replace when this lane is its new name. An ordinary
                // restart's own journal holds no brief, and no journal
                // at all is the gone-journal case below.
                let switch = own_restart
                    .and_then(|path| fs::read(path).ok())
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                    .filter(|doc| {
                        doc.get("harness_switch").is_some_and(Value::is_object)
                            && restart_journal_names_lane(doc, &candidate.name)
                    });
                let brief_id = fresh_start.brief_id.clone().or_else(|| {
                    switch
                        .as_ref()
                        .and_then(|doc| doc["replace"]["message_id"].as_str().map(str::to_owned))
                });
                let prompt = switch
                    .as_ref()
                    .and_then(|doc| doc["replace"]["brief"].as_str().map(str::to_owned));
                let taught_name = switch
                    .as_ref()
                    .and_then(|doc| doc["replace"]["new_name"].as_str().map(str::to_owned))
                    .unwrap_or_else(|| candidate.name.clone());
                match (brief_id, prompt) {
                    (Some(id), Some(prompt)) => {
                        // Both queues, because a crash may have left
                        // the brief in the archive, in an earlier
                        // carry, or in neither. Either copy has to
                        // be this journal's brief, by text and order.
                        let archive_queue = archive_path.join("queue");
                        let in_new = standing_queue_item(&new_queue, &id)?;
                        let in_archive = standing_queue_item(&archive_queue, &id)?;
                        for item in [&in_new, &in_archive].into_iter().flatten() {
                            Self::judge_standing_brief(item, &id, &prompt)?;
                        }
                        let delivered = [&in_new, &in_archive]
                            .into_iter()
                            .flatten()
                            .any(|(state, _)| *state == agent::QueueMessageState::Processed);
                        let legacy = !brief_carries_orientation(&prompt);
                        if legacy && delivered {
                            orientation_gap = Some(LEGACY_REPLACE_ORIENTATION_GAP.to_owned());
                            // The carry still brings the delivered
                            // brief over: a copy only the archive
                            // holds would read as missing to the
                            // switch rerun, which would queue the
                            // task a second time.
                            brief_order = Some((id, 1));
                        } else {
                            if legacy {
                                // An older build's brief hasn't been
                                // delivered yet, so it can still take
                                // a teaching barrier in front of it.
                                orientation = Some((
                                    self.queue_orientation_barrier(
                                        &candidate,
                                        &new_queue,
                                        &fresh_start.session,
                                        &taught_name,
                                    )?,
                                    None,
                                ));
                            }
                            let sequence = u32::from(legacy);
                            if in_new.is_none() && in_archive.is_none() {
                                self.ensure_replace_brief(
                                    &candidate,
                                    &new_queue,
                                    &fresh_start.session,
                                    &prompt,
                                    &id,
                                    &taught_name,
                                )?;
                            }
                            brief_order = Some((id, sequence));
                        }
                    }
                    (Some(id), None) => {
                        // The journal names the brief but the switch
                        // journal that held its text is gone. A brief
                        // this journal named carries its orientation
                        // by construction, so the carry still orders
                        // it instead of superseding it.
                        brief_order = Some((id, 0));
                    }
                    _ => {
                        orientation_gap = Some(
                            "this replace journal names no brief and no switch journal \
                             stands beside it, so the fresh conversation's teaching \
                             couldn't be proved or ordered; the lane should run \
                             `agentctl orientation` itself before its verdicts are \
                             relied on"
                                .to_owned(),
                        );
                    }
                }
            } else {
                let id = orientation_message_id(&fresh_start.session);
                let notice_id = fresh_start
                    .notice
                    .as_ref()
                    .map(|_| fresh_notice_message_id(&fresh_start.session));
                let text = self.orientation_for_record(&candidate, &candidate.name, false);
                let orientation_stamps = self.barrier_stamps(&candidate, 0);
                let notice_stamps = self.barrier_stamps(&candidate, 1);
                // The two barriers aren't the same kind of prompt.
                // The teaching carries no task, so it mayn't clear
                // a finished stamp or prove contact where the
                // carried queue holds nothing but notices.
                let mut items = vec![agent::InternalQueueItem {
                    id: &id,
                    text: &text,
                    stamps: &orientation_stamps,
                    kind: agent::SendKind::Orientation,
                }];
                if let (Some(notice), Some(notice_id)) =
                    (fresh_start.notice.as_deref(), notice_id.as_deref())
                {
                    // The auto-fresh explanation, right behind the
                    // teaching. Both are barriers, because carried items
                    // keep their old queued_at and timestamps would type
                    // the old work into an untaught conversation.
                    // The notice is a brief all the same, exactly
                    // as restore's fresh prompt and a switch brief
                    // are: it tells the lane to continue its
                    // previous task from the repository state, so
                    // it's real work even where the carried queue
                    // is empty.
                    items.push(agent::InternalQueueItem {
                        id: notice_id,
                        text: notice,
                        stamps: &notice_stamps,
                        kind: agent::SendKind::Brief,
                    });
                }
                agent::queue_internal_items(&self.target(&candidate)?, &new_queue, &items)
                    .map_err(|error| {
                        fail(format!(
                            "the fresh conversation's teaching couldn't be queued, so the \
                             revive journal stands for a rerun: {error}"
                        ))
                    })?;
                // The pair is judged whole before anything writes: an
                // exact standing copy counts as done, an operator's
                // cancel too, and a failed or mismatched one errors
                // above with this journal standing, so no queue carries
                // in behind a teaching nobody has answered. The replace
                // brief differs on purpose, because its switch journal
                // still stands to judge the phase it keeps.
                orientation = Some((id, notice_id));
            }
            checkpoint("orientation-queued")?;
        }
        let carry = self
            .carry_over_queue(
                &journal.name,
                &archive_path,
                fresh.is_some(),
                orientation.as_ref().map(|(id, _)| id.as_str()),
                brief_order
                    .as_ref()
                    .map(|(id, sequence)| (id.as_str(), *sequence)),
            )
            .map_err(|error| {
                fail(format!(
                    "the old queue couldn't be carried, so the revive journal stands \
                     for a rerun: {error}"
                ))
            })?;
        if let Some((id, sequence)) = &brief_order {
            // An earlier carry may have copied the brief before it
            // carried a barrier; the standing copy takes it now.
            stamp_queue_barrier(&self.queue(&journal.name)?, id, *sequence)?;
        }
        checkpoint("queue-carried")?;
        // The debt is the last step before the journal unlinks. A ready
        // journal pins its candidate by digest, ready journals from an
        // older build included, so the edge and designation amendment
        // can't happen inside it; a crash between this write and the
        // unlink yields to the journal, and the rerun writes the same
        // debt again.
        self.owe_revive_debt(journal, old)?;
        checkpoint("revive-debt")?;
        let file_name = CString::new(format!("{}.json", journal.old_token))
            .map_err(|_| fail("invalid revive journal name"))?;
        if unsafe { libc::unlinkat(root.file.as_raw_fd(), file_name.as_ptr(), 0) } != 0 {
            return Err(fail("cannot remove completed revive journal"));
        }
        root.file
            .sync_all()
            .map_err(|error| fail(error.to_string()))?;
        Self::verify_pinned_agent_directory(&root)?;
        candidate.storage_directory = None;
        if reused {
            // Record the reuse for wrkslots' owner classification (#744, #777).
            let previous_pid = old
                .harness_identity
                .as_ref()
                .map(|identity| identity.pid)
                .or_else(|| old.custom_process_identity.as_ref().map(|i| i.pid));
            let current_pid = candidate
                .harness_identity
                .as_ref()
                .map(|identity| identity.pid)
                .or_else(|| candidate.custom_process_identity.as_ref().map(|i| i.pid));
            let current = (
                candidate.pane_id.clone(),
                candidate.terminal_id.clone(),
                current_pid,
            );
            super::record_reanchor(
                &mut candidate,
                (
                    Some(journal.proof.pane_id.clone()),
                    journal.proof.terminal_id.clone(),
                    previous_pid,
                ),
                current,
                "reuse",
            );
            // The journal is gone by now, but a restart journal
            // that asked for this revive still reserves the name
            // until its own handoff finishes.
            self.save_as_owner(&candidate)?;
        }
        let mut result = self.status_record(&candidate)?;
        result["revived"] = json!(true);
        if let Some(report) = Self::profile_refresh_report(old, &candidate) {
            result["profile_refresh"] = report;
        }
        result["previous_token"] = json!(journal.old_token);
        result["archive"] = json!(archive_path);
        result["pane_closed"] = json!(!keep_pane);
        result["tab_closed"] = json!(tab_closed);
        // Bind the new harness as the slot's owner, as restart does (#1130
        // restore-slot-rebind): a refusal is reported owed, never raised, so
        // the revive still succeeds. Non-slot revives gain no key.
        if candidate.slot.is_some() {
            // The caller holds the lifecycle and identity locks,
            // and the ranked lifecycle lock isn't reentrant, so
            // the public command would wait on itself here. A
            // restart journal that asked for this revive may also
            // still reserve the name.
            result["slot_owner"] = match self.rebind_slot_as_owner(&journal.name) {
                Ok(_) => json!("transferred"),
                Err(error) => json!({"owed": error.to_string()}),
            };
        }
        Ok((
            result,
            Some(FinishedQueue {
                fresh,
                orientation,
                orientation_gap,
                brief_id: brief_order.map(|(id, _)| id),
                carry,
            }),
        ))
    }

    /// Snapshot names and tokens, then recover independent eligible generations in order.
    pub fn revive_all(&self, dry_run: bool, startup_timeout: Duration) -> Result<Value> {
        if startup_timeout.is_zero() || startup_timeout > Duration::from_secs(300) {
            return Err(fail("startup timeout must be between 0 and 300 seconds"));
        }
        let mut generations = BTreeMap::new();
        let mut unreadable = Vec::new();
        if self.registry.exists() {
            agent::validate_private_directory(&self.registry, "agent registry", false)?;
            for name in self.registered_names()? {
                // One corrupt record doesn't lose the whole run, and
                // it doesn't lose its debt either: the debt rows below
                // keep it standing with the finding named, and this
                // lane gets its own blocked row beside them.
                match self.read_record_for_scan(&name) {
                    Ok(Some(record)) => {
                        generations.insert(name, record.token);
                    }
                    Ok(None) => {}
                    Err(error) => unreadable.push(json!({"name": name, "action": "blocked",
                        "reason": format!("the record couldn't be read: {error}")})),
                }
            }
        }
        for journal in journals(&self.registry)? {
            generations.insert(journal.name, journal.old_token);
        }
        unreadable.retain(|row| {
            row["name"]
                .as_str()
                .is_none_or(|name| !generations.contains_key(name))
        });
        // Debts run before the name plans, keyed by published token and
        // independently of any dry plan's error: an archived or renamed
        // record becomes a blocked row rather than a plan carrying a
        // debt, and reviving the current name first could mint a second
        // journal beside the old debt. A standing journal still wins
        // inside the amendment, and a dry run reports every debt
        // without touching it.
        let mut agents = self.settle_revive_debts(dry_run)?;
        agents.extend(unreadable);
        let mut revived = 0;
        let mut blocked = agents
            .iter()
            .filter(|row| row["action"] == "blocked")
            .count();
        for (name, expected) in generations {
            let outcome = (|| -> Result<Value> {
                let plan = self.revive(&name, true, Some(&expected), startup_timeout)?;
                if !dry_run && matches!(plan["action"].as_str(), Some("revive" | "recover")) {
                    self.revive(&name, false, Some(&expected), startup_timeout)
                } else {
                    Ok(plan)
                }
            })();
            match outcome {
                Ok(value) => {
                    if value["revived"] == true {
                        revived += 1;
                    }
                    if value["action"] == "blocked" {
                        blocked += 1;
                    }
                    agents.push(value);
                }
                Err(error) => {
                    blocked += 1;
                    let record = self.read_record(&name).ok();
                    agents.push(record.as_ref().map_or_else(|| json!({"name":name,"token":expected,"action":"blocked","reason":error.to_string()}), |record| self.revive_plan_document(record, "blocked", &error.to_string(), None)));
                }
            }
        }
        Ok(json!({"dry_run":dry_run,"agents":agents,"revived":revived,"blocked":blocked}))
    }
}

fn queue_locks_at(directory: &Path) -> Result<Vec<agent_queue::fsio::HeldLock>> {
    let queue = directory.join("queue");
    if !queue.exists() {
        return Ok(Vec::new());
    }
    agent::validate_private_directory(&queue, "old revive queue", false)?;
    let mut held = Vec::new();
    for name in [".delivery.lock", ".binding.lock"] {
        let path = queue.join(name);
        let file = agent::open_private_lock(&path, "old revive queue lock")?;
        let guard = agent_queue::fsio::lock_exclusive_blocking(file, &path, name)
            .map_err(|error| fail(error.to_string()))?;
        held.push(guard);
    }
    Ok(held)
}

fn staging_artifact_name(name: &str, artifact: &str) -> bool {
    let Some(suffix) = name.strip_prefix(&format!(".{artifact}-recovery-")) else {
        return false;
    };
    let parts: Vec<_> = suffix.split('-').collect();
    let decimal =
        |value: &str| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
    match parts.as_slice() {
        [pid, uuid] => decimal(pid) && journal_id_pattern(uuid),
        [pid, nanoseconds, attempt] => decimal(pid) && decimal(nanoseconds) && decimal(attempt),
        _ => false,
    }
}

/// Read entries through the pinned descriptor, including failures rather than guessing a census.
#[cfg(target_os = "linux")]
fn directory_names(pinned: &PinnedAgentDirectory) -> Result<BTreeSet<String>> {
    ManagedAgents::<HerdrClient>::verify_pinned_agent_directory(pinned)?;
    // Opening '.' gives an independent directory offset while preserving the pinned generation.
    let descriptor = unsafe {
        libc::openat(
            pinned.file.as_raw_fd(),
            c".".as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
        )
    };
    if descriptor < 0 {
        return Err(fail("cannot read pinned revive directory"));
    }
    let stream = unsafe { libc::fdopendir(descriptor) };
    if stream.is_null() {
        unsafe {
            libc::close(descriptor);
        }
        return Err(fail("cannot read pinned revive directory"));
    }
    let result = (|| -> Result<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        loop {
            // readdir uses the calling thread's errno to distinguish an error from EOF.
            unsafe {
                *libc::__errno_location() = 0;
            }
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                if io::Error::last_os_error().raw_os_error() != Some(0) {
                    return Err(fail("pinned revive directory census failed"));
                }
                break;
            }
            let name = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) }
                .to_str()
                .map_err(|_| fail("revive directory entry is not UTF-8"))?;
            if matches!(name, "." | "..") {
                continue;
            }
            if !names.insert(name.to_owned()) {
                return Err(fail("pinned revive directory census is ambiguous"));
            }
        }
        Ok(names)
    })();
    let closed = unsafe { libc::closedir(stream) };
    if closed != 0 {
        return Err(fail("cannot close pinned revive directory census"));
    }
    ManagedAgents::<HerdrClient>::verify_pinned_agent_directory(pinned)?;
    result
}

#[cfg(not(target_os = "linux"))]
fn directory_names(_pinned: &PinnedAgentDirectory) -> Result<BTreeSet<String>> {
    Err(fail(
        "revive setup recovery requires a supported pinned directory census",
    ))
}

fn publish_candidate(
    pinned: &PinnedAgentDirectory,
    destination: &Path,
    bytes: &[u8],
) -> Result<()> {
    let source_path = pinned
        .path
        .parent()
        .ok_or_else(|| fail("staged revive source has no parent"))?;
    let destination_path = destination
        .parent()
        .ok_or_else(|| fail("revive destination has no parent"))?;
    let source = ManagedAgents::<HerdrClient>::pinned_parent_directory(
        source_path,
        "revive operation directory",
    )?;
    let target =
        ManagedAgents::<HerdrClient>::pinned_parent_directory(destination_path, "agent registry")?;
    let destination_name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .ok_or_else(|| fail("invalid revive destination name"))?;
    if ManagedAgents::<HerdrClient>::child_directory_identity(&source.file, "new")?
        != Some((pinned.device, pinned.inode))
        || artifact_bytes(pinned, "agent.json")? != bytes
    {
        return Err(fail("staged revive changed before publication"));
    }
    rename_directory_noreplace_at(&source.file, "new", &target.file, destination_name)?;
    if ManagedAgents::<HerdrClient>::child_directory_identity(&source.file, "new")?.is_some()
        || ManagedAgents::<HerdrClient>::child_directory_identity(&target.file, destination_name)?
            != Some((pinned.device, pinned.inode))
    {
        return Err(fail(
            "revive publication result is uncertain; journal retained",
        ));
    }
    ManagedAgents::<HerdrClient>::verify_pinned_parent_directory(
        &source,
        "revive operation directory",
    )?;
    ManagedAgents::<HerdrClient>::verify_pinned_parent_directory(&target, "agent registry")?;
    source
        .file
        .sync_all()
        .map_err(|error| fail(error.to_string()))?;
    target
        .file
        .sync_all()
        .map_err(|error| fail(error.to_string()))?;
    Ok(())
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// `record` with its launch policy rebuilt from its profile's current definition (#1023
    /// agentctl-restart-profile-refresh): model, reasoning effort, environment names, and a launch
    /// spec whose argv is what `start --profile` would launch now. The native session, queue,
    /// token and everything else stay. The second value names each field that changed, empty
    /// when the record already matches. Refused for a record with no profile, or a profile that
    /// now names another harness or mode, or an agentcloud profile: those need a new start.
    pub(super) fn refreshed_from_profile(
        &self,
        record: &AgentRecord,
    ) -> Result<(AgentRecord, Vec<&'static str>)> {
        let profile_name = record.profile.as_deref().ok_or_else(|| {
            fail(format!(
                "agent {:?} was not started from a launch profile, so there is none to refresh from",
                record.name
            ))
        })?;
        fs::canonicalize(&record.cwd)
            .map_err(|_| fail("recorded starting directory is unavailable"))?;
        let root = self.configuration_root_for_record(record, false)?;
        let (_, profiles) = crate::profiles::load_profiles(&root, false)?;
        let profile = profiles.get(profile_name).ok_or_else(|| {
            fail(format!(
                "launch profile {profile_name:?} is no longer defined"
            ))
        })?;
        if profile.harness != record.harness
            || profile.mode != record.mode
            || profile.cloud.is_some()
        {
            return Err(fail(format!(
                "launch profile {profile_name:?} now names another harness or mode; stop the agent and start it again"
            )));
        }
        crate::profiles::validate_structured_harness_argument_conflicts(
            "refreshed profile",
            &record.harness,
            &profile.argv,
            profile.model.is_some(),
            profile.reasoning_effort.is_some(),
            true,
        )?;
        // Per-agent overrides win over the profile (#1396): the record is
        // the single source of truth, so a refresh never reverts a level or
        // model `set-effort`/`set-model` recorded.
        let declared_effort = record
            .reasoning_effort
            .clone()
            .or_else(|| profile.reasoning_effort.clone());
        let declared_model = record.declared_model().or_else(|| profile.model.clone());
        let mut structured =
            crate::profiles::reasoning_arguments(&record.harness, declared_effort.as_deref())?;
        // #2558: arguments set with `agentctl set` replace the profile's
        // argv here, as on every other relaunch path; the profile's
        // strict-MCP pin then applies (never doubled).
        if let Some(overridden) = &record.args_override {
            structured.extend(overridden.iter().cloned());
        } else {
            structured.extend(profile.argv.iter().cloned());
        }
        structured = self.render_relaunch_arguments(record, structured, false)?;
        // As `start` does: a Codex under a launch environment that needs it runs no login shell.
        if record.harness == "codex"
            && self
                .project_launch_env()?
                .as_ref()
                .is_some_and(crate::profiles::LaunchEnv::codex_needs_non_login_shell)
            && !structured
                .iter()
                .any(|argument| argument.contains("allow_login_shell"))
        {
            structured.extend(["-c".to_owned(), "allow_login_shell=false".to_owned()]);
        }
        let argv = harness_arguments(
            &record.harness,
            declared_model.as_deref(),
            None,
            &structured,
        )?;
        let mut names = environment_names(&profile.environment);
        // As `start` does (#1216): an ultra Muse profile carries its synthesized gate
        // name, even when the profile's env does not declare it.
        if record.harness == "muse"
            && profile.reasoning_effort.as_deref() == Some("ultra")
            && !names
                .iter()
                .any(|name| name == "MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT")
        {
            names.push("MUSE_EXPERIMENTAL_ULTRA_REASONING_EFFORT".to_owned());
            names.sort();
        }
        let old_spec = record.launch_spec.as_ref();
        // A refresh changes the launch, not the conversation's
        // provenance (#1603 agentctl-orphaned-harness): the spec's
        // copy keeps its own source, and a copy synthesized from the
        // top field keeps the top field's.
        let session = old_spec
            .and_then(|spec| {
                let native = &spec["native_session"];
                let value = native["value"].as_str()?;
                let source = native["source"]
                    .as_str()
                    .filter(|source| launch_spec::NATIVE_SOURCES.contains(source))
                    .unwrap_or("asserted");
                Some((value.to_owned(), source.to_owned()))
            })
            .or_else(|| {
                record.native_session.as_ref().map(|native| {
                    (
                        native.value.clone(),
                        if native.source == "observed" {
                            "observed".to_owned()
                        } else {
                            "asserted".to_owned()
                        },
                    )
                })
            });
        let old_argv = spec_arguments(record).unwrap_or_else(|| record.arguments.clone());
        let mut changed = Vec::new();
        if record.model_override.is_none() && record.model != profile.model {
            changed.push("model");
        }
        if record.reasoning_effort.is_none() && record.reasoning_effort != profile.reasoning_effort
        {
            changed.push("reasoning_effort");
        }
        if record.environment_names != names {
            changed.push("environment_names");
        }
        if launch_spec::same_launch_rest(&record.harness, &old_argv, &argv) {
            // Same arguments apart from the conversation selector.
        } else {
            changed.push("argv");
        }
        let mut refreshed = record.clone();
        refreshed.model = profile.model.clone();
        refreshed.reasoning_effort = declared_effort;
        refreshed.environment_names = names;
        let label = old_spec.and_then(|spec| spec["workspace_label"].as_str());
        refreshed.launch_spec = Some(launch_spec::build(launch_spec::SpecFields {
            // What the next revive launches; a source both editions already read.
            source: "revive",
            captured_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0.0, |elapsed| elapsed.as_secs_f64()),
            harness: &refreshed.harness,
            executable: old_spec.and_then(|spec| spec["executable"].as_str()),
            argv: &argv,
            cwd: &refreshed.cwd,
            profile: refreshed.profile.as_deref(),
            environment_names: &refreshed.environment_names,
            slot: refreshed.slot.as_deref(),
            slot_project: refreshed.slot_project.as_deref(),
            slot_isolation: refreshed.slot_isolation.as_deref(),
            slot_path: refreshed.slot_path.as_deref(),
            slot_checkout_alias: refreshed.slot_checkout_alias.as_deref(),
            workspace_label: label,
            native_session: session
                .as_ref()
                .map(|(value, source)| (value.as_str(), source.as_str())),
        })?);
        if refreshed.args_override.is_some() {
            if let Some(spec) = refreshed
                .launch_spec
                .as_mut()
                .and_then(|spec| spec.as_object_mut())
            {
                spec.insert(
                    "schema".to_owned(),
                    Value::String(launch_spec::SCHEMA_SET.to_owned()),
                );
            }
        }
        Ok((refreshed, changed))
    }

    /// Rewrite a stopped agent's launch policy from its profile's current definition, so the
    /// next revive launches what the profile says now, on the same conversation (#1023
    /// agentctl-restart-profile-refresh). Refused while the harness still runs (restart it
    /// with `--refresh-profile`) or while a revive is unfinished.
    pub fn refresh_profile(&self, agent_name: &str) -> Result<Value> {
        self.refresh_profile_as(agent_name, None)
    }

    /// [`Self::refresh_profile`], with `own_restart` naming exactly
    /// the journal the one caller owns over the lane: a
    /// restart refreshes between journalling `exited` and asking
    /// for its relaunch, while the named command owns nothing and
    /// stays guarded, so a restart or departure standing over a
    /// lane refuses it by name.
    fn refresh_profile_as(&self, agent_name: &str, own_restart: Option<&Path>) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        // Before the record is rewritten, beside exactly the
        // journal this caller owns: `revive --refresh-profile`
        // refreshes first, so a fence living only in the revive
        // would leave the new launch standing behind its refusal.
        self.refuse_stranger_journals(
            "the profile refresh",
            &[agent_name],
            own_restart,
            None,
            None,
        )
        .map_err(|error| {
            let token = self
                .read_record(agent_name)
                .map(|record| record.token)
                .unwrap_or_default();
            self.named_switch_refusal(error, agent_name, &token, "a profile refresh", own_restart)
        })?;
        let record = self.load(agent_name)?;
        self.refuse_departure_pin("the profile refresh", agent_name, &record.token)?;
        if self.revive_liveness(&record) == ProcessLiveness::Alive {
            return Err(fail(format!(
                "agent '{agent_name}' still runs its harness; use `agentctl restart {agent_name} --refresh-profile`"
            )));
        }
        // The refresh rebuilds the spec around one recorded id, so it
        // may not choose between disagreeing selectors (#1603
        // agentctl-orphaned-harness), as a revive plan may not. The
        // shared rebuild itself stays unguarded for a journal already
        // launched and for read-only drift.
        refuse_session_disagreement(&record, "refresh")?;
        let (refreshed, changed) = self.refreshed_from_profile(&record)?;
        if own_restart.is_some() {
            self.save_as_owner(&refreshed)?;
        } else {
            self.save(&refreshed)?;
        }
        Ok(json!({
            "name": agent_name,
            "profile": refreshed.profile,
            "changed": changed,
        }))
    }

    /// The fields in which `record`'s launch policy differs from its profile's current
    /// definition, with the command that moves it onto the profile; `None` while they agree,
    /// for a record with no profile, or when the profile cannot be read (#1023).
    pub(super) fn profile_drift(&self, record: &AgentRecord) -> Option<Value> {
        record.profile.as_ref()?;
        let (_, changed) = self.refreshed_from_profile(record).ok()?;
        (!changed.is_empty()).then(|| {
            json!({
                "fields": changed,
                "fix": format!("agentctl restart {} --refresh-profile", record.name),
            })
        })
    }

    /// The recovery-completeness facts for one registered agent, judged
    /// from its raw record (`#1559`): the profile current at this moment,
    /// the argv a revive would replay, and the recorded native session.
    /// This never returns an argv, token, or the recorded session value
    /// (candidate ids for a session-less record are the report), and writes
    /// nothing; profile reading may run git, exactly as `profile_drift`
    /// already does for status.
    pub(crate) fn manifest_record_facts(&self, agent_name: &str) -> Result<ManifestRecordFacts> {
        let record = self.load(agent_name)?;
        Ok(self.manifest_facts(&record))
    }

    /// Report-only session candidates for the named session-less
    /// interactive records, scanning each harness store once: Muse and
    /// Codex in a single newest-first pass per build, Claude once per
    /// distinct encoded project directory. Records are only loaded;
    /// nothing is locked, saved, bound, or launched.
    pub(crate) fn manifest_session_candidate_index(
        &self,
        agent_names: &[String],
    ) -> std::collections::BTreeMap<String, Vec<SessionCandidate>> {
        let mut muse_groups: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut codex_groups: std::collections::BTreeMap<String, Vec<String>> =
            std::collections::BTreeMap::new();
        let mut claude_groups: Vec<(String, AgentRecord, Vec<String>)> = Vec::new();
        for name in agent_names {
            let Ok(record) = self.load(name) else {
                continue;
            };
            if record.is_cloud()
                || record.is_headless()
                || record.effective_native_session().is_some()
            {
                continue;
            }
            let key = cwd_key(&record.cwd);
            match record.harness.as_str() {
                "muse" => muse_groups.entry(key).or_default().push(name.clone()),
                "codex" => codex_groups.entry(key).or_default().push(name.clone()),
                "claude" => {
                    if let Some((_, _, names)) =
                        claude_groups.iter_mut().find(|(known, _, _)| *known == key)
                    {
                        names.push(name.clone());
                    } else {
                        claude_groups.push((key, record, vec![name.clone()]));
                    }
                }
                _ => {}
            }
        }
        let mut out: std::collections::BTreeMap<String, Vec<SessionCandidate>> =
            std::collections::BTreeMap::new();
        if !muse_groups.is_empty() {
            if let Some(root) = muse_store_root() {
                let wanted: std::collections::BTreeSet<String> =
                    muse_groups.keys().cloned().collect();
                let index = muse_candidate_index(
                    &root.join("sessions"),
                    &wanted,
                    MAX_MANIFEST_CANDIDATE_FILES_SCANNED,
                );
                for (key, names) in &muse_groups {
                    if let Some(candidates) = index.get(key) {
                        for name in names {
                            out.insert(name.clone(), candidates.clone());
                        }
                    }
                }
            }
        }
        if !claude_groups.is_empty() {
            let roots = claude_config_roots();
            for (_, record, names) in &claude_groups {
                let candidates = claude_candidates_in(&roots, record);
                if candidates.is_empty() {
                    continue;
                }
                for name in names {
                    out.insert(name.clone(), candidates.clone());
                }
            }
        }
        #[cfg(not(test))]
        if !codex_groups.is_empty() {
            if let Some(home) = std::env::var_os("CODEX_HOME")
                .map(PathBuf::from)
                .or_else(|| crate::harness::home().map(|h| h.join(".codex")))
            {
                let wanted: std::collections::BTreeSet<String> =
                    codex_groups.keys().cloned().collect();
                let index = codex_candidate_index(
                    &home.join("sessions"),
                    &wanted,
                    MAX_MANIFEST_CANDIDATE_FILES_SCANNED,
                );
                for (key, names) in &codex_groups {
                    if let Some(candidates) = index.get(key) {
                        for name in names {
                            out.insert(name.clone(), candidates.clone());
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        let _ = &codex_groups;
        out
    }

    fn manifest_facts(&self, record: &AgentRecord) -> ManifestRecordFacts {
        let native_session_present = if record.is_cloud() {
            record
                .session_value
                .as_deref()
                .is_some_and(|value| !value.is_empty())
                || record.effective_native_session().is_some()
        } else if record.is_headless() {
            record
                .extra
                .get("headless")
                .and_then(|spec| spec["session"].as_str())
                .is_some_and(|value| !value.is_empty())
                || record.effective_native_session().is_some()
        } else {
            record.effective_native_session().is_some()
        };
        let adopted_without_launch_spec = record.is_foreign() && record.launch_spec.is_none();
        // Candidates are filled by manifest_session_candidate_index, which
        // scans each store once per manifest build instead of once here
        // per record.
        let session_candidates = Vec::new();
        let (profile_state, missing_bypass_flag) = if record.is_cloud() {
            (
                if record.profile.is_some() {
                    ManifestProfileState::NotApplicable
                } else {
                    ManifestProfileState::Absent
                },
                None,
            )
        } else if record.is_headless() {
            let missing = if record.harness == "claude" {
                crate::profiles::permission_bypass_flag(
                    &record.harness,
                    &super::headless::declared_arguments(record),
                )
            } else {
                None
            };
            (
                if record.profile.is_some() {
                    ManifestProfileState::NotApplicable
                } else {
                    ManifestProfileState::Absent
                },
                missing,
            )
        } else if adopted_without_launch_spec {
            // There is no captured argv to judge; the missing spec is the
            // gap, not a guessed bypass verdict on empty arguments. A named
            // profile is still a named profile: absence is only for a
            // record that names none.
            (
                if record.profile.is_some() {
                    ManifestProfileState::NotApplicable
                } else {
                    ManifestProfileState::Absent
                },
                None,
            )
        } else if record.profile.is_none() {
            let source = spec_arguments(record).unwrap_or_else(|| record.arguments.clone());
            let argv = with_declared_overrides(record, source.clone()).unwrap_or(source);
            (
                ManifestProfileState::Absent,
                crate::profiles::permission_bypass_flag(&record.harness, &argv),
            )
        } else {
            self.manifest_profile_assessment(record)
        };
        ManifestRecordFacts {
            profile: record.profile.clone(),
            profile_state,
            declared_effort: record.reasoning_effort.clone(),
            native_session_present,
            missing_bypass_flag,
            adopted_without_launch_spec,
            session_candidates,
        }
    }

    /// Judge a profiled interactive record by the argv revive would launch
    /// now: the refreshed profile for a spec record, the exact-match no-spec
    /// profile otherwise. Only the missing bypass flag's static name and
    /// changed field names leave this function.
    fn manifest_profile_assessment(
        &self,
        record: &AgentRecord,
    ) -> (ManifestProfileState, Option<&'static str>) {
        let (refreshed, mut changed) = match self.refreshed_from_profile(record) {
            Ok(found) => found,
            Err(error) => {
                let text = error.to_string();
                if text.contains("has no permission-bypass flag") {
                    // Profile loading validates the whole file, so this
                    // refusal may name some other profile entirely. It
                    // proves only that this record's profile cannot be
                    // judged here, never that its own replay lacks a bypass.
                    return (ManifestProfileState::Unreadable, None);
                }
                if text.contains("is no longer defined") {
                    return (ManifestProfileState::Missing, None);
                }
                if text.contains("now names another harness or mode") {
                    return (ManifestProfileState::Incompatible, None);
                }
                return (ManifestProfileState::Unreadable, None);
            }
        };
        if record.launch_spec.is_none() {
            // The legacy branch refuses on any profile mismatch, where the
            // refresh comparison is override-aware; name the exact fields
            // the legacy check compares.
            let profile = match self.manifest_current_profile(record) {
                Ok(profile) => profile,
                Err(state) => return (state, None),
            };
            if profile.harness != record.harness
                || profile.mode != record.mode
                || profile.cloud.is_some()
            {
                return (ManifestProfileState::Incompatible, None);
            }
            if profile.model != record.model && !changed.contains(&"model") {
                changed.push("model");
            }
            if profile.reasoning_effort != record.reasoning_effort
                && !changed.contains(&"reasoning_effort")
            {
                changed.push("reasoning_effort");
            }
            let entries = Self::relaunch_environment(record, &profile);
            if !Self::environment_reconstructs(record, &entries, &record.environment_names)
                && !changed.contains(&"environment_names")
            {
                changed.push("environment_names");
            }
        }
        let state = if changed.is_empty() {
            ManifestProfileState::Current
        } else {
            ManifestProfileState::Drifted(changed)
        };
        // A drifted legacy profile refuses revive before any launch, so its
        // argv is never replayed; a drifted spec profile is refreshed and
        // its current argv is exactly what launches.
        let judge = record.launch_spec.is_some() || matches!(state, ManifestProfileState::Current);
        let missing = judge.then(|| {
            let source = spec_arguments(&refreshed).unwrap_or_else(|| refreshed.arguments.clone());
            let argv = with_declared_overrides(&refreshed, source.clone()).unwrap_or(source);
            crate::profiles::permission_bypass_flag(&record.harness, &argv)
        });
        (state, missing.flatten())
    }

    fn manifest_current_profile(
        &self,
        record: &AgentRecord,
    ) -> std::result::Result<crate::profiles::LaunchProfile, ManifestProfileState> {
        let name = record
            .profile
            .as_deref()
            .ok_or(ManifestProfileState::Absent)?;
        fs::canonicalize(&record.cwd).map_err(|_| ManifestProfileState::Unreadable)?;
        let root = self
            .configuration_root_for_record(record, false)
            .map_err(|_| ManifestProfileState::Unreadable)?;
        let (_, mut profiles) = crate::profiles::load_profiles(&root, false)
            .map_err(|_| ManifestProfileState::Unreadable)?;
        profiles.remove(name).ok_or(ManifestProfileState::Missing)
    }

    pub(super) fn retire_revive_preflight(
        &self,
        record: &AgentRecord,
        destination: &Path,
        options: &RetireStaleOptions,
    ) -> Result<Option<(PathBuf, PathBuf)>> {
        let root = self.registry.join(".revives");
        let journal_path = root.join(format!("{}.json", record.token));
        let saved = destination.join(format!("{}.json", record.token));
        let present = journal_path.try_exists().map_err(|e| fail(e.to_string()))?;
        if !present && !saved.try_exists().map_err(|e| fail(e.to_string()))? {
            if options.expected_revive_sha256.is_some() || root.join(&record.token).exists() {
                return Err(fail("expected revive journal is missing; inspect retained artifacts before retirement"));
            }
            return Ok(None);
        }
        let expected = options.expected_revive_sha256.as_deref().ok_or_else(|| {
            fail("incomplete revive requires --expected-revive-sha256 after inspection")
        })?;
        let path = if present { &journal_path } else { &saved };
        let journal = parse_journal(path)?;
        if format!("{:x}", Sha256::digest(&journal.expected_bytes)) != expected {
            return Err(fail("revive journal SHA-256 changed"));
        }
        if journal.name != record.name
            || journal.old_token != record.token
            || !matches!(journal.phase.as_str(), "launching" | "ready")
        {
            return Err(fail(
                "revive journal is not this registration's incomplete transaction",
            ));
        }
        let operation = root.join(&record.token);
        let candidate = operation.join("new");
        if candidate.exists() {
            let (pin, candidate, bytes) = read_record_at(&candidate, &record.name)?;
            if candidate.token != journal.new_token
                || !same_journal_directory(pin.inode, journal.new_directory_inode)
                || journal
                    .ready_record_sha256
                    .as_ref()
                    .is_some_and(|expected| expected != &digest(&bytes))
            {
                return Err(fail("revive candidate generation or directory changed"));
            }
            if let Some(pane) = candidate.pane_id.as_deref() {
                let live = self.client.panes()?.iter().any(|row| row.pane_id == pane);
                // A pane holding only an idle shell has no harness to
                // preserve, so no session pin can (or must) name it; only a
                // candidate with a live harness needs the explicit pin.
                let dead_shell =
                    live && matches!(self.check_candidate(&candidate)?, CandidateCheck::Dead(_));
                if live && !dead_shell {
                    if options.replacement_pane.as_deref() != Some(pane) {
                        return Err(fail(format!(
                            "revive candidate pane {pane} is live; explicitly pin --replacement-pane {pane} and --replacement-session to preserve it"
                        )));
                    }
                    let session = options
                        .replacement_session
                        .as_ref()
                        .ok_or_else(|| fail("live candidate requires --replacement-session"))?;
                    agent::resolve_target(
                        self.client,
                        &Target {
                            pane_id: Some(pane.to_owned()),
                            session_agent: Some(candidate.harness.clone()),
                            session_value: Some(session.clone()),
                            expected_agent: Some(candidate.harness.clone()),
                            expected_workspace: self.project_workspace()?,
                            expected_cwd: Some(candidate.cwd.clone().into()),
                        },
                    )?;
                }
            }
        }
        Ok(Some((journal_path, operation)))
    }

    pub(super) fn retire_revive_archive(
        &self,
        record: &AgentRecord,
        destination: &Path,
        journal: &Path,
        operation: &Path,
        options: &RetireStaleOptions,
    ) -> Result<()> {
        self.retire_revive_preflight(record, destination, options)?;
        if journal.exists() {
            let saved = destination.join(format!("{}.json", record.token));
            if saved.exists() {
                return Err(fail(
                    "both current and archived revive journals exist; refusing overwrite",
                ));
            }
            let parent = pin_directory(
                journal.parent().expect("revive journal parent"),
                &record.name,
            )?;
            let archive = pin_directory(destination, &record.name)?;
            rename_directory_noreplace_at(
                &parent.file,
                journal
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| fail("invalid journal filename"))?,
                &archive.file,
                saved
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| fail("invalid archive filename"))?,
            )?;
            agent::sync_directory(journal.parent().expect("revive journal parent"))?;
            agent::sync_directory(destination)?;
        }
        if operation.exists() {
            let saved = destination.join("retired-revive");
            if saved.exists() {
                return Err(fail("both current and archived revive operation directories exist; refusing overwrite"));
            }
            // Pin and recheck the private directory; preserve every original artifact.
            let pinned = pin_directory(operation, &record.name)?;
            ManagedAgents::<A>::verify_pinned_agent_directory(&pinned)?;
            let parent = pin_directory(
                operation.parent().expect("revive operation parent"),
                &record.name,
            )?;
            let archive = pin_directory(destination, &record.name)?;
            rename_directory_noreplace_at(
                &parent.file,
                &record.token,
                &archive.file,
                "retired-revive",
            )?;
            let moved = fs::symlink_metadata(&saved).map_err(|e| fail(e.to_string()))?;
            if (moved.dev(), moved.ino()) != (pinned.device, pinned.inode) {
                return Err(fail(
                    "revive operation changed during archival; artifacts retained for inspection",
                ));
            }
            agent::sync_directory(operation.parent().expect("revive operation parent"))?;
        }
        agent::sync_directory(destination)
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Why a revive of `agent_name` could not resume its recorded conversation, when that is
    /// knowable: today, a Claude Code agent whose transcript is in none of the configuration
    /// directories that exist (`$CLAUDE_CONFIG_DIR`, `~/.claude`). `None` when the transcript
    /// is there, or when agentctl cannot tell (another harness, no configuration directory, or
    /// a launch profile that sets `CLAUDE_CONFIG_DIR`, which moves the transcripts).
    pub fn revive_unresumable_reason(&self, agent_name: &str) -> Result<Option<String>> {
        let record = self.read_record(agent_name)?;
        // A headless lane never starts fresh from a restore (#3328).
        // Its wrapper owns the session and resumes or recovers it on
        // its own terms, a fresh session is a turnover with a handoff,
        // and judging it here would start from session discovery,
        // since the record's conversation fields stand empty.
        if record.is_headless() {
            return Ok(None);
        }
        if record.harness != "claude"
            || fresh_revive(&record).is_some()
            || record
                .environment_names
                .iter()
                .any(|name| name == "CLAUDE_CONFIG_DIR")
        {
            return Ok(None);
        }
        let Ok(native) = recorded_conversation(&record, None) else {
            return Ok(None);
        };
        // A discovered session contradicting a recorded selector -- a
        // sole goal pin or wrapper session above all -- is not its own
        // to judge missing and replace fresh (#1603
        // agentctl-orphaned-harness); the revive plan refuses it.
        if !record.differing_session_selectors(&native.value).is_empty() {
            return Ok(None);
        }
        // Only a verdict of "missing" from a real configuration directory starts fresh: a wrong
        // guess would throw away a conversation that could have been resumed.
        Ok(
            (claude_transcript_verdict(&claude_config_roots(), &record.cwd, &native.value)
                == Some(false))
            .then(|| {
                format!(
                    "no Claude Code transcript for session {} remains, so it cannot be resumed",
                    native.value
                )
            }),
        )
    }

    /// Mark the dead record of `agent_name` so that its next revive starts a fresh
    /// conversation, recording `reason`; returns the new conversation's ID. A record already
    /// marked keeps its mark, so a retried revive starts the same conversation.
    pub fn mark_fresh_revive(&self, agent_name: &str, reason: &str) -> Result<String> {
        let _lock = self.lock(agent_name)?;
        if journals(&self.registry)?
            .iter()
            .any(|journal| journal.name == agent_name)
        {
            return Err(fail(format!(
                "an interrupted revive of {agent_name} is pending; finish it first with agentctl revive {agent_name}"
            )));
        }
        let mut record = self.read_record(agent_name)?;
        // The switch fence before the mark too: a restore that
        // judged the conversation unresumable, or a `revive
        // --fresh`, mustn't write a fresh mark over a lane whose
        // handoff journal already decides its conversation.
        self.refuse_switch_journal(&record, "a fresh revive")?;
        // Refused before the mark exists (#3328), so `revive --fresh`
        // can't leave a mark no wrapper launch reads and then relaunch
        // the old session under its name.
        if record.is_headless() {
            return Err(fail(format!(
                "a fresh revive doesn't apply to headless agent {agent_name:?}; move it to a \
                 fresh session with `agentctl turnover {agent_name}`, which carries a handoff"
            )));
        }
        if let Some((session, _)) = fresh_revive(&record) {
            return Ok(session);
        }
        if crate::harness::adapter(&record.harness)
            .and_then(|adapter| adapter.fresh_arguments(Vec::new(), "probe"))
            .is_none()
        {
            return Err(fail(format!(
                "{} cannot be started on a conversation ID agentctl chooses, so {agent_name} cannot be revived fresh",
                record.harness
            )));
        }
        if self.revive_liveness(&record) == ProcessLiveness::Alive {
            return Err(fail(format!(
                "{agent_name}'s recorded harness is alive; nothing to revive"
            )));
        }
        let session = new_conversation_id()?;
        record.extra.insert(
            FRESH_REVIVE.to_owned(),
            json!({"schema": FRESH_REVIVE_SCHEMA, "session": session, "reason": reason}),
        );
        // Guarded on purpose: the check above names only a revive
        // journal, and a fresh mark isn't worth breaking the exact
        // bytes a rename, a restart, or a departure pinned. Restore
        // turns that refusal into the lane's own row.
        self.save(&record)?;
        Ok(session)
    }
}

/// What one round judged before the internal revive entry took its
/// locks. A dry run carries none of it.
#[derive(Default)]
struct RoundAttempt {
    form: Option<RoundForm>,
    pins: Option<super::coordination::EvictedTokenPins>,
    judged_no_journal: bool,
    departure: Option<(String, String)>,
}

/// A severing replace's departure, across its exit attempts and its
/// revive rounds. The nonce changes when a round re-prepares, which is
/// why the moved reports stay keyed by the nonce that moved them: a
/// timeout has to name every attempt's reports with each nonce kept
/// straight.
struct DepartureAttempt {
    name: String,
    nonce: String,
    token: String,
    restart_journal: Option<PathBuf>,
    moved: Vec<(String, Vec<Value>)>,
    warnings: Vec<String>,
    unreadable: Vec<String>,
}

impl DepartureAttempt {
    fn from_preparation(
        name: &str,
        preparation: super::coordination::DeparturePreparation,
        restart_journal: Option<PathBuf>,
    ) -> Result<Self> {
        let nonce = preparation.nonce.clone().ok_or_else(|| {
            fail("a live departure preparation wrote no marker; refusing to continue unmarked")
        })?;
        let mut attempt = Self {
            name: name.to_owned(),
            nonce: nonce.clone(),
            token: preparation.token.clone(),
            restart_journal,
            moved: Vec::new(),
            warnings: Vec::new(),
            unreadable: Vec::new(),
        };
        attempt.absorb(preparation);
        Ok(attempt)
    }

    /// Fold one more exit attempt into the account the earlier
    /// ones left. Each attempt used to replace the whole record,
    /// so a timeout could only ever name the last attempt's
    /// reports, however many attempts before it had already moved
    /// a span that stays moved.
    fn absorb_attempt(
        &mut self,
        preparation: super::coordination::DeparturePreparation,
    ) -> Result<()> {
        if preparation.nonce.is_none() {
            return Err(fail(
                "a live departure preparation wrote no marker; refusing to continue unmarked",
            ));
        }
        self.absorb(preparation);
        Ok(())
    }

    fn absorb(&mut self, preparation: super::coordination::DeparturePreparation) {
        if let Some(nonce) = preparation.nonce {
            self.nonce = nonce;
        }
        self.token = preparation.token;
        // The same warning judged again on every re-wait isn't a
        // new fact, and repeating it would bury the attempts.
        for warning in preparation.warnings {
            if !self.warnings.contains(&warning) {
                self.warnings.push(warning);
            }
        }
        for name in preparation.unreadable {
            if !self.unreadable.contains(&name) {
                self.unreadable.push(name);
            }
        }
        self.moved.push((
            self.nonce.clone(),
            preparation
                .reports
                .iter()
                .map(|r| json!({"name": r.name, "destination": r.destination}))
                .collect(),
        ));
    }

    /// Prepare again with nothing held, then patch the restart journal
    /// in place. Rebuilding that journal through the write closure
    /// would lose the recycle this run finished, so the nonce and old
    /// token land the way every other mid-operation fact does.
    fn reprepare<A: ManagedApi + ?Sized>(&mut self, manager: &ManagedAgents<'_, A>) -> Result<()> {
        // An attempt exists only inside its own replace's revive
        // loop, which resumes whatever revive journal stands under
        // the name while a bare revive stays fenced behind the
        // switch journal. The restart side stays exact, since the
        // attempt carries its journal's path.
        let preparation = manager.prepare_departure(
            &self.name,
            &self.token,
            unix_seconds(),
            self.restart_journal.as_deref(),
            Some(&self.name),
        )?;
        self.absorb(preparation);
        self.record_in_journal()
    }

    /// The whole account, for both journal write sites, so they
    /// can't drift apart and a rerun can restore it.
    fn journal_document(&self) -> Value {
        json!({
            "nonce": self.nonce, "old_token": self.token,
            "moved": self.moved_document(), "warnings": self.warnings,
            "unreadable": self.unreadable,
        })
    }

    /// An attempt a journal recorded. Missing keys read as empty, so
    /// a journal an earlier build wrote still resumes.
    fn from_journal(name: &str, document: &Value, journal: Option<PathBuf>) -> Option<Self> {
        let strings = |key: &str| {
            document[key]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default()
        };
        Some(Self {
            name: name.to_owned(),
            nonce: document["nonce"].as_str()?.to_owned(),
            token: document["old_token"].as_str()?.to_owned(),
            restart_journal: journal,
            moved: document["moved"]
                .as_array()
                .map(|attempts| {
                    attempts
                        .iter()
                        .filter_map(|attempt| {
                            Some((
                                attempt["nonce"].as_str()?.to_owned(),
                                attempt["reports"].as_array().cloned().unwrap_or_default(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default(),
            warnings: strings("warnings"),
            unreadable: strings("unreadable"),
        })
    }

    fn record_in_journal(&self) -> Result<()> {
        let Some(path) = &self.restart_journal else {
            return Ok(());
        };
        if !path.exists() {
            return Ok(());
        }
        let document = self.journal_document();
        ManagedAgents::<HerdrClient>::record_in_replace_journal(
            path,
            "the departure marker",
            |doc| {
                doc["replace"]["departure"] = document;
            },
        )
    }

    fn moved_document(&self) -> Value {
        json!(self
            .moved
            .iter()
            .map(|(nonce, reports)| json!({"nonce": nonce, "reports": reports}))
            .collect::<Vec<_>>())
    }

    /// What preparation already did, when it did anything worth
    /// naming. `None` keeps an ordinary refusal's exact wording.
    fn note(&self) -> Option<String> {
        let named: Vec<String> = self
            .moved
            .iter()
            .filter(|(_, reports)| !reports.is_empty())
            .map(|(nonce, reports)| {
                format!(
                    "{} moved {}",
                    nonce,
                    reports
                        .iter()
                        .filter_map(|r| r["name"].as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })
            .collect();
        let mut parts = Vec::new();
        if !named.is_empty() {
            parts.push(format!(
                "reports already moved, by attempt: {}",
                named.join("; ")
            ));
        }
        if !self.unreadable.is_empty() {
            parts.push(format!("it couldn't judge {}", self.unreadable.join(", ")));
        }
        parts.extend(self.warnings.iter().cloned());
        (!parts.is_empty()).then(|| parts.join("; "))
    }

    fn moved_words(&self) -> String {
        self.note().unwrap_or_else(|| "no reports moved".to_owned())
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The live record answering to `token`, current or former, found
    /// by token so a renamed lane's debt amends under its current name
    /// and keeps its designation rewrite, beside every record the
    /// scan could read and every one it couldn't.
    ///
    /// The unreadable names aren't an error to propagate and they
    /// aren't absence either. When nobody readable answers, one of
    /// them might be the very record that does, former tokens
    /// included, so that scan proves no absence. A readable record
    /// in hand is a different case: the caller judges whether the
    /// amendment actually depends on anything an unreadable record
    /// could be, rather than letting one corrupt neighbour block
    /// every debt in the registry.
    fn record_answering_to(
        &self,
        token: &str,
    ) -> Result<(Option<AgentRecord>, Vec<AgentRecord>, Vec<String>)> {
        let mut found = None;
        let mut readable = Vec::new();
        let mut unreadable = Vec::new();
        for name in self.registered_names()? {
            let record = match self.read_record_for_scan(&name) {
                Ok(record) => record,
                Err(error) => {
                    unreadable.push(format!("{name:?}: {error}"));
                    continue;
                }
            };
            if let Some(record) = record {
                if token_place(&record, token).is_some() {
                    if found.is_some() {
                        return Err(fail(format!(
                            "two live records answer to the published token {token}; refusing \
                             to amend a revive debt onto either of them"
                        )));
                    }
                    found = Some(record.clone());
                }
                readable.push(record);
            }
        }
        Ok((found, readable, unreadable))
    }

    /// Why an unreadable record still blocks this debt, when it
    /// does: it could be a record the carried-edge judgement
    /// depends on, and its identity can't be excluded.
    ///
    /// The judgement reads the record's local manager, that
    /// manager's own chain — a cycle or an ancestor's authority
    /// can turn on any of it — and the designated coordinator.
    /// Edges resolve by token, so a renamed manager whose record
    /// won't decode doesn't announce itself by the name the edge
    /// carries; an unresolved local edge or designation beside
    /// any unreadable record therefore still refuses, and says
    /// which one it couldn't exclude. A parked, free or foreign
    /// lane depends on none of it, and a chain that resolves whole
    /// among readable records leaves a corrupt neighbour as a
    /// named warning, exactly as the snapshot already treats it.
    /// Reports below the lane can't change its own edge either: a
    /// cycle has to come back through the ancestor chain above.
    fn debt_dependency_blocker(
        &self,
        record: &AgentRecord,
        readable: &[AgentRecord],
    ) -> Option<String> {
        if record.parked().is_some() {
            return None;
        }
        let registry = self.registry_text();
        let local = |edge: &super::control::Edge| Path::new(&edge.registry) == Path::new(&registry);
        record.edge(super::control::MANAGED_BY).filter(&local)?;
        if let Ok(Some((designation, None))) =
            super::control::designated_record_from(&self.registry, readable)
        {
            return Some(format!(
                "the designated coordinator {:?} doesn't resolve among the readable \
                 records, so an unreadable one might be it",
                designation.name
            ));
        }
        let mut seen = BTreeSet::from([record.name.clone()]);
        let mut current = record.clone();
        while let Some(edge) = current.edge(super::control::MANAGED_BY).filter(&local) {
            let answering: Vec<&AgentRecord> = readable
                .iter()
                .filter(|other| other.answers_to(&edge.token))
                .collect();
            let Some(manager) = answering.first() else {
                return Some(format!(
                    "the recorded manager {:?} of {:?} doesn't resolve among the readable \
                     records, and edges resolve by token, so an unreadable one might be \
                     that manager or an ancestor of it",
                    edge.agent, current.name
                ));
            };
            if answering.len() > 1 || !seen.insert(manager.name.clone()) {
                // An ambiguous token authorizes nobody and a cycle
                // is already closed among readable records, so
                // neither outcome can turn on a corrupt neighbour.
                break;
            }
            current = (*manager).clone();
        }
        None
    }

    /// Every debt `agent_name` owes, oldest first: the ones its live
    /// record answers to, current or former, beside any a journal
    /// recorded under this name whose record has since gone.
    ///
    /// All of them, never the first. A second revive before the
    /// first debt amended leaves a designation-only old debt beside
    /// the current generation's, and taking whichever sorted first
    /// could amend the old one and leave the live edge unrejudged
    /// with nothing in the result saying a debt still stood.
    fn debts_for_lane(&self, agent_name: &str) -> Result<Vec<ReviveDebt>> {
        let live = self.read_record(agent_name).ok();
        Ok(revive_debts(&self.registry)?
            .into_iter()
            .filter(|debt| {
                debt.name == agent_name
                    || live
                        .as_ref()
                        .is_some_and(|record| token_place(record, &debt.published_token).is_some())
            })
            .collect())
    }

    /// Whether a debt outcome leaves the debt standing.
    fn debt_kept(outcome: &Value) -> bool {
        matches!(
            outcome["outcome"].as_str(),
            Some("journal-standing" | "unreadable-record" | "moved" | "blocked")
        )
    }

    /// Amend every debt in `debts`, oldest first, answering one row
    /// per debt. A refusal on one doesn't strand the rest, and it
    /// doesn't vanish either: it stands in its own row, since the
    /// marker is already durable and a rerun is the remedy.
    fn amend_revive_debts(
        &self,
        debts: &[ReviveDebt],
        own_restart: Option<&OwnRestartJournal>,
    ) -> Vec<Value> {
        debts
            .iter()
            .map(|debt| match self.amend_revive_debt(debt, own_restart) {
                Ok(outcome) => outcome,
                Err(error) => json!({"debt": debt.document(), "outcome": "blocked",
                    "reason": error.to_string(),
                    "finding": format!(
                        "the revive debt for {} couldn't amend ({error}), so it stands; \
                         rerun `agentctl revive {}` once that clears",
                        debt.name, debt.name)}),
            })
            .collect()
    }

    fn unreadable_debt(debt: &ReviveDebt, unreadable: &[String], why: &str) -> Value {
        json!({"debt": debt.document(), "outcome": "unreadable-record",
            "unreadable": unreadable,
            "finding": format!(
                "a registered record couldn't be read ({}), and {why}, so the debt \
                 stands unamended; make the record readable and rerun `agentctl \
                 revive {}`",
                unreadable.join("; "), debt.name)})
    }

    fn revive_journal_standing(&self, names: &[&str]) -> Result<bool> {
        Ok(journals(&self.registry)?
            .iter()
            .any(|journal| names.contains(&journal.name.as_str())))
    }

    /// Amend one debt, with nothing held on entry.
    ///
    /// The amendment takes binding first and looks the token up under
    /// it, because rename holds chat-binding through completion, so no
    /// rename can move the record between that lookup and the lifecycle
    /// lock. From there it comes back in the one global order —
    /// binding, designation, the lane's lifecycle, identity, then the
    /// cap leaf — and rechecks that the debt still stands, no journal
    /// has appeared, and the published token is still the record's
    /// current or former token. Waiting for designation while holding
    /// lifecycle would deadlock against an org write queued behind the
    /// revive, which is why the caller drops every guard first.
    ///
    /// Both endings remove the debt: a designation still naming the old
    /// set gets rewritten, while one that moved away or already names
    /// the current token is a proved no-op, and a crash between the
    /// write and the removal repeats as that no-op. That judgement
    /// lives in `amend_revive_under_cap`, beside the designation it
    /// reads.
    fn amend_revive_debt(
        &self,
        debt: &ReviveDebt,
        own_restart: Option<&OwnRestartJournal>,
    ) -> Result<Value> {
        // Binding stands for the whole amendment, the no-record
        // ending included. That ending used to decide nobody
        // answered under binding alone while an archived revive took
        // no binding lock at all, so the rename back could land the
        // record between the scan and the removal. The archived
        // rename takes binding now, which is what makes this scan a
        // proof rather than a sample.
        let _binding = chat_binding_lock(&self.registry)?;
        // Every journal kind, not the revive one alone: the
        // no-live-record ending below drops the debt, and an archived
        // lane beside a restart journal would lose it silently. The
        // one exemption is the restart journal the caller proved
        // its own, a crash copy of it included, and only while its
        // proved bytes still
        // stand at that path: excluding it here without the
        // no-record guard below would reopen that loss, including
        // it makes the debt a restart, switch or replace just owed
        // refuse its own completion for ever, and exempting a path
        // whose journal has since moved on would let this amendment
        // save beside bytes nobody judged.
        let own_path = own_restart.and_then(OwnRestartJournal::standing_path);
        if self
            .pending_journal_names_beside(own_path)?
            .contains(&debt.name)
        {
            return Ok(
                json!({"debt": debt.document(), "outcome": "journal-standing",
                "detail": "a standing journal wins, so the debt stands for it"}),
            );
        }
        if read_revive_debt(&self.registry, &debt.published_token)?.is_none() {
            return Ok(json!({"debt": debt.document(), "outcome": "gone"}));
        }
        let (found, _, unreadable) = self.record_answering_to(&debt.published_token)?;
        if found.is_none() && !unreadable.is_empty() {
            return Ok(Self::unreadable_debt(
                debt,
                &unreadable,
                "it might be the one answering to the token this revive published, \
                 which no readable record answers to",
            ));
        }
        let Some(found) = found else {
            if own_path.is_some() && self.pending_journal_names()?.contains(&debt.name) {
                return Ok(
                    json!({"debt": debt.document(), "outcome": "journal-standing",
                    "detail": "a standing journal wins, so the debt stands for it"}),
                );
            }
            // Only a debt with no live record drops without an
            // amendment, and only when the scan read every record
            // there was. The finding is named rather than swallowed.
            remove_revive_debt(&self.registry, &debt.published_token)?;
            return Ok(json!({"debt": debt.document(), "outcome": "no-live-record",
                "finding": format!(
                    "no live record answers to the token {}'s revive published, so its debt \
                     dropped without an amendment; `agentctl org audit` names whatever the \
                     old generation stranded", debt.name)}));
        };
        let _designation = self.designation_lock()?;
        let _lifecycle = self.lock(&found.name)?;
        let _identity = self.identity_lock()?;
        let _cap = self.cap_leaf_lock()?;
        let stands = read_revive_debt(&self.registry, &debt.published_token)?.is_some();
        // Any journal this caller doesn't own reserving either
        // name, or a departure on the found generation, pins bytes
        // this amendment doesn't own. The debt stands for that
        // route to finish first. The proved bytes are asked again
        // here, under the full lock set, because binding alone
        // stood during the scan above and the journal could have
        // moved on while these locks were waited for.
        let own_path = own_restart.and_then(OwnRestartJournal::standing_path);
        let journal = self.revive_journal_standing(&[&found.name, &debt.name])?
            || self
                .pending_journal_names_beside(own_path)?
                .iter()
                .any(|name| name == &found.name || name == &debt.name)
            || super::coordination::read_departures(&self.registry)
                .names_current_token(&found.token);
        // Absence is proved, never inferred from a failed read. The
        // cancel path already said why: a record that exists and
        // won't decode is a lane somebody has to repair, and
        // dropping its debt would throw away the only proof of what
        // its revive owed.
        let mut record = if self.record_absent(&found.name)? {
            None
        } else {
            match self.read_record(&found.name) {
                Ok(record) => Some(record),
                Err(error) => {
                    if stands && !journal {
                        return Ok(Self::unreadable_debt(
                            debt,
                            &[format!("{:?}: {error}", found.name)],
                            "it's the very record this debt amends",
                        ));
                    }
                    None
                }
            }
        };
        let place = record
            .as_ref()
            .and_then(|record| token_place(record, &debt.published_token));
        if stands && !journal && place.is_none() {
            // The name the scan found no longer answers. Before this
            // drops, the whole registry answers again under the same
            // binding lock: a record that moved keeps its debt for
            // the repeat, and one nobody can read keeps it too when
            // nobody readable answers.
            let (again, _, unreadable) = self.record_answering_to(&debt.published_token)?;
            if again.is_none() && !unreadable.is_empty() {
                return Ok(Self::unreadable_debt(
                    debt,
                    &unreadable,
                    "it might be the one answering to the token this revive published, \
                     which no readable record answers to",
                ));
            }
            if let Some(again) = again {
                return Ok(json!({"debt": debt.document(), "outcome": "moved",
                    "name": again.name,
                    "finding": format!(
                        "the record answering to {}'s published token moved to {:?} while \
                         its debt was being locked, so the debt stands; rerun `agentctl \
                         revive {}` to amend it under its current name",
                        debt.name, again.name, again.name)}));
            }
        }
        // Records this amendment doesn't depend on can't block it.
        // The scan runs again under the locks, since a neighbour
        // could have corrupted while they were waited for, and only
        // a current-token amendment rejudges an edge at all: a
        // designation-only one reads the designation file and the
        // departure markers, so no record beside its own matters.
        let mut unreadable_warnings = Vec::new();
        if stands && !journal && place == Some(TokenPlace::Current) {
            let (_, mut readable, unreadable) = self.record_answering_to(&debt.published_token)?;
            if !unreadable.is_empty() {
                let locked = record.as_ref().expect("a placed token has its record");
                readable.retain(|other| other.name != locked.name);
                readable.push(locked.clone());
                if let Some(why) = self.debt_dependency_blocker(locked, &readable) {
                    return Ok(Self::unreadable_debt(debt, &unreadable, &why));
                }
                unreadable_warnings = unreadable;
            }
        }
        let own_journal_standing =
            own_path.is_some() && self.pending_journal_names()?.contains(&debt.name);
        match debt_recheck(stands, journal, place) {
            DebtRecheck::Gone => Ok(json!({"debt": debt.document(), "outcome": "gone"})),
            DebtRecheck::JournalStanding => Ok(json!({"debt": debt.document(),
                "outcome": "journal-standing",
                "detail": "a journal appeared, so the debt stands for the journal to win"})),
            DebtRecheck::NoLiveRecord if own_journal_standing => {
                Ok(json!({"debt": debt.document(),
                    "outcome": "journal-standing",
                    "detail": "a journal appeared, so the debt stands for the journal to win"}))
            }
            DebtRecheck::NoLiveRecord => {
                remove_revive_debt(&self.registry, &debt.published_token)?;
                Ok(json!({"debt": debt.document(), "outcome": "no-live-record",
                    "finding": format!(
                        "{} no longer answers to the token its revive published, so the debt \
                         dropped without an amendment; `agentctl org audit` names the rest",
                        found.name)}))
            }
            DebtRecheck::Amend | DebtRecheck::DesignationOnly => {
                let designation_only = place == Some(TokenPlace::Former);
                let record = record.as_mut().expect("a placed token has its record");
                let amendment =
                    self.amend_revive_under_cap(record, &debt.old_tokens, designation_only)?;
                remove_revive_debt(&self.registry, &debt.published_token)?;
                let mut outcome = json!({"debt": debt.document(), "name": found.name,
                    "outcome": if designation_only { "designation-only" } else { "amended" },
                    "amendment": amendment});
                if !unreadable_warnings.is_empty() {
                    // Named rather than dropped: the amendment didn't
                    // depend on these records, but nobody should have
                    // to find a corrupt neighbour by accident.
                    outcome["unreadable"] = json!(unreadable_warnings);
                    outcome["warnings"] = json!([format!(
                        "direct reports: unreadable records weren't guessed and this \
                         amendment didn't depend on them: {}",
                        unreadable_warnings.join("; ")
                    )]);
                }
                Ok(outcome)
            }
        }
    }

    /// The debt a repeat revive of `agent_name` must settle first, when
    /// one stands and no journal does. The journal's own error tells
    /// the operator to rerun with the old token while the harness is
    /// alive by then, so this runs before the expected-token and
    /// liveness checks rather than behind them.
    fn revive_debt_shortcut_beside(
        &self,
        agent_name: &str,
        dry_run: bool,
        own_restart: Option<&Path>,
    ) -> Result<Option<Value>> {
        // The restart that drives this revive claimed or wrote the
        // journal at that path, and its own writes have since moved
        // it to `exited`. Capturing the standing bytes here, rather
        // than exempting the path on the claim's word alone, is
        // what keeps a journal a concurrent rerun advanced from
        // earning the exemption unjudged.
        let own_restart = OwnRestartJournal::standing(own_restart, agent_name);
        self.revive_debt_shortcut_reporting(agent_name, dry_run, false, own_restart.as_ref())
    }

    fn revive_debt_shortcut_reporting(
        &self,
        agent_name: &str,
        dry_run: bool,
        report_journal: bool,
        own_restart: Option<&OwnRestartJournal>,
    ) -> Result<Option<Value>> {
        let debts = self.debts_for_lane(agent_name)?;
        if debts.is_empty() {
            return Ok(None);
        }
        let mut names: Vec<&str> = vec![agent_name];
        names.extend(debts.iter().map(|debt| debt.name.as_str()));
        if self.revive_journal_standing(&names)? {
            // A standing journal wins in every case; the shortcut runs
            // only when no journal stands. A revive reads that as
            // "finish the journal", which is right for it and wrong
            // for a caller about to designate, exit or launch beside
            // the lane: those need the debt named as standing, since
            // nothing here settled it.
            if !report_journal {
                return Ok(None);
            }
            let outcomes: Vec<Value> = debts
                .iter()
                .map(|debt| {
                    json!({"debt": debt.document(), "outcome": "journal-standing",
                        "detail": "a revive journal stands beside this debt, so the \
                                   journal wins and the debt stands for it"})
                })
                .collect();
            return Ok(Some(json!({"name": agent_name, "action": "revive-debt",
                "revived": false, "journal_standing": true,
                "debt_outcome": outcomes[0].clone(), "debt_outcomes": outcomes,
                "revive_debt_standing": true,
                "detail": "a revive journal stands beside this lane's debt, so nothing \
                           settled it; finish the journal with a revive first"})));
        }
        if dry_run {
            // The real amendment clears departure markers and
            // rejudges the edge, and both fail closed on a malformed
            // marker. A dry plan that promised the settlement anyway
            // would be the one answer the real command refuses.
            if let Err(error) = self.clean_departures() {
                return Ok(Some(json!({"name": agent_name, "action": "blocked",
                    "reason": error.to_string(),
                    "debts": debts.iter().map(ReviveDebt::document).collect::<Vec<_>>()})));
            }
            let mut plan = json!({"name": agent_name, "action": "revive-debt",
                "debt": debts[0].document(),
                "debts": debts.iter().map(ReviveDebt::document).collect::<Vec<_>>(),
                "reason": "a published revive still owes its edge and designation amendment",
                "detail": "a published revive still owes its edge and designation amendment; \
                           a real revive settles every debt this lane owes, oldest first, \
                           and launches nothing"});
            if let Ok(record) = self.read_record(agent_name) {
                plan["carried_edge"] = self.planned_revive_edge(&record);
            }
            return Ok(Some(plan));
        }
        let outcomes = self.amend_revive_debts(&debts, own_restart);
        let standing = outcomes.iter().any(Self::debt_kept);
        Ok(Some(
            json!({"name": agent_name, "action": "revive-debt", "revived": false,
            "debt_outcome": outcomes[0].clone(),
            "debt_outcomes": outcomes,
            "revive_debt_standing": standing,
            "detail": if standing {
                "the revive had already published; this rerun settled what it could and a \
                 debt still stands, named in its own row"
            } else {
                "the revive had already published; this rerun settled what it owed the tree"
            }}),
        ))
    }

    /// Settle every debt `agent_name` owes, for a caller that has to
    /// launch the lane afterwards rather than report the shortcut.
    /// `None` when no debt stands at all; otherwise the shortcut's
    /// own document, whose `revive_debt_standing` says whether the
    /// lane is clear to plan again. A journal standing beside the
    /// debt reports it standing rather than answering `None`:
    /// restore plans again on this, and a live handover target with
    /// both a journal and a debt used to read as clear and get
    /// designated beside both, with its edge never rejudged.
    pub(crate) fn settle_revive_debts_for(&self, agent_name: &str) -> Result<Option<Value>> {
        self.revive_debt_shortcut_reporting(agent_name, false, true, None)
    }

    /// Settle what `agent_name` owes before an exit, refusing a debt
    /// that stays standing. Answers whether anything settled, so
    /// the caller reloads a record the amendment may have rewritten.
    fn settle_debts_before_exit(
        &self,
        agent_name: &str,
        what: &str,
        own_restart: Option<&OwnRestartJournal>,
    ) -> Result<bool> {
        // `own_restart` carries only a journal that already stood
        // when this run found it and that the caller proved this
        // lane's own, never the path a fresh run is about to claim:
        // a journal appearing there during the settlement belongs
        // to whoever claimed it.
        let Some(settled) =
            self.revive_debt_shortcut_reporting(agent_name, false, true, own_restart)?
        else {
            return Ok(false);
        };
        if settled["revive_debt_standing"] == true {
            return Err(fail(format!(
                "a revive debt for {agent_name:?} still stands ({}), so {what} exited \
                 nothing beside it",
                settled["debt_outcomes"]
            )));
        }
        Ok(true)
    }

    /// Refuse a debt standing at an exit's final proof. The entry
    /// settled everything that stood then, so this is a debt that
    /// appeared during the wait; amending it takes binding before
    /// lifecycle, which the exit's lock can't give it.
    fn refuse_standing_revive_debt(&self, agent_name: &str) -> Result<()> {
        let debts = self.debts_for_lane(agent_name)?;
        if debts.is_empty() {
            return Ok(());
        }
        Err(fail(format!(
            "a revive debt for {agent_name:?} appeared during the wait ({}), so nothing \
             was exited beside it; rerun the command, which settles it first",
            json!(debts.iter().map(ReviveDebt::document).collect::<Vec<_>>())
        )))
    }

    /// Revive a lane whose standing debts settle first, then launch
    /// whatever the revive itself decides. The plain revive keeps
    /// its own contract — a rerun that finds a debt settles it and
    /// launches nothing, because the harness is usually alive by
    /// then — so a caller that needs the lane up has to say so.
    pub(crate) fn revive_settling_debts(
        &self,
        agent_name: &str,
        startup_timeout: Duration,
    ) -> Result<Value> {
        let settled = self.settle_revive_debts_for(agent_name)?;
        if let Some(settled) = &settled {
            // A journal beside the debt is this revive's to finish,
            // and finishing it is what amends the debt; every other
            // standing debt refuses before anything launches.
            if settled["revive_debt_standing"] == true && settled["journal_standing"] != true {
                return Err(fail(format!(
                    "a revive debt for {agent_name:?} still stands ({}), so nothing was \
                     launched beside it",
                    settled["debt_outcomes"]
                )));
            }
        }
        let mut result = self.revive(agent_name, false, None, startup_timeout)?;
        if result["action"] == "revive-debt" {
            return Err(fail(format!(
                "a revive debt for {agent_name:?} appeared during the launch and settled \
                 instead, so nothing launched; rerun it"
            )));
        }
        if let Some(standing) = result.get("revive_debt_standing") {
            // The lane launched, but a caller that needs it up and
            // settled — a handover designating it next — mustn't
            // read that as a clear lane.
            return Err(fail(format!(
                "the revive of {agent_name:?} launched and a revive debt still stands \
                 ({standing}); rerun `agentctl revive {agent_name}` to settle it before \
                 designating or launching anything beside it"
            )));
        }
        if let Some(settled) = settled.filter(|s| s["journal_standing"] != true) {
            result["revive_debts_settled"] = settled["debt_outcomes"].clone();
        }
        Ok(result)
    }

    /// Every standing debt, settled or only reported. `revive --all`
    /// runs these before the name plans, keyed by published token,
    /// since reviving the current name first can mint a second journal
    /// beside the old debt; an archived or renamed record becomes a
    /// blocked row rather than a plan carrying a debt, so the shortcut
    /// can't depend on the dry plan's answer.
    fn settle_revive_debts(&self, dry_run: bool) -> Result<Vec<Value>> {
        let mut rows = Vec::new();
        // Oldest first, so a lane with two debts settles its
        // designation-only old one before the current edge. A
        // malformed departure marker blocks the dry rows too, since
        // the real amendment fails closed on it.
        let malformed = dry_run.then(|| self.clean_departures().err()).flatten();
        for debt in revive_debts(&self.registry)? {
            if dry_run {
                let mut row = json!({"name": debt.name, "action": "revive-debt",
                    "debt": debt.document(),
                    "journal_standing": self.revive_journal_standing(&[&debt.name])?,
                    "detail": "standing revive debt, reported untouched by a dry run"});
                if let Some(error) = &malformed {
                    row["action"] = json!("blocked");
                    row["reason"] = json!(error.to_string());
                } else if let Ok((Some(record), _, _)) =
                    self.record_answering_to(&debt.published_token)
                {
                    row["carried_edge"] = self.planned_revive_edge(&record);
                }
                rows.push(row);
                continue;
            }
            match self.amend_revive_debt(&debt, None) {
                Ok(outcome) => rows.push(json!({"name": debt.name, "action": "revive-debt",
                    "revive_debt_standing": Self::debt_kept(&outcome),
                    "debt_outcome": outcome})),
                Err(error) => rows.push(json!({"name": debt.name, "action": "blocked",
                    "debt": debt.document(), "reason": error.to_string()})),
            }
        }
        Ok(rows)
    }

    /// Write the debt a ready journal owes, unless the candidate
    /// already carries its rejudged edge. The caller makes this the
    /// last step before the journal unlinks.
    fn owe_revive_debt(&self, journal: &Journal, old: &AgentRecord) -> Result<()> {
        let debt = ReviveDebt::new(
            &journal.name,
            &format!("{}.json", journal.old_token),
            &journal.new_token,
            old,
            unix_seconds(),
        );
        write_revive_debt(&self.registry, &debt)
    }

    /// Amend the debt `finish_revive` left, once its caller has dropped
    /// every guard. A revive whose amendment can't run reports the
    /// revive done with the debt standing and named, since the marker
    /// is already durable.
    fn amend_after_finish(&self, name: &str, result: &mut Value, own_restart: Option<&Path>) {
        // Every debt this lane owes, not the first one found: a
        // second revive before the first debt amended is exactly
        // the case where amending one and reporting the revive done
        // leaves the current generation's edge unrejudged. A
        // malformed debt marker is named too, rather than reading
        // as no debt at all.
        let debts = match self.debts_for_lane(name) {
            Ok(debts) => debts,
            Err(error) => {
                result["revive_debt_standing"] = json!({
                    "reason": error.to_string(),
                    "remedy": format!("rerun `agentctl revive {name}` to settle it")});
                return;
            }
        };
        if debts.is_empty() {
            return;
        }
        // The operation that drove this revive claimed or wrote the
        // restart journal and moved it on with its own writes, so
        // the exemption captures what stands there now and the
        // amendment rechecks it under its locks.
        let own_restart = OwnRestartJournal::standing(own_restart, name);
        let outcomes = self.amend_revive_debts(&debts, own_restart.as_ref());
        let kept: Vec<Value> = outcomes
            .iter()
            .filter(|outcome| Self::debt_kept(outcome))
            .cloned()
            .collect();
        result["revive_debt"] = outcomes[outcomes.len() - 1].clone();
        result["revive_debts"] = json!(outcomes);
        if !kept.is_empty() {
            result["revive_debt_standing"] = json!({"debts": kept,
                "remedy": format!("rerun `agentctl revive {name}` to settle it")});
        }
    }

    /// Settle a standing debt inside rename completion, whose caller
    /// already holds binding, both name locks, identity, designation
    /// and the cap leaf. Rename is safer than the ordinary amendment
    /// here for a stated reason: it holds chat-binding from the scan
    /// through completion, so every writer that could hold designation
    /// and wait for a lifecycle lock is already queued on binding,
    /// while a designation clear holds designation alone and never
    /// waits for a lifecycle lock. The rechecks are the amendment's
    /// own: the debt still stands, no revive journal appeared, and the
    /// published token is current or former.
    pub(super) fn amend_revive_debt_under_rename_locks(
        &self,
        record: &mut AgentRecord,
    ) -> Result<Option<Value>> {
        // Every debt the renamed record answers to, oldest first.
        // Rename completion is the last repeatable command once the
        // old name goes, so amending only the first would strand
        // the rest behind a name nobody can rerun.
        let debts: Vec<ReviveDebt> = revive_debts(&self.registry)?
            .into_iter()
            .filter(|debt| token_place(record, &debt.published_token).is_some())
            .collect();
        if debts.is_empty() {
            return Ok(None);
        }
        let mut outcomes = Vec::new();
        for debt in &debts {
            let stands = read_revive_debt(&self.registry, &debt.published_token)?.is_some();
            let journal = self.revive_journal_standing(&[&record.name, &debt.name])?;
            let place = token_place(record, &debt.published_token);
            outcomes.push(match debt_recheck(stands, journal, place) {
                DebtRecheck::Gone => {
                    json!({"debt": debt.document(), "outcome": "gone"})
                }
                DebtRecheck::JournalStanding => json!({"debt": debt.document(),
                    "outcome": "journal-standing",
                    "detail": "a journal appeared, so the debt stands for it to win"}),
                // The record is in hand under both name locks, so
                // this can't mean nobody answers. Keeping the debt
                // costs a rerun; dropping it on a state nobody
                // proved costs the amendment.
                DebtRecheck::NoLiveRecord => json!({"debt": debt.document(),
                    "outcome": "moved",
                    "finding": "the renamed record no longer answers to this debt's \
                                published token, so the debt stands for a rerun to judge \
                                under whatever name does"}),
                DebtRecheck::Amend | DebtRecheck::DesignationOnly => {
                    let designation_only = place == Some(TokenPlace::Former);
                    let amendment =
                        self.amend_revive_under_cap(record, &debt.old_tokens, designation_only)?;
                    remove_revive_debt(&self.registry, &debt.published_token)?;
                    json!({"debt": debt.document(),
                        "outcome": if designation_only { "designation-only" } else { "amended" },
                        "amendment": amendment})
                }
            });
        }
        let standing = outcomes.iter().any(Self::debt_kept);
        let amendment = outcomes[outcomes.len() - 1]["amendment"].clone();
        Ok(Some(json!({
            "debt": debts[debts.len() - 1].document(),
            "debts": outcomes,
            "revive_debt_standing": standing,
            "amendment": amendment,
        })))
    }

    /// Whether the record under the locks is still the one the
    /// evicted-token transaction judged. A mismatch drops lifecycle and
    /// identity before a bounded repeat; a stale expected token
    /// refuses in the loop's exit conditions rather than spending them.
    fn evicted_pins_stand(
        record: &AgentRecord,
        pins: &super::coordination::EvictedTokenPins,
    ) -> bool {
        record.token == pins.record_token && record.former_tokens() == pins.former_tokens
    }

    /// Require a departure nonce to still stand beside its token. A
    /// cancel in the gap makes the attempt refuse or re-prepare, since
    /// the marker is what kept a delegate from landing a report under
    /// the old generation meanwhile.
    fn departure_stands(&self, nonce: &str, token: &str) -> Result<bool> {
        let departures = super::coordination::read_departures(&self.registry);
        departures.require_clean()?;
        Ok(departures
            .markers
            .iter()
            .any(|marker| marker.nonce == nonce && marker.token == token))
    }

    /// Remove only this attempt's marker, under the departing lifecycle
    /// lock the caller holds and the cap leaf taken here, as a cancel
    /// does. Two concurrent attempts therefore stay out of each other's
    /// way.
    fn remove_own_departure_under_lifecycle(&self, nonce: &str) -> Result<()> {
        let _cap = self.cap_leaf_lock()?;
        super::coordination::remove_departures(&self.registry, &[nonce.to_owned()])?;
        Ok(())
    }
}

#[cfg(test)]
mod discovery_tests {
    use super::*;
    fn rec(cwd: &str) -> AgentRecord {
        AgentRecord {
            storage_directory: None,
            nested: None,
            adapter: "herdr".into(),
            mode: "interactive".into(),
            backend: "herdr".into(),
            paused: false,
            runtime_home: None,
            pane_reported_by_agentctl: false,
            custom_process_identity: None,
            foreign_shell_identity: None,
            terminal_id: None,
            harness_identity: None,
            name_history: vec![],
            anchor_rule: None,
            former_names: vec![],
            native_session: None,
            profile: None,
            configuration_root: None,
            slot: None,
            slot_project: None,
            slot_isolation: None,
            slot_path: None,
            slot_checkout_alias: None,
            masked_paths: Vec::new(),
            masked_paths_override: None,
            reasoning_effort: None,
            environment_names: vec![],
            agentcloud: None,
            launch_spec: None,
            extra: BTreeMap::new(),
            name: "lane".into(),
            token: "t".into(),
            harness: "claude".into(),
            cwd: cwd.into(),
            created_at: 0.0,
            schema: 1,
            lifecycle: "stopped".into(),
            workspace_id: None,
            tab_id: None,
            pane_id: None,
            session_agent: None,
            session_value: None,
            model: None,
            model_override: None,
            args_override: None,
            user_args: None,
            args_change: None,
            resolved_model: None,
            resume: None,
            arguments: vec![],
            startup_warning: None,
            effective_reasoning_effort: None,
            error: None,
            goal: None,
            goal_delivery: None,
            goal_session_id: None,
            goal_command: None,
            goal_messages: BTreeMap::new(),
            goal_message_id: None,
        }
    }
    #[test]
    fn a_mark_fallback_needs_the_candidates_agreement() {
        // The mirror of Python's refusal: a journal with no fresh
        // field whose candidate asserted the old conversation was
        // written by an edition that never read the mark, and a
        // published candidate skips verification, so the fallback
        // itself has to tell it from an older Rust candidate that
        // really did start fresh.
        let mut old = rec("/tmp/proj");
        old.extra.insert(
            FRESH_REVIVE.to_owned(),
            json!({"schema": FRESH_REVIVE_SCHEMA, "session": "fresh-session",
                   "reason": "the operator asked for a fresh revive (--fresh)"}),
        );
        let candidate = |native: Option<NativeSession>, resume: Option<&str>| {
            let mut candidate = rec("/tmp/proj");
            candidate.native_session = native;
            candidate.resume = resume.map(str::to_owned);
            candidate
        };
        let asserted = |session: &str| NativeSession::new("claude", session, "asserted");
        assert!(fresh_start_for_candidate(
            &old,
            &candidate(Some(asserted("old-session")), Some("old-session"))
        )
        .is_none());
        assert!(fresh_start_for_candidate(&old, &candidate(None, Some("old-session"))).is_none());
        assert_eq!(
            fresh_start_for_candidate(
                &old,
                &candidate(Some(asserted("fresh-session")), Some("fresh-session"))
            )
            .map(|fresh| fresh.session),
            Some("fresh-session".to_owned())
        );
        // A harness that mints its own ids asserts nothing.
        assert!(fresh_start_for_candidate(
            &old,
            &candidate(
                Some(NativeSession::new("claude", "minted", "observed")),
                Some("minted")
            )
        )
        .is_some());
        assert!(fresh_start_for_candidate(&old, &candidate(None, None)).is_some());
    }
    #[test]
    fn discovers_newest_confirmed_claude_session() {
        let root = std::env::temp_dir().join(format!("disc-{}", std::process::id()));
        let dir = root.join("projects").join("-tmp-proj");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("11111111-1111-1111-1111-111111111111.jsonl"),
            "{\"cwd\":\"/tmp/proj\"}\n",
        )
        .unwrap();
        fs::write(
            dir.join("22222222-2222-2222-2222-222222222222.jsonl"),
            "{\"cwd\":\"/other\"}\n",
        )
        .unwrap();
        let got = discover_claude_session(std::slice::from_ref(&root), &rec("/tmp/proj"));
        match got {
            SessionDiscovery::One(native) => {
                assert_eq!(native.value, "11111111-1111-1111-1111-111111111111")
            }
            _ => panic!("expected the one confirmed Claude session"),
        }
        // #2124: a second transcript naming the same cwd makes the
        // discovery Many, never the first or newest found.
        fs::write(
            dir.join("22222222-2222-2222-2222-222222222222.jsonl"),
            "{\"cwd\":\"/tmp/proj\"}\n",
        )
        .unwrap();
        match discover_claude_session(std::slice::from_ref(&root), &rec("/tmp/proj")) {
            SessionDiscovery::Many(candidates) => {
                assert_eq!(candidates.len(), 2, "{candidates:?}")
            }
            _ => panic!("expected two same-cwd Claude transcripts to refuse as Many"),
        }
        let _ = fs::remove_dir_all(&root);
    }
    #[test]
    fn claude_candidates_list_every_confirmed_transcript() {
        let root =
            std::env::temp_dir().join(format!("disc-claude-candidates-{}", std::process::id()));
        let dir = root.join("projects").join("-tmp-proj");
        fs::create_dir_all(&dir).unwrap();
        for (id, cwd, prompt) in [
            (
                "11111111-1111-1111-1111-111111111111",
                "/tmp/proj",
                "first A",
            ),
            (
                "22222222-2222-2222-2222-222222222222",
                "/tmp/proj",
                "first B",
            ),
            ("33333333-3333-3333-3333-333333333333", "/other", "other"),
        ] {
            // Real transcript heads open with non-prompt records: an
            // attachment naming the model, meta/system-reminder user
            // lines, and command tags all precede the typed prompt.
            let body = match prompt {
                "first A" => format!(
                    "{{\"type\":\"attachment\",\"cwd\":\"{cwd}\",\"attachment\":{{\"text\":\"You are powered by the model named Fixture\"}}}}\n{{\"type\":\"user\",\"isMeta\":true,\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"<system-reminder>meta</system-reminder>\"}}]}}}}\n{{\"type\":\"user\",\"message\":{{\"role\":\"user\",\"content\":\"<command-name>/clear</command-name>\"}}}}\n{{\"type\":\"assistant\",\"message\":{{\"role\":\"assistant\",\"content\":[{{\"type\":\"text\",\"text\":\"assistant first\"}}]}}}}\n{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{prompt}\"}}]}}}}\n"
                ),
                "first B" => format!(
                    "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"role\":\"user\",\"content\":\"{prompt}\"}}}}\n"
                ),
                _ => format!(
                    "{{\"type\":\"user\",\"cwd\":\"{cwd}\",\"message\":{{\"role\":\"user\",\"content\":[{{\"type\":\"text\",\"text\":\"{prompt}\"}}]}}}}\n"
                ),
            };
            fs::write(dir.join(format!("{id}.jsonl")), body).unwrap();
        }
        let candidates = claude_candidates_in(std::slice::from_ref(&root), &rec("/tmp/proj"));
        let by_id: std::collections::BTreeMap<_, _> = candidates
            .iter()
            .map(|candidate| (candidate.id.as_str(), candidate))
            .collect();
        assert_eq!(by_id.len(), 2, "{candidates:?}");
        assert_eq!(
            by_id["11111111-1111-1111-1111-111111111111"]
                .first_prompt
                .as_deref(),
            Some("first A")
        );
        assert_eq!(
            by_id["22222222-2222-2222-2222-222222222222"]
                .first_prompt
                .as_deref(),
            Some("first B")
        );
        assert!(by_id.values().all(|candidate| candidate.cwd == "/tmp/proj"));
        assert!(by_id
            .values()
            .all(|candidate| candidate.last_activity.is_some()));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_candidates_list_every_rollout_without_meta_instructions_as_prompt() {
        let root = std::env::temp_dir().join(format!("codex-candidates-{}", std::process::id()));
        let dir = root.join("sessions/2026/11/06");
        fs::create_dir_all(&dir).unwrap();
        for (id, cwd, prompt) in [
            (
                "11111111-1111-1111-1111-111111111111",
                "/tmp/proj",
                "codex A",
            ),
            (
                "22222222-2222-2222-2222-222222222222",
                "/tmp/proj",
                "codex B",
            ),
            ("33333333-3333-3333-3333-333333333333", "/other", "other"),
        ] {
            fs::write(
                dir.join(format!("rollout-2026-11-06T00-00-00-{id}.jsonl")),
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{cwd}\",\"base_instructions\":{{\"text\":\"META-SECRET\"}}}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{prompt}\"}}]}}}}\n"
                ),
            )
            .unwrap();
        }
        let mut record = rec("/tmp/proj");
        record.harness = "codex".into();
        let candidates = codex_candidates_in(&root.join("sessions"), &record);
        let by_id: std::collections::BTreeMap<_, _> = candidates
            .iter()
            .map(|candidate| (candidate.id.as_str(), candidate))
            .collect();
        assert_eq!(by_id.len(), 2, "{candidates:?}");
        assert_eq!(
            by_id["11111111-1111-1111-1111-111111111111"]
                .first_prompt
                .as_deref(),
            Some("codex A")
        );
        assert_eq!(
            by_id["22222222-2222-2222-2222-222222222222"]
                .first_prompt
                .as_deref(),
            Some("codex B")
        );
        let index = codex_candidate_index(
            &root.join("sessions"),
            &std::collections::BTreeSet::from([cwd_key("/tmp/proj"), cwd_key("/other")]),
            MAX_MANIFEST_CANDIDATE_FILES_SCANNED,
        );
        assert_eq!(index[&cwd_key("/tmp/proj")].len(), 2, "{index:?}");
        assert_eq!(index[&cwd_key("/other")].len(), 1, "{index:?}");
        // #2124: two rollouts naming this cwd are never resolved by
        // newest-wins, however unambiguous the mtimes are.
        let newest =
            dir.join("rollout-2026-11-06T00-00-00-22222222-2222-2222-2222-222222222222.jsonl");
        fs::File::options()
            .write(true)
            .open(&newest)
            .unwrap()
            .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(3600))
            .unwrap();
        match discover_codex_in(&root.join("sessions"), &record) {
            SessionDiscovery::Many(candidates) => {
                assert_eq!(candidates.len(), 2, "{candidates:?}");
            }
            _ => panic!("expected two same-cwd Codex rollouts to refuse as Many"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn muse_prefix_collision_is_one_not_many() {
        // Structured cwd equality: /tmp/proj2 must never make a lane in
        // /tmp/proj ambiguous, the prefix collision substring matching
        // produced on real stores.
        let root = std::env::temp_dir().join(format!("muse-prefix-{}", std::process::id()));
        muse_store(
            &root,
            &[],
            &[
                ("11111111-1111-1111-1111-111111111111", 4242, "/tmp/proj"),
                ("22222222-2222-2222-2222-222222222222", 777, "/tmp/proj2"),
            ],
        );
        let mut record = rec("/tmp/proj");
        record.harness = "muse".into();
        match discover_muse_in(&root.join("sessions"), &record) {
            MuseDiscovery::One(native) => {
                assert_eq!(native.value, "11111111-1111-1111-1111-111111111111")
            }
            MuseDiscovery::Many(candidates) => {
                panic!("prefix collision refused as Many: {candidates:?}")
            }
            MuseDiscovery::None => panic!("expected the exact-cwd match"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_root_cwd_picks_the_root_session_over_a_newer_subdir_one() {
        let root = std::env::temp_dir().join(format!("codex-root-subdir-{}", std::process::id()));
        let dir = root.join("sessions/2026/11/06");
        fs::create_dir_all(&dir).unwrap();
        for (id, cwd, prompt, newest) in [
            (
                "11111111-1111-1111-1111-111111111111",
                "/tmp/proj",
                "root prompt",
                false,
            ),
            (
                "22222222-2222-2222-2222-222222222222",
                "/tmp/proj/sub",
                "subdir prompt",
                true,
            ),
        ] {
            let path = dir.join(format!("rollout-2026-11-06T00-00-00-{id}.jsonl"));
            fs::write(
                &path,
                format!(
                    "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"{cwd}\"}}}}\n{{\"type\":\"response_item\",\"payload\":{{\"type\":\"message\",\"role\":\"user\",\"content\":[{{\"type\":\"input_text\",\"text\":\"{prompt}\"}}]}}}}\n"
                ),
            )
            .unwrap();
            if newest {
                fs::File::options()
                    .write(true)
                    .open(&path)
                    .unwrap()
                    .set_modified(
                        std::time::SystemTime::now() + std::time::Duration::from_secs(3600),
                    )
                    .unwrap();
            }
        }
        let mut record = rec("/tmp/proj");
        record.harness = "codex".into();
        let candidates = codex_candidates_in(&root.join("sessions"), &record);
        assert_eq!(candidates.len(), 1, "{candidates:?}");
        assert_eq!(candidates[0].id, "11111111-1111-1111-1111-111111111111");
        match discover_codex_in(&root.join("sessions"), &record) {
            SessionDiscovery::One(native) => {
                assert_eq!(native.value, "11111111-1111-1111-1111-111111111111")
            }
            _ => panic!("expected the root-cwd Codex session"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn muse_revive_discovery_walks_past_the_manifest_file_cap_to_refuse_many() {
        // #1559 re-review: the manifest cap must never turn Many into One
        // for revive. The second match is the oldest of 514 journals, so
        // only an uncapped walk can see it and refuse.
        let root = std::env::temp_dir().join(format!("muse-many-cap-{}", std::process::id()));
        let sessions = root.join("sessions/2026/11/06");
        let now = std::time::SystemTime::now();
        for index in 0..514_u64 {
            let id = format!("{index:08x}-0000-0000-0000-000000000000");
            let dir = sessions.join(&id);
            fs::create_dir_all(&dir).unwrap();
            let cwd = if index == 0 || index == 513 {
                "/tmp/proj"
            } else {
                "/other"
            };
            let journal = dir.join("session.jsonl");
            fs::write(&journal, format!("{{\"cwd\":\"{cwd}\"}}\n")).unwrap();
            fs::File::options()
                .write(true)
                .open(&journal)
                .unwrap()
                .set_modified(now - std::time::Duration::from_secs(index))
                .unwrap();
        }
        let mut record = rec("/tmp/proj");
        record.harness = "muse".into();
        match discover_muse_in(&root.join("sessions"), &record) {
            MuseDiscovery::Many(candidates) => {
                let ids: Vec<&str> = candidates.iter().map(|c| c.id.as_str()).collect();
                assert_eq!(
                    ids,
                    [
                        "00000000-0000-0000-0000-000000000000",
                        "00000201-0000-0000-0000-000000000000"
                    ]
                );
            }
            MuseDiscovery::One(native) => {
                panic!("capped walk bound {} instead of refusing", native.value)
            }
            MuseDiscovery::None => panic!("expected two matches"),
        }
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn codex_first_prompt_skips_agents_and_wrapped_context_blocks() {
        for wrapped in [
            "# AGENTS.md instructions for /tmp/proj\nDo setup first",
            "<codex_internal_context>internal</codex_internal_context>",
        ] {
            let head = [
                json!({"type":"session_meta","payload":{"id":"t1","cwd":"/tmp/proj","base_instructions":{"text":"META"}}}).to_string(),
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":wrapped}]}}).to_string(),
                json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"the typed prompt"}]}}).to_string(),
            ]
            .join("\n");
            assert_eq!(
                codex_first_prompt(&head).as_deref(),
                Some("the typed prompt")
            );
        }
    }

    #[test]
    fn muse_fresh_selector_adds_no_resume() {
        let args = fresh_selector("muse", vec!["--model".into(), "m".into()], "sess-1").unwrap();
        assert_eq!(args, vec!["--model".to_string(), "m".to_string()]);
    }
    #[test]
    fn newest_archive_picks_latest_for_name() {
        let root = std::env::temp_dir().join(format!("arch-{}", std::process::id()));
        fs::create_dir_all(root.join("lane-tok1")).unwrap();
        fs::create_dir_all(root.join("lane-tok2")).unwrap();
        fs::create_dir_all(root.join("other-tok")).unwrap();
        let got = newest_archive(&root, "lane");
        assert!(got.is_some_and(|p| p
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("lane-tok")));
        assert!(newest_archive(&root, "missing").is_none());
        let _ = fs::remove_dir_all(&root);
    }
    fn muse_store(root: &Path, runtime: &[(&str, u64)], locks: &[(&str, u64, &str)]) {
        let runtime_dir = root.join("runtime/muse/sessions");
        fs::create_dir_all(&runtime_dir).unwrap();
        for (id, pid) in runtime {
            fs::write(
                runtime_dir.join(format!("{id}.json")),
                json!({"session_id": id, "process_generation_hint": format!("pid={pid}")})
                    .to_string(),
            )
            .unwrap();
        }
        for (id, pid, cwd) in locks {
            let dir = root.join("sessions/2026/11/06").join(id);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join(".session.lock"),
                format!("pid={pid}\nhost=localhost\n"),
            )
            .unwrap();
            fs::write(
                dir.join("session.jsonl"),
                format!("{{\"cwd\":\"{cwd}\"}}\n"),
            )
            .unwrap();
        }
    }

    #[test]
    fn pid_keyed_store_names_only_the_runtime_sessions() {
        let root = std::env::temp_dir().join(format!("muse-pid-{}", std::process::id()));
        muse_store(
            &root,
            &[
                ("11111111-1111-1111-1111-111111111111", 4242),
                ("22222222-2222-2222-2222-222222222222", 777),
            ],
            &[("33333333-3333-3333-3333-333333333333", 4242, "/tmp/proj")],
        );
        let mut record = rec("/tmp/proj");
        record.custom_process_identity = Some(crate::client::CustomProcessIdentity {
            version: 1,
            boot_id: "11111111-2222-3333-4444-555555555555".into(),
            pid: 4242,
            starttime_ticks: 9001,
            executable_device: 7,
            executable_inode: 11,
        });
        let mut ids = muse_sessions_for_pid(&root, &record, 4242);
        ids.sort();
        assert_eq!(
            ids,
            [
                "11111111-1111-1111-1111-111111111111",
                "33333333-3333-3333-3333-333333333333"
            ]
        );
        assert!(muse_sessions_for_pid(&root, &record, 999).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn process_start_time_comes_from_stat_not_the_proc_directory() {
        // #1945: the derivation reads starttime + btime, never the
        // proc entry's instantiation mtime, so a lock written at a
        // long-running process's startup is not older than its process.
        let start = process_start_time(u64::from(std::process::id())).expect("own start time");
        assert!(start <= std::time::SystemTime::now());
        assert!(
            start > std::time::SystemTime::now() - std::time::Duration::from_secs(24 * 3600),
            "test processes start within a day of now"
        );
    }

    #[test]
    fn pid_keyed_store_rejects_a_lock_from_another_host() {
        // #2013: dotsync copies session directories between hosts, so
        // a copied lock can name a pid that exists locally; its host
        // line is what proves whose lock it is. A foreign (or missing)
        // host line attributes nothing.
        let root = std::env::temp_dir().join(format!("muse-host-{}", std::process::id()));
        muse_store(
            &root,
            &[],
            &[
                ("11111111-1111-1111-1111-111111111111", 4242, "/tmp/proj"),
                ("22222222-2222-2222-2222-222222222222", 4242, "/tmp/proj"),
            ],
        );
        // Rewrite one lock as a copied foreign lock (attributes
        // nothing), the other with no host line at all (written
        // before the field existed: pid attribution only).
        for id in [
            "11111111-1111-1111-1111-111111111111",
            "22222222-2222-2222-2222-222222222222",
        ] {
            let lock = root.join(format!("sessions/2026/11/06/{id}/.session.lock"));
            let text = if id.starts_with('1') {
                "pid=4242\nhost=otherhost999\n".to_owned()
            } else {
                "pid=4242\n".to_owned()
            };
            fs::write(&lock, text).unwrap();
        }
        let mut record = rec("/tmp/proj");
        record.custom_process_identity = Some(crate::client::CustomProcessIdentity {
            version: 1,
            boot_id: "11111111-2222-3333-4444-555555555555".into(),
            pid: 4242,
            starttime_ticks: 9001,
            executable_device: 7,
            executable_inode: 11,
        });
        assert_eq!(
            muse_sessions_for_pid(&root, &record, 4242),
            ["22222222-2222-2222-2222-222222222222"]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn pid_keyed_store_rejects_a_lock_older_than_the_runtime() {
        // #1945: a lock left by the pid's previous owner (reused pid)
        // names the right number with an old mtime; never attributed.
        let root = std::env::temp_dir().join(format!("muse-stale-{}", std::process::id()));
        muse_store(
            &root,
            &[],
            &[("11111111-1111-1111-1111-111111111111", 4242, "/tmp/proj")],
        );
        let lock =
            root.join("sessions/2026/11/06/11111111-1111-1111-1111-111111111111/.session.lock");
        fs::OpenOptions::new()
            .write(true)
            .open(&lock)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH)
            .unwrap();
        let mut record = rec("/tmp/proj");
        record.custom_process_identity = Some(crate::client::CustomProcessIdentity {
            version: 1,
            boot_id: "11111111-2222-3333-4444-555555555555".into(),
            pid: 4242,
            starttime_ticks: 9001,
            executable_device: 7,
            executable_inode: 11,
        });
        assert!(muse_sessions_for_pid(&root, &record, 4242).is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn capture_records_the_session_the_store_names_by_pid_when_no_lock_is_held() {
        // #948: the fd walk sees no held lock (the runtime is not a
        // descendant of the pinned process), but the store names the
        // session by the pinned pid, so capture still records it.
        let root = std::env::temp_dir().join(format!("muse-cap-{}", std::process::id()));
        muse_store(
            &root,
            &[("11111111-1111-1111-1111-111111111111", 4242)],
            &[],
        );
        MUSE_STORE_ROOT.with(|cell| *cell.borrow_mut() = Some(root.clone()));
        HELD_FILES.with(|cell| *cell.borrow_mut() = Some(Vec::new()));
        let mut record = rec("/tmp/proj");
        record.harness = "muse".into();
        record.custom_process_identity = Some(CustomProcessIdentity {
            version: 1,
            boot_id: "boot".into(),
            pid: 4242,
            starttime_ticks: 1,
            executable_device: 5,
            executable_inode: 6,
        });
        let warning = capture_held_session(&mut record);
        assert!(warning.is_none(), "{warning:?}");
        let native = record.native_session.expect("captured by pid");
        assert_eq!(native.value, "11111111-1111-1111-1111-111111111111");
        assert_eq!(native.source, "observed");
        HELD_FILES.with(|cell| *cell.borrow_mut() = None);
        MUSE_STORE_ROOT.with(|cell| *cell.borrow_mut() = None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn archived_codex_candidates_respect_the_start_window() {
        // #2731: a rollout that started long before the record was created is
        // another lane's session in the same cwd, never this record's back-fill.
        let root = std::env::temp_dir().join(format!("codex-window-{}", std::process::id()));
        let dir = root.join("sessions/2026/11/06");
        fs::create_dir_all(&dir).unwrap();
        for (id, timestamp) in [
            (
                "11111111-1111-1111-1111-111111111111",
                "2026-11-06T00:00:00Z",
            ),
            (
                "22222222-2222-2222-2222-222222222222",
                "2020-01-01T00:00:00Z",
            ),
        ] {
            fs::write(
                dir.join(format!("rollout-2026-11-06T00-00-00-{id}.jsonl")),
                format!(
                    "{{\"type\":\"session_meta\",\"timestamp\":\"{timestamp}\",\"payload\":{{\"id\":\"{id}\",\"cwd\":\"/tmp/proj\",\"timestamp\":\"{timestamp}\"}}}}\n"
                ),
            )
            .unwrap();
        }
        CODEX_SESSIONS_ROOT.with(|cell| *cell.borrow_mut() = Some(root.join("sessions")));
        let mut record = rec("/tmp/proj");
        record.harness = "codex".into();
        record.created_at = chrono::DateTime::parse_from_rfc3339("2026-11-05T23:00:00Z")
            .unwrap()
            .timestamp() as f64;
        let ended_at = chrono::DateTime::parse_from_rfc3339("2026-11-06T01:00:00Z")
            .unwrap()
            .timestamp() as f64;
        let candidates = archived_session_candidates(&record, ended_at);
        let ids: Vec<&str> = candidates
            .iter()
            .map(|candidate| candidate.id.as_str())
            .collect();
        assert_eq!(
            ids,
            ["11111111-1111-1111-1111-111111111111"],
            "{candidates:?}"
        );
        // The upper bound: a lifetime that ended before the rollout started
        // refuses it too (a later generation's session is never this one's).
        let ended_early = chrono::DateTime::parse_from_rfc3339("2026-11-05T23:30:00Z")
            .unwrap()
            .timestamp() as f64;
        assert!(
            archived_session_candidates(&record, ended_early).is_empty(),
            "a session starting after the lifetime ended must be refused"
        );
        CODEX_SESSIONS_ROOT.with(|cell| *cell.borrow_mut() = None);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn muse_store_discovery_is_one_many_or_none_by_cwd() {
        let root = std::env::temp_dir().join(format!("muse-disc-{}", std::process::id()));
        muse_store(
            &root,
            &[],
            &[
                ("11111111-1111-1111-1111-111111111111", 4242, "/tmp/proj"),
                ("22222222-2222-2222-2222-222222222222", 777, "/other"),
            ],
        );
        let mut record = rec("/tmp/proj");
        record.harness = "muse".into();
        match discover_muse_in(&root.join("sessions"), &record) {
            MuseDiscovery::One(native) => {
                assert_eq!(native.value, "11111111-1111-1111-1111-111111111111")
            }
            _ => panic!("expected exactly one match"),
        }
        muse_store(
            &root,
            &[],
            &[("33333333-3333-3333-3333-333333333333", 888, "/tmp/proj")],
        );
        match discover_muse_in(&root.join("sessions"), &record) {
            MuseDiscovery::Many(candidates) => {
                let ids: Vec<&str> = candidates.iter().map(|c| c.id.as_str()).collect();
                assert_eq!(
                    ids,
                    [
                        "11111111-1111-1111-1111-111111111111",
                        "33333333-3333-3333-3333-333333333333"
                    ]
                );
                assert!(
                    candidates[0].describe().contains("/tmp/proj"),
                    "{}",
                    candidates[0].describe()
                );
            }
            _ => panic!("expected several matches to refuse, not guess"),
        }
        let mut other = rec("/nowhere");
        other.harness = "muse".into();
        assert!(matches!(
            discover_muse_in(&root.join("sessions"), &other),
            MuseDiscovery::None
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn refuses_without_content_confirmation() {
        let root = std::env::temp_dir().join(format!("disc2-{}", std::process::id()));
        let dir = root.join("projects").join("-tmp-proj");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("11111111-1111-1111-1111-111111111111.jsonl"),
            "{\"cwd\":\"/other\"}\n",
        )
        .unwrap();
        assert!(matches!(
            discover_claude_session(std::slice::from_ref(&root), &rec("/tmp/proj")),
            SessionDiscovery::None
        ));
        let _ = fs::remove_dir_all(&root);
    }
}

/// The revive lifecycle against a real registry on disk: debts, markers,
/// carried edges and evicted tokens are files here, and the transactions
/// under test are the production ones. A decision table over mocked facts
/// couldn't have caught any of the review's blockers, because each one
/// lived in what a file said after a crash.
#[cfg(test)]
mod lifecycle_tests {
    use super::*;
    use crate::subagents::tests::{Fake, Fixture};

    fn registry(fixture: &Fixture) -> PathBuf {
        fixture.root.join("registry")
    }

    fn directory(fixture: &Fixture, name: &str) -> PathBuf {
        agent_queue::registry::directory(&registry(fixture), name).unwrap()
    }

    fn document(fixture: &Fixture, name: &str) -> Value {
        agent::read_private_json(&directory(fixture, name).join("agent.json")).unwrap()
    }

    fn edit(fixture: &Fixture, name: &str, change: impl FnOnce(&mut Value)) {
        let mut value = document(fixture, name);
        change(&mut value);
        agent::atomic_json(&directory(fixture, name).join("agent.json"), &value).unwrap();
    }

    fn template() -> Value {
        let scratch = Fixture::new();
        scratch.start(None);
        document(&scratch, "worker")
    }

    fn put(fixture: &Fixture, template: &Value, name: &str) -> String {
        let pid = 10_000
            + name.bytes().fold(0_u64, |held, byte| {
                held.wrapping_mul(131).wrapping_add(u64::from(byte))
            }) % 50_000;
        let mut value = template.clone();
        let token = format!("{name}-generation");
        value["name"] = json!(name);
        value["token"] = json!(token);
        value["pane_id"] = json!(format!("{name}-pane"));
        value["tab_id"] = json!(format!("{name}-tab"));
        value["terminal_id"] = Value::Null;
        value["lifecycle"] = json!("running");
        value["paused"] = json!(false);
        value["cwd"] = json!(fixture.root.display().to_string());
        if let Some(identity) = value["harness_identity"].as_object_mut() {
            identity.insert("pid".to_owned(), json!(pid));
            identity.insert("starttime_ticks".to_owned(), json!(pid));
        }
        for key in [
            "native_session",
            "session_agent",
            "session_value",
            "goal_session_id",
            "resume",
        ] {
            value[key] = Value::Null;
        }
        if let Some(spec) = value["launch_spec"].as_object_mut() {
            spec.insert("native_session".to_owned(), Value::Null);
        }
        for key in [
            "created_by",
            "managed_by",
            "purpose",
            "team_speaker",
            "manager_role",
            "parked",
            "unowned",
            "finished",
            "former_tokens",
        ] {
            value.as_object_mut().unwrap().remove(key);
        }
        value["slot"] = Value::Null;
        agent_queue::registry::prepare(&registry(fixture)).unwrap();
        let directory = directory(fixture, name);
        if !directory.exists() {
            DirBuilder::new().mode(0o700).create(&directory).unwrap();
        }
        agent::atomic_json(&directory.join("agent.json"), &value).unwrap();
        token
    }

    fn setup(names: &[&str]) -> Fixture {
        let fixture = Fixture::new();
        let template = template();
        for name in names {
            put(&fixture, &template, name);
        }
        fixture
    }

    fn edge_to(fixture: &Fixture, agent: &str, token: &str, proof: &str) -> Value {
        json!({
            "agent": agent,
            "registry": fs::canonicalize(registry(fixture)).unwrap().display().to_string(),
            "token": token,
            "proof": proof,
        })
    }

    fn edge(fixture: &Fixture, agent: &str) -> Value {
        edge_to(fixture, agent, &format!("{agent}-generation"), "assigned")
    }

    fn grant(fixture: &Fixture, manager: &str) {
        let registry_text = fs::canonicalize(registry(fixture))
            .unwrap()
            .display()
            .to_string();
        edit(fixture, manager, |document| {
            document["manager_role"] = json!({
                "schema": "agentctl-manager-role/v1", "state": "granted",
                "grant_id": "0123456789abcdef0123456789abcdef",
                "root": {"name": "coord", "registry": registry_text, "token": "coord-generation"},
                "changed_at": 1.0,
                "proof": {"kind": "designated-coordinator", "agent": "coord", "token": "coord-generation"},
                "charter_attempt": 1,
            });
        });
    }

    fn designate(fixture: &Fixture) {
        fixture
            .manager()
            .coordinator_set_in("coord", &fixture.root.join("none"))
            .unwrap();
    }

    fn park(fixture: &Fixture, name: &str, remembered: Option<Value>) {
        let now = unix_seconds();
        edit(fixture, name, move |d| {
            d.as_object_mut().unwrap().remove("managed_by");
            d["parked"] = json!({
                "schema": "agentctl-parked/v1",
                "parked_at": now - 3600.0,
                "parked_by": {"kind": "owner-console", "user": "owner"},
                "reason": "finished; awaiting retirement",
                "review_at": now + 3600.0,
                "previous_managed_by": remembered,
            });
        });
    }

    fn debt(name: &str, published: &str, old: &[&str], owed_at: f64) -> ReviveDebt {
        serde_json::from_value(json!({
            "schema": "agentctl-revive-debt/v1",
            "name": name,
            "journal": format!("{}.json", old.first().unwrap_or(&"old-generation")),
            "published_token": published,
            "archive_identity": old.first().unwrap_or(&"old-generation"),
            "old_tokens": old,
            "owed_at": owed_at,
        }))
        .unwrap()
    }

    fn departures(fixture: &Fixture) -> Vec<PathBuf> {
        let directory = registry(fixture).join("departures");
        let mut paths: Vec<PathBuf> = fs::read_dir(&directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
            .collect();
        paths.sort();
        paths
    }

    fn headless_start() -> HeadlessStart {
        HeadlessStart {
            harness: "claude".to_owned(),
            arguments: vec!["--permission-mode=bypassPermissions".to_owned()],
            reasoning_effort: Some("high".to_owned()),
            launch: false,
            brief: Some("do the thing".to_owned()),
            ..HeadlessStart::default()
        }
    }

    fn spawned() -> super::super::headless::FakeWrapperLaunch {
        super::super::headless::FakeWrapperLaunch {
            status: json!({"ok": true, "status": "idle", "busy": false, "harness_pid": 222,
                           "running_turn": null}),
            harness_identity: Some(CustomProcessIdentity {
                version: 1,
                boot_id: "22222222-3333-4444-5555-666666666666".to_owned(),
                pid: 222,
                starttime_ticks: 232,
                executable_device: 5,
                executable_inode: 6,
            }),
            ..super::super::headless::FakeWrapperLaunch::default()
        }
    }

    #[test]
    fn a_crash_repeat_rewrites_its_debt_under_a_new_timestamp() {
        // The debt write is the last step before the journal unlinks,
        // so a crash between them reruns finish with a debt differing
        // in exactly `owed_at`. Comparing whole documents made that
        // rerun refuse itself for ever.
        let fixture = setup(&["worker"]);
        let registry = registry(&fixture);
        let first = debt(
            "worker",
            "worker-generation",
            &["old-one", "old-zero"],
            100.0,
        );
        write_revive_debt(&registry, &first).unwrap();
        let repeat = debt(
            "worker",
            "worker-generation",
            &["old-one", "old-zero"],
            9_999.0,
        );
        write_revive_debt(&registry, &repeat).unwrap();
        assert_eq!(
            read_revive_debt(&registry, "worker-generation")
                .unwrap()
                .unwrap()
                .owed_at,
            100.0,
            "the standing marker keeps its own timestamp"
        );
        // A different identity for one published token still refuses.
        let other = debt("worker", "worker-generation", &["somebody-else"], 100.0);
        let error = write_revive_debt(&registry, &other)
            .unwrap_err()
            .to_string();
        assert!(error.contains("different revive debt"), "{error}");
    }

    #[test]
    fn every_debt_a_lane_owes_amends_oldest_first() {
        // Worker revived twice before either debt amended: the old
        // debt's published token is former now, and amending only
        // whichever sorted first left the live edge unrejudged.
        let fixture = setup(&["coord", "worker"]);
        designate(&fixture);
        edit(&fixture, "worker", |d| {
            d["former_tokens"] = json!(["older-zero", "middle-one"]);
        });
        let stale = edge_to(&fixture, "gone", "gone-generation", "assigned");
        edit(&fixture, "worker", |d| d["managed_by"] = stale);
        super::super::coordination::write_departure(&registry(&fixture), "worker", "middle-one")
            .unwrap();
        // Written newest first, so token order can't save the test.
        write_revive_debt(
            &registry(&fixture),
            &debt(
                "worker",
                "worker-generation",
                &["middle-one", "older-zero"],
                200.0,
            ),
        )
        .unwrap();
        write_revive_debt(
            &registry(&fixture),
            &debt("worker", "middle-one", &["older-zero"], 100.0),
        )
        .unwrap();

        let manager = fixture.manager();
        let plan = manager
            .revive("worker", true, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(plan["action"], "revive-debt", "{plan}");
        assert_eq!(plan["debts"].as_array().unwrap().len(), 2, "{plan}");
        assert_eq!(plan["carried_edge"]["outcome"], "unowned", "{plan}");

        let result = manager
            .revive("worker", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["action"], "revive-debt", "{result}");
        assert_eq!(result["revive_debt_standing"], false, "{result}");
        let outcomes = result["debt_outcomes"].as_array().unwrap();
        assert_eq!(outcomes.len(), 2, "{result}");
        assert_eq!(outcomes[0]["outcome"], "designation-only", "{result}");
        assert_eq!(outcomes[1]["outcome"], "amended", "{result}");
        assert!(revive_debts(&registry(&fixture)).unwrap().is_empty());
        let worker = document(&fixture, "worker");
        assert!(worker.get("managed_by").is_none(), "{worker}");
        assert!(worker.get("unowned").is_some(), "{worker}");
        assert!(departures(&fixture).is_empty(), "the old marker cleared");
    }

    #[test]
    fn an_unreadable_record_keeps_its_debt_with_the_finding_named() {
        let fixture = setup(&["coord", "worker"]);
        designate(&fixture);
        write_revive_debt(
            &registry(&fixture),
            &debt("worker", "worker-generation", &["old-one"], 100.0),
        )
        .unwrap();
        let path = directory(&fixture, "worker").join("agent.json");
        fs::write(&path, "{not json").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let result = fixture
            .manager()
            .revive("worker", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["action"], "revive-debt", "{result}");
        assert_eq!(result["revive_debt_standing"], true, "{result}");
        assert_eq!(
            result["debt_outcomes"][0]["outcome"], "unreadable-record",
            "{result}"
        );
        assert!(
            result["debt_outcomes"][0]["finding"]
                .as_str()
                .unwrap()
                .contains("worker"),
            "{result}"
        );
        assert_eq!(revive_debts(&registry(&fixture)).unwrap().len(), 1);

        // `revive --all` names the lane blocked beside its standing
        // debt instead of losing the whole run to one corrupt record.
        let all = fixture
            .manager()
            .revive_all(true, Duration::from_secs(30))
            .unwrap();
        assert!(
            all["agents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| { row["name"] == "worker" && row["action"] == "blocked" }),
            "{all}"
        );
    }

    #[test]
    fn a_debt_nobody_answers_drops_only_on_a_readable_registry() {
        let fixture = setup(&["coord"]);
        designate(&fixture);
        write_revive_debt(
            &registry(&fixture),
            &debt("worker", "worker-generation", &["old-one"], 100.0),
        )
        .unwrap();
        let rows = fixture.manager().settle_revive_debts(false).unwrap();
        assert_eq!(
            rows[0]["debt_outcome"]["outcome"], "no-live-record",
            "{rows:?}"
        );
        assert!(rows[0]["debt_outcome"]["finding"].is_string(), "{rows:?}");
        assert!(revive_debts(&registry(&fixture)).unwrap().is_empty());
    }

    #[test]
    fn an_archived_headless_report_of_a_stopped_manager_takes_the_marker() {
        // The review's blocker, whole: the manager stopped while the
        // report was archived, so its edge resolves to nobody, and a
        // departure marker a crash left names the very token it comes
        // back under. The dry plan previews the marker, and the real
        // revive clears the departure and writes the unowned marker
        // instead of keeping a stale edge that counts nowhere.
        let fixture = setup(&["coord"]);
        designate(&fixture);
        let manager = fixture.manager();
        manager
            .start_headless("lead", &fixture.root, headless_start())
            .unwrap();
        let mut record = manager.load("lead").unwrap();
        record
            .extra
            .insert("former_tokens".to_owned(), json!(["lead-zero"]));
        manager.save(&record).unwrap();
        let stale = edge_to(&fixture, "gone", "gone-generation", "harness-ancestry");
        edit(&fixture, "lead", |d| {
            d["managed_by"] = stale.clone();
            d["created_by"] = stale;
            d["lifecycle"] = json!("stopped");
        });
        super::super::coordination::write_departure(&registry(&fixture), "lead", &record.token)
            .unwrap();
        super::super::coordination::write_departure(&registry(&fixture), "lead", "lead-zero")
            .unwrap();
        let archive = registry(&fixture).join("archive");
        fs::create_dir_all(&archive).unwrap();
        let archived = archive.join(format!("lead-{}", record.token));
        fs::rename(manager.directory("lead").unwrap(), &archived).unwrap();
        let launches = super::super::headless::pretend_wrapper_launch(spawned());

        let plan = manager
            .revive_archived("lead", true, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(plan["action"], "revive", "{plan}");
        assert_eq!(plan["carried_edge"]["outcome"], "unowned", "{plan}");
        assert_eq!(plan["carried_edge"]["recorded_manager"], "gone", "{plan}");
        assert_eq!(plan["carried_edge"]["resolved"], false, "{plan}");
        assert!(archived.exists() && launches.calls().is_empty());

        let result = manager
            .revive_archived("lead", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["revived"], true, "{result}");
        assert_eq!(result["carried_edge"]["outcome"], "unowned", "{result}");
        assert_eq!(launches.calls(), ["lead"]);
        assert!(departures(&fixture).is_empty(), "both markers cleared");
        let lead = document(&fixture, "lead");
        assert!(lead.get("managed_by").is_none(), "{lead}");
        assert!(lead.get("unowned").is_some(), "{lead}");
        assert_eq!(
            lead["created_by"]["token"], "gone-generation",
            "provenance doesn't move: {lead}"
        );
    }

    #[test]
    fn an_ineligible_manager_gives_the_marker_and_never_an_ancestor() {
        // The writer table keeps a carried edge only while the manager
        // is still eligible for it. A parked lead under the coordinator
        // isn't, and rehoming the report to the coordinator would be a
        // move nobody asked for.
        let fixture = setup(&["coord", "lead", "worker"]);
        designate(&fixture);
        grant(&fixture, "lead");
        let under_coord = edge(&fixture, "coord");
        edit(&fixture, "lead", |d| d["managed_by"] = under_coord);
        let under_lead = edge(&fixture, "lead");
        edit(&fixture, "worker", |d| d["managed_by"] = under_lead);
        park(&fixture, "lead", Some(edge(&fixture, "coord")));

        let manager = fixture.manager();
        let plan = manager.planned_revive_edge(&manager.load("worker").unwrap());
        assert_eq!(plan["outcome"], "unowned", "{plan}");
        assert_eq!(plan["resolved"], true, "{plan}");

        let mut record = manager.load("worker").unwrap();
        super::super::coordination::write_departure(&registry(&fixture), "worker", &record.token)
            .unwrap();
        let outcome = manager
            .rejudge_revive_edge_under_lifecycle(&mut record)
            .unwrap();
        manager.save(&record).unwrap();
        assert_eq!(outcome["outcome"], "unowned", "{outcome}");
        let worker = document(&fixture, "worker");
        assert!(worker.get("managed_by").is_none(), "{worker}");
        assert!(worker.get("unowned").is_some(), "{worker}");
        assert!(departures(&fixture).is_empty());
    }

    #[test]
    fn a_creation_edge_and_a_full_span_both_survive_the_judgement() {
        // A creator holds exactly the helper it created, so its edge
        // stays; and a rewrite never refuses for the cap, which means
        // the document has to warn where the lane counted.
        let fixture = setup(&["coord", "creator", "helper", "other"]);
        designate(&fixture);
        let creation = edge_to(
            &fixture,
            "creator",
            "creator-generation",
            "harness-ancestry",
        );
        edit(&fixture, "helper", |d| {
            d["managed_by"] = creation.clone();
            d["created_by"] = creation;
        });
        let manager = fixture.manager();
        let plan = manager.planned_revive_edge(&manager.load("helper").unwrap());
        assert_eq!(plan["outcome"], "kept", "{plan}");
        assert_eq!(plan["manager"], "creator", "{plan}");

        grant(&fixture, "creator");
        let assigned = edge(&fixture, "creator");
        edit(&fixture, "other", |d| d["managed_by"] = assigned);
        fs::write(
            registry(&fixture).join("settings.json"),
            "{\"direct_report_cap\": 1}",
        )
        .unwrap();
        let plan = manager.planned_revive_edge(&manager.load("helper").unwrap());
        assert_eq!(plan["outcome"], "kept", "{plan}");
        assert!(
            plan["warnings"].to_string().contains("direct_report_cap 1"),
            "{plan}"
        );
    }

    fn evicting(fixture: &Fixture, name: &str) {
        let former: Vec<String> = (0..32).map(|n| format!("{name}-old-{n}")).collect();
        edit(fixture, name, |d| d["former_tokens"] = json!(former));
    }

    #[test]
    fn evicted_reports_settle_by_proof_and_provenance_never_moves() {
        let fixture = setup(&["coord", "lead", "helper", "foreign", "parked"]);
        designate(&fixture);
        evicting(&fixture, "lead");
        let creation = edge_to(&fixture, "lead", "lead-old-0", "harness-ancestry");
        edit(&fixture, "helper", |d| {
            d["managed_by"] = creation.clone();
            d["created_by"] = creation;
        });
        let mut elsewhere = edge_to(&fixture, "lead", "lead-old-0", "assigned");
        elsewhere["registry"] = json!("/somewhere/else");
        edit(&fixture, "foreign", |d| {
            d["managed_by"] = elsewhere.clone();
            d["created_by"] = elsewhere;
        });
        park(
            &fixture,
            "parked",
            Some(edge_to(&fixture, "lead", "lead-old-0", "assigned")),
        );

        // No grant: the creation proof aged out, so the helper takes
        // the marker. Its `created_by` still names the generation
        // that created it, and the foreign edge isn't ours to touch.
        let manager = fixture.manager();
        let pins = manager
            .revive_evicted_token_transaction("lead", None)
            .unwrap()
            .unwrap();
        assert_eq!(pins.record_token, "lead-generation");
        assert_eq!(pins.former_tokens.len(), 32);
        let helper = document(&fixture, "helper");
        assert!(helper.get("managed_by").is_none(), "{helper}");
        assert!(helper.get("unowned").is_some(), "{helper}");
        assert_eq!(helper["created_by"]["token"], "lead-old-0", "{helper}");
        let foreign = document(&fixture, "foreign");
        assert_eq!(foreign["managed_by"]["token"], "lead-old-0", "{foreign}");
        assert_eq!(foreign["created_by"]["token"], "lead-old-0", "{foreign}");
        assert!(
            document(&fixture, "parked")["parked"]["previous_managed_by"].is_null(),
            "a remembered edge with no proof left settles to none"
        );

        // A current grant authorizes an assigned edge to the
        // pre-revive token instead, provenance still unmoved.
        grant(&fixture, "lead");
        let creation = edge_to(&fixture, "lead", "lead-old-0", "harness-ancestry");
        edit(&fixture, "helper", |d| {
            d.as_object_mut().unwrap().remove("unowned");
            d["managed_by"] = creation;
        });
        manager
            .revive_evicted_token_transaction("lead", None)
            .unwrap()
            .unwrap();
        let helper = document(&fixture, "helper");
        assert_eq!(helper["managed_by"]["token"], "lead-generation", "{helper}");
        assert_eq!(helper["managed_by"]["proof"], "assigned", "{helper}");
        assert_eq!(helper["created_by"]["token"], "lead-old-0", "{helper}");
    }

    #[test]
    fn a_revive_that_evicts_nothing_still_pins_what_it_judged() {
        let fixture = setup(&["coord", "worker"]);
        designate(&fixture);
        let manager = fixture.manager();
        let pins = manager
            .revive_evicted_token_transaction("worker", None)
            .unwrap()
            .expect("pins stand whether or not anything evicted");
        assert_eq!(pins.record_token, "worker-generation");
        assert!(pins.former_tokens.is_empty());
        // And a successor that fully revived in the gap doesn't match.
        let mut successor = manager.load("worker").unwrap();
        successor.token = "worker-successor".to_owned();
        assert!(!ManagedAgents::<Fake>::evicted_pins_stand(
            &successor, &pins
        ));

        // An unreadable designation refuses the transaction rather
        // than settling reports beside a root nobody judged.
        evicting(&fixture, "worker");
        let path = registry(&fixture).join("coordinator.json");
        fs::write(&path, "{}").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(manager
            .revive_evicted_token_transaction("worker", None)
            .is_err());
    }

    #[test]
    fn every_dry_shape_previews_the_carried_edge() {
        // Live interactive, dead under a stopped manager.
        let fixture = setup(&["coord"]);
        designate(&fixture);
        fixture.start(None);
        let manager = fixture.manager();
        let worker = manager.load("worker").unwrap();
        let stale = edge_to(&fixture, "gone", "gone-generation", "assigned");
        edit(&fixture, "worker", |d| d["managed_by"] = stale);
        fixture
            .client
            .dead_panes
            .lock()
            .unwrap()
            .insert(worker.pane_id.clone().unwrap());
        let plan = manager
            .revive("worker", true, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(plan["carried_edge"]["outcome"], "unowned", "{plan}");

        // A malformed departure marker blocks the dry plan, because
        // the real command fails closed on the same marker.
        let departures = registry(&fixture).join("departures");
        fs::create_dir_all(&departures).unwrap();
        fs::set_permissions(&departures, fs::Permissions::from_mode(0o700)).unwrap();
        let marker = departures.join("0123456789abcdef0123456789abcdef.json");
        fs::write(&marker, "{\"schema\": \"nope\"}").unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        let plan = manager
            .revive("worker", true, None, Duration::from_secs(30))
            .unwrap();
        // The lane is dead and running, so no skip is reachable
        // here; a conditional assertion would let the shape this
        // case exists for pass unexamined.
        assert_eq!(plan["action"], "blocked", "{plan}");
        assert_eq!(plan["carried_edge"]["outcome"], "unjudged", "{plan}");
        fs::remove_file(&marker).unwrap();

        // Live headless.
        manager
            .start_headless("lead", &fixture.root, headless_start())
            .unwrap();
        let stale = edge_to(&fixture, "gone", "gone-generation", "assigned");
        edit(&fixture, "lead", |d| d["managed_by"] = stale);
        let plan = manager
            .revive("lead", true, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(plan["carried_edge"]["outcome"], "unowned", "{plan}");

        // A ready journal previews its candidate, which is the record
        // the debt amendment will rejudge — an older build's candidate
        // included, since nobody rejudged that edge before the journal.
        let old = manager.load("worker").unwrap();
        let journal: Journal = serde_json::from_value(json!({
            "schema": "agentctl-revive/v1", "name": "worker",
            "old_token": old.token, "new_token": "worker-candidate",
            "phase": "ready", "started_at": 1.0,
            "old_directory_device": 1, "old_directory_inode": 2,
            "new_directory_device": 1, "new_directory_inode": 3,
            "old_record_sha256": "a".repeat(64),
            "stopped_record_sha256": "b".repeat(64),
            "ready_record_sha256": "c".repeat(64),
            "proof": {"kind": "missing", "pane_id": "w1:p1", "tab_id": "w1:t1",
                      "workspace_id": "w1", "cwd": fixture.root.display().to_string(),
                      "terminal_id": null, "reported_agent": null,
                      "reported_session_agent": null, "reported_session_value": null,
                      "shell": null, "shell_executable": null},
        }))
        .unwrap();
        let stage = registry(&fixture)
            .join(".revives")
            .join(&old.token)
            .join("new");
        fs::create_dir_all(&stage).unwrap();
        fs::set_permissions(&stage, fs::Permissions::from_mode(0o700)).unwrap();
        let mut candidate = document(&fixture, "worker");
        candidate["token"] = json!("worker-candidate");
        // The candidate carries a live coordinator edge the old record
        // doesn't, so judging the old record would preview the wrong
        // answer and this test can tell them apart.
        candidate["managed_by"] = edge(&fixture, "coord");
        agent::atomic_json(&stage.join("agent.json"), &candidate).unwrap();
        let plan = manager.pending_revive_plan(&journal, &old, b"{}");
        assert_eq!(plan["carried_edge"]["outcome"], "kept", "{plan}");
        assert_eq!(plan["carried_edge"]["manager"], "coord", "{plan}");
    }

    #[test]
    fn a_replace_plan_previews_the_edge_and_refuses_an_unjudged_registry() {
        let fixture = setup(&["coord"]);
        designate(&fixture);
        fixture
            .manager()
            .start(
                "mu-worker",
                &fixture.root,
                StartOptions {
                    harness: "muse".to_owned(),
                    harness_args: vec!["--approval-mode".to_owned(), "never".to_owned()],
                    ..StartOptions::default()
                },
            )
            .unwrap();
        let rule = "\u{2500}".repeat(40);
        *fixture.client.screen.lock().unwrap() = Some(format!(
            "old work\n{rule}\n\u{276f}\n{rule}\nmodel-a-preview \u{b7} xhigh \u{b7} /work \u{b7} YOLO\n"
        ));
        let stale = edge_to(&fixture, "gone", "gone-generation", "assigned");
        edit(&fixture, "mu-worker", |d| d["managed_by"] = stale);
        let options = ReplaceOptions {
            brief: "New work".to_owned(),
            sender_header: "[from coordinator via agentctl]".to_owned(),
            handoff: None,
            profile: None,
            model: None,
            effort: None,
            purpose: None,
            pending: ReplacePending::Refuse,
            when_idle: false,
            force: false,
            wait_idle: Duration::from_secs(30),
            startup_timeout: Duration::from_secs(30),
            stop_background_tasks: true,
            discard_queued_input: false,
            keep_bindings: false,
            new_name: None,
            bindings: RenameBindings::Refuse,
            brief_inspected: false,
            keep_checkout: false,
            task: None,
            bases: Vec::new(),
            branches: Vec::new(),
            expected_token: None,
            message_id: None,
        };
        let plan = fixture
            .manager()
            .replace_plan("mu-worker", &options)
            .unwrap();
        assert_eq!(plan["carried_edge"]["outcome"], "unowned", "{plan}");

        // The other half of the name: a plan that promises a launch
        // refuses a registry nobody can judge, rather than carrying
        // the unjudged edge as a footnote the real command would
        // then refuse over. The departure fence runs before the
        // carried edge here, so the refusal an operator reads is
        // the marker's own, remedy included, rather than the
        // carried edge's "can't be judged" wrapper around it.
        let marker = malformed_marker(&fixture);
        let error = fixture
            .manager()
            .replace_plan("mu-worker", &options)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("malformed departure marker")
                && error.contains("a corrupt marker can't be told from a departure")
                && error.contains("tree reads and writes stop until an operator removes it")
                && error.contains("`agentctl org audit` still lists what stands"),
            "{error}"
        );
        fs::remove_file(marker).unwrap();
        assert_eq!(
            fixture
                .manager()
                .replace_plan("mu-worker", &options)
                .unwrap()["carried_edge"]["outcome"],
            "unowned",
            "the refusal was the marker's, not the lane's"
        );
    }

    fn replace_options() -> ReplaceOptions {
        ReplaceOptions {
            brief: "Fix the parser".to_owned(),
            sender_header: "[from coordinator via agentctl]".to_owned(),
            handoff: None,
            profile: None,
            model: None,
            effort: None,
            purpose: Some("fix-parser".to_owned()),
            pending: ReplacePending::Refuse,
            when_idle: false,
            force: false,
            wait_idle: Duration::from_secs(30),
            startup_timeout: Duration::from_secs(30),
            stop_background_tasks: true,
            discard_queued_input: false,
            keep_bindings: false,
            new_name: Some("mu-parser".to_owned()),
            bindings: RenameBindings::Refuse,
            brief_inspected: false,
            keep_checkout: false,
            task: Some("parser-fix".to_owned()),
            bases: Vec::new(),
            branches: Vec::new(),
            expected_token: None,
            message_id: None,
        }
    }

    #[test]
    fn a_pure_preflight_reports_its_own_recycle_journal_and_recovers_nothing() {
        // Recovery finishes a slot recycle, so the judgement a severing
        // replace makes before it prepares anything — no lifecycle
        // lock held, screen checks still to come — may only report the
        // journal. The locked pass settles it.
        let fixture = setup(&["mu-worker"]);
        let manager = fixture.manager();
        let mut record = manager.load("mu-worker").unwrap();
        record.slot = Some("slot-a".to_owned());
        record.slot_project = Some(fixture.root.to_string_lossy().into_owned());
        record.pane_id = None;
        manager.save(&record).unwrap();
        let bin = fixture.root.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let log = fixture.root.join("wrkslots.log");
        let script = format!(
            r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
old='{{"slot":"slot-a","agent":"mu-worker","task":"old","purpose":"the-old-task","slot_type":"agent","machine":"host","generation":1,"owner":{{"pid":4242}},"owner_state":"live","handoff":null,"checkouts":[{{"name":"product","branch":"mu-worker/old","start_point":"0000000000000000000000000000000000000000","head":"0000000000000000000000000000000000000000","landed_ref":"refs/remotes/origin/main"}}]}}'
new='{{"slot":"slot-a","agent":"mu-parser","task":"parser-fix","purpose":"fix-parser","slot_type":"agent","machine":"host","generation":2,"owner":null,"owner_state":"indeterminate","owner_binding":"unbound","handoff":null,"checkouts":[{{"name":"product","branch":"mu-parser/parser-fix","start_point":"1111111111111111111111111111111111111111","head":"1111111111111111111111111111111111111111","landed_ref":"refs/remotes/origin/main"}}]}}'
journal='{{"journal":"FINISH.1.host.6.slot-a.journal","slot":"slot-a","kind":"recycle","schema":1,"actor_pid":4243,"alive":false,"state":"interrupted","age_seconds":3,"recover_command":"wrkslots recover --coordinator-pid PID --slot slot-a","recycle_target":{{"machine":"host","previous":{{"agent":"mu-worker","generation":1,"task":"old"}},"new_agent":"mu-parser","task":"parser-fix","purpose":"fix-parser","checkouts":[{{"name":"product","old_branch":"mu-worker/old","old_head":"0000000000000000000000000000000000000000","new_branch":"mu-parser/parser-fix","base_ref":"1111111111111111111111111111111111111111","base_sha":"1111111111111111111111111111111111111111"}}]}},"reason":"actor PID 4243 is dead"}}'
case "$*" in
*status*)
  if [ -e '{log}.recycled' ]; then row=$new; journals='[]'; else row=$old; journals="[$journal]"; fi
  printf '{{"active":[%s],"interrupted_journals":%s}}\n' "$row" "$journals" ;;
*recover*) touch '{log}.recycled'; echo recovered ;;
*) echo "unexpected: $*" >&2; exit 2 ;;
esac
"#,
            log = log.display()
        );
        fs::write(bin.join("wrkslots"), script).unwrap();
        fs::set_permissions(bin.join("wrkslots"), fs::Permissions::from_mode(0o755)).unwrap();
        let plan = json!({
            "slot": "slot-a", "machine": "host", "generation": 1,
            "previous": {"agent": "mu-worker", "generation": 1, "task": "old"},
            "agent": "mu-parser", "task": "parser-fix", "purpose": "fix-parser",
            "checkouts": [{"name": "product", "old_branch": "mu-worker/old",
                "old_head": "0000000000000000000000000000000000000000",
                "branch": "mu-parser/parser-fix",
                "base_ref": "refs/remotes/origin/main",
                "base_sha": "1111111111111111111111111111111111111111"}],
        });
        let options = replace_options();

        let (answer, judged) = manager
            .recycle_slot(&record, &options, true, Some(&plan), false, true)
            .unwrap();
        assert_eq!(answer["own_recycle_journal"], true, "{answer}");
        assert!(judged.is_none());
        let calls = fs::read_to_string(&log).unwrap();
        assert!(
            !calls.contains("recover"),
            "a pure pass recovers nothing: {calls}"
        );
        assert!(!fixture.root.join("wrkslots.log.recycled").exists());
        // And the pure exit judgement reads that answer as something
        // the locked pass settles, not as a refusal.
        assert_eq!(
            judge_exit(ExitFacts {
                queue_unreadable: false,
                pane_unreadable: false,
                waiting: 0,
                pending: Some(ReplacePending::Refuse),
                draft: false,
                may_clear_draft: false,
                own_recycle_journal: answer["own_recycle_journal"] == true,
                slot_or_screen_refusal: false,
            }),
            ExitJudgement::LockedPassWillSettle
        );

        let (answer, _) = manager
            .recycle_slot(&record, &options, true, Some(&plan), false, false)
            .unwrap();
        assert_eq!(answer["recognized"], true, "{answer}");
        assert!(fs::read_to_string(&log).unwrap().contains("recover"));
    }

    fn corrupt(fixture: &Fixture, name: &str) {
        let path = directory(fixture, name).join("agent.json");
        fs::write(&path, "{not json").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn malformed_marker(fixture: &Fixture) -> PathBuf {
        let departures = registry(fixture).join("departures");
        fs::create_dir_all(&departures).unwrap();
        fs::set_permissions(&departures, fs::Permissions::from_mode(0o700)).unwrap();
        let marker = departures.join("0123456789abcdef0123456789abcdef.json");
        fs::write(&marker, "{\"schema\": \"nope\"}").unwrap();
        fs::set_permissions(&marker, fs::Permissions::from_mode(0o600)).unwrap();
        marker
    }

    /// One ready revive journal on disk, spelled the way the scan
    /// reads it, for a lane a crash left mid-revive.
    fn standing_journal(fixture: &Fixture, name: &str, old_token: &str, new_token: &str) {
        let directory = registry(fixture).join(".revives");
        agent::create_private_directory(&directory, "revive journal directory", false, false)
            .unwrap();
        agent::atomic_json(
            &directory.join(format!("{old_token}.json")),
            &json!({
                "schema": "agentctl-revive/v1", "name": name,
                "old_token": old_token, "new_token": new_token,
                "phase": "ready", "started_at": 1.0,
                "old_directory_device": 1, "old_directory_inode": 2,
                "new_directory_device": 1, "new_directory_inode": 3,
                "old_record_sha256": "a".repeat(64),
                "stopped_record_sha256": "b".repeat(64),
                "ready_record_sha256": "c".repeat(64),
                "proof": {"kind": "missing", "pane_id": "w1:p1", "tab_id": "w1:t1",
                          "workspace_id": "w1", "cwd": fixture.root.display().to_string(),
                          "terminal_id": null, "reported_agent": null,
                          "reported_session_agent": null, "reported_session_value": null,
                          "shell": null, "shell_executable": null},
            }),
        )
        .unwrap();
    }

    #[test]
    fn an_archived_headless_refusal_leaves_the_record_archived() {
        // The blocker's whole shape. The rename used to come first,
        // so a malformed departure marker refused beside a live
        // `stopped` record; once an operator removed the marker,
        // `--archived` saw that record first and handed it to a live
        // revive, which refuses a lifecycle that isn't running.
        let fixture = setup(&["coord"]);
        designate(&fixture);
        let manager = fixture.manager();
        manager
            .start_headless("lead", &fixture.root, headless_start())
            .unwrap();
        let record = manager.load("lead").unwrap();
        let under_coord = edge(&fixture, "coord");
        edit(&fixture, "lead", |d| {
            d["managed_by"] = under_coord;
            d["lifecycle"] = json!("stopped");
        });
        let archive = registry(&fixture).join("archive");
        fs::create_dir_all(&archive).unwrap();
        let archived = archive.join(format!("lead-{}", record.token));
        fs::rename(manager.directory("lead").unwrap(), &archived).unwrap();
        let before = fs::read(archived.join("agent.json")).unwrap();
        let marker = malformed_marker(&fixture);
        let launches = super::super::headless::pretend_wrapper_launch(spawned());

        let error = manager
            .revive_archived("lead", false, None, Duration::from_secs(30))
            .unwrap_err()
            .to_string();
        assert!(error.contains("malformed departure marker"), "{error}");
        assert_eq!(
            fs::read(archived.join("agent.json")).unwrap(),
            before,
            "the refusal rewrote the archive"
        );
        assert!(
            manager.read_record("lead").is_err() && manager.record_absent("lead").unwrap(),
            "the refusal stranded a live record"
        );
        assert!(launches.calls().is_empty());

        // The operator removes the marker, and the same command now
        // brings the lane back whole through the fake wrapper.
        fs::remove_file(&marker).unwrap();
        let result = manager
            .revive_archived("lead", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["revived"], true, "{result}");
        assert_eq!(result["carried_edge"]["outcome"], "kept", "{result}");
        assert_eq!(launches.calls(), ["lead"]);
        assert!(!archived.exists());
        let lead = document(&fixture, "lead");
        assert_eq!(lead["lifecycle"], "running", "{lead}");
        assert_eq!(lead["managed_by"]["agent"], "coord", "{lead}");
    }

    #[test]
    fn an_archived_interactive_refusal_leaves_the_record_archived() {
        let fixture = setup(&["coord", "worker"]);
        designate(&fixture);
        edit(&fixture, "worker", |d| d["lifecycle"] = json!("stopped"));
        let manager = fixture.manager();
        let archive = registry(&fixture).join("archive");
        fs::create_dir_all(&archive).unwrap();
        let archived = archive.join("worker-worker-generation");
        fs::rename(manager.directory("worker").unwrap(), &archived).unwrap();
        let before = fs::read(archived.join("agent.json")).unwrap();
        malformed_marker(&fixture);

        let error = manager
            .revive_archived("worker", false, None, Duration::from_secs(30))
            .unwrap_err()
            .to_string();
        assert!(error.contains("malformed departure marker"), "{error}");
        assert_eq!(fs::read(archived.join("agent.json")).unwrap(), before);
        assert!(manager.record_absent("worker").unwrap());
    }

    /// A worker owing one debt under a granted lead, for the
    /// corruption cases: what changes between them is only which
    /// record won't decode.
    fn owing_worker(names: &[&str]) -> Fixture {
        let fixture = setup(names);
        designate(&fixture);
        grant(&fixture, "lead");
        let under_coord = edge(&fixture, "coord");
        edit(&fixture, "lead", |d| d["managed_by"] = under_coord);
        let under_lead = edge(&fixture, "lead");
        edit(&fixture, "worker", |d| d["managed_by"] = under_lead);
        write_revive_debt(
            &registry(&fixture),
            &debt("worker", "worker-generation", &["old-one"], 100.0),
        )
        .unwrap();
        fixture
    }

    #[test]
    fn a_corrupt_neighbour_warns_while_a_corrupt_manager_blocks() {
        // One corrupt record used to block every revive debt in the
        // registry, whatever the amendment actually read.
        let fixture = owing_worker(&["coord", "lead", "worker", "stranger"]);
        corrupt(&fixture, "stranger");
        let result = fixture
            .manager()
            .revive("worker", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["revive_debt_standing"], false, "{result}");
        let outcome = &result["debt_outcomes"][0];
        assert_eq!(outcome["outcome"], "amended", "{result}");
        assert!(
            outcome["unreadable"].to_string().contains("stranger"),
            "{result}"
        );
        assert!(
            outcome["warnings"].to_string().contains("stranger"),
            "the neighbour is named, not dropped: {result}"
        );
        assert!(revive_debts(&registry(&fixture)).unwrap().is_empty());
        assert_eq!(
            document(&fixture, "worker")["managed_by"]["agent"],
            "lead",
            "the chain resolved whole among readable records"
        );

        // The manager itself is the opposite answer. Edges resolve
        // by token, so an unreadable record can't be excluded as
        // that manager, and rejudging past it would mark the lane
        // unowned over a record somebody only has to repair.
        let fixture = owing_worker(&["coord", "lead", "worker"]);
        corrupt(&fixture, "lead");
        let result = fixture
            .manager()
            .revive("worker", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["revive_debt_standing"], true, "{result}");
        let outcome = &result["debt_outcomes"][0];
        assert_eq!(outcome["outcome"], "unreadable-record", "{result}");
        assert!(
            outcome["finding"].to_string().contains("recorded manager"),
            "the finding says why this one blocks: {result}"
        );
        assert_eq!(revive_debts(&registry(&fixture)).unwrap().len(), 1);
        assert_eq!(
            document(&fixture, "worker")["managed_by"]["agent"],
            "lead",
            "nothing rejudged the edge past the corrupt manager"
        );

        // So is the designated coordinator, whose identity decides
        // whether the lead's grant still authorizes anything.
        let fixture = owing_worker(&["coord", "lead", "worker"]);
        corrupt(&fixture, "coord");
        let result = fixture
            .manager()
            .revive("worker", false, None, Duration::from_secs(30))
            .unwrap();
        assert_eq!(result["revive_debt_standing"], true, "{result}");
        assert!(
            result["debt_outcomes"][0]["finding"]
                .to_string()
                .contains("designated coordinator"),
            "{result}"
        );
        assert_eq!(revive_debts(&registry(&fixture)).unwrap().len(), 1);
    }

    #[test]
    fn a_live_handover_target_with_a_journal_and_a_debt_isnt_designated() {
        // A journal wins inside a revive, which is right for the
        // revive and was wrong for everyone else: the settlement
        // answered nothing, a live target read as clear, and the
        // handover designated it beside both the journal and the
        // debt, with its edge never rejudged.
        let fixture = setup(&["coord-old", "coord-new"]);
        let manager = fixture.manager();
        manager
            .coordinator_set_in("coord-old", &fixture.root.join("none"))
            .unwrap();
        write_revive_debt(
            &registry(&fixture),
            &debt("coord-new", "coord-new-generation", &["old-one"], 100.0),
        )
        .unwrap();
        standing_journal(&fixture, "coord-new", "old-one", "coord-new-generation");

        let settled = manager
            .settle_revive_debts_for("coord-new")
            .unwrap()
            .unwrap();
        assert_eq!(settled["revive_debt_standing"], true, "{settled}");
        assert_eq!(settled["journal_standing"], true, "{settled}");

        // The journal has to arrive after the handover's opening
        // load for this to test the debt refusal at all: staged
        // before it, that load refuses the name as an incomplete
        // revive and the settlement never runs. So the journal goes,
        // the old lane's lifecycle lock is held here, and the
        // handover — which loads its target before it judges the
        // old lane's stop under that lock — gets the journal back
        // while it waits. The registered waiter is the event that
        // proves the load already happened, the way the
        // direct-report lock tests stage their replacements; no
        // sleep decides the order.
        fs::remove_file(registry(&fixture).join(".revives/old-one.json")).unwrap();
        let holder = manager.lock("coord-old").unwrap();
        let error = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| {
                manager
                    .handover("coord-old", "coord-new")
                    .map_err(|error| error.to_string())
            });
            let deadline = std::time::Instant::now() + Duration::from_secs(30);
            loop {
                let report = crate::lock_wait::contention(&registry(&fixture), "coord-old");
                if report["waiters"]
                    .as_array()
                    .is_some_and(|list| !list.is_empty())
                {
                    break;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the handover never registered as a waiter: {report}"
                );
                std::thread::sleep(Duration::from_millis(5));
            }
            standing_journal(&fixture, "coord-new", "old-one", "coord-new-generation");
            drop(holder);
            waiting.join().unwrap()
        })
        .unwrap_err();
        assert!(
            error.contains("revive debt") && error.contains("designated nobody"),
            "the debt refusal is the one under test: {error}"
        );
        assert_eq!(
            manager.designated_coordinator().unwrap().as_deref(),
            Some("coord-old"),
            "the designation moved beside an unsettled journal and debt"
        );
        assert_eq!(manager.load("coord-old").unwrap().lifecycle, "running");
        assert_eq!(revive_debts(&registry(&fixture)).unwrap().len(), 1);
        assert_eq!(journals(&registry(&fixture)).unwrap().len(), 1);
    }

    #[test]
    fn a_timeout_names_every_attempts_reports() {
        use super::super::coordination::{DeparturePreparation, RehomedReport};
        let preparation = |nonce: &str, reports: &[&str]| DeparturePreparation {
            nonce: Some(nonce.to_owned()),
            token: "worker-generation".to_owned(),
            reports: reports
                .iter()
                .map(|name| RehomedReport {
                    name: (*name).to_owned(),
                    destination: Some("coord".to_owned()),
                })
                .collect(),
            warnings: vec!["the same warning".to_owned()],
            unreadable: Vec::new(),
        };
        let mut attempt = DepartureAttempt::from_preparation(
            "worker",
            preparation("nonce-one", &["helper"]),
            None,
        )
        .unwrap();
        // Work arrived, the marker went, and the re-wait prepared
        // again under a new nonce. The first attempt's span stays
        // moved either way, so the timeout has to name both.
        attempt
            .absorb_attempt(preparation("nonce-two", &["parked", "late"]))
            .unwrap();
        let note = attempt.moved_words();
        for named in ["nonce-one", "helper", "nonce-two", "parked", "late"] {
            assert!(note.contains(named), "{named} missing from {note}");
        }
        assert_eq!(
            note.matches("the same warning").count(),
            1,
            "a warning judged again isn't a new fact: {note}"
        );
        assert_eq!(attempt.moved_document().as_array().unwrap().len(), 2);
        assert_eq!(attempt.nonce, "nonce-two");
    }
}
