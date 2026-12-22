//! Who holds an agent's lifecycle lock, and who is waiting for it (#556 chat-delivery-latency).
//!
//! Every managed send to an agent holds the agent's lifecycle lock from enqueue until the
//! delivery is confirmed, so senders to a busy agent wait for one another, and nothing on screen
//! said so: a chat request could wait half an hour behind other agents' messages while its
//! sender looked idle. This module makes that wait observable without adding work to an
//! uncontended send.
//!
//! - A sender that finds the lock taken writes a waiter record,
//!   `REGISTRY/.waiting/<agent>/<pid>-<n>.json` (`pid`, `starttime_ticks`, `priority`, `rank`,
//!   `since`, `comm`, and the agentctl subcommand and target agent where derivable), and removes
//!   it once it holds the lock or gives up. A record whose process is gone is ignored by readers.
//!   `rank` is `urgent`, `watcher`, or `ordinary` (#2834 agentctl-delivery-lag), and `priority`
//!   stays true only for urgent, so a build that knows only the boolean reads the same record;
//!   a record with no `rank` is an older build's, read as urgent when its `priority` is true.
//! - The holder needs no record: Linux lists every `flock` holder in `/proc/locks`, which also
//!   finds holders started by older agentctl builds.
//!
//! Reports name a process by `pid`, `comm` and, for an agentctl process, its subcommand and
//! target agent (#2217 agentctl-lock-contention-no-argv) — never by its raw command line, which
//! can hold private paths or credentials passed as arguments. The argument vector is read only
//! to derive those two fields and is never itself reported.
//!
//! [`contention`] reads both, and [`describe`] turns the result into one sentence for a status
//! line or an alert.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use agent_queue::fsio::LockRank;
use serde_json::{json, Value};

/// Longest process name (`comm`) a report carries: the kernel's own limit
/// (`TASK_COMM_LEN` − 1 visible bytes).
const COMM_CHARS: usize = 15;

/// Subcommands whose first positional argument is the target agent's name. Only for these is
/// an agent name derived from a process's arguments (#2217); any other subcommand's arguments
/// stay unreported.
const AGENT_SUBCOMMANDS: &[&str] = &[
    "adopt",
    "approvals",
    "console",
    "drain",
    "handback",
    "rename",
    "revive",
    "send",
    "start",
    "status",
    "stop",
    "strict-resume",
    "tail",
    "takeover",
];

/// Top-level options that take a value, aliases included (`--state` for
/// `--registry`), with `-C` beside them in [`agentctl_action`]. Only these
/// may stand, with their value, before a subcommand [`agentctl_action`]
/// reports (#2290
/// agentctl-remaining-cmdline-in-output): an option this list does not
/// name might take a value, and that value must never be mistaken for
/// the subcommand. A CLI test holds the list to the real parser.
pub(crate) const TOP_LEVEL_VALUE_OPTIONS: &[&str] = &[
    "--agentcloud-url",
    "--agentcloudctl-bin",
    "--agentterm-bin",
    "--chdir",
    "--from-session",
    "--herdr-bin",
    "--registry",
    "--state",
    "--term-backend",
    "--tmux-bin",
    "--tmux-socket",
];

/// Top-level options that take no value. `--help` and `--version` are
/// absent on purpose: each ends the parse, so no subcommand follows one.
pub(crate) const TOP_LEVEL_FLAG_OPTIONS: &[&str] = &["--show-tokens", "--userguide"];

/// Every subcommand a report may name, `adv` included. A token
/// outside this list is reported as nothing, never echoed (#2290);
/// clap's own `help` is absent because it only prints help and exits.
/// A CLI test holds the list to the real parser plus `adv`, which the
/// prescan owns rather than the parser, so a new subcommand fails
/// that test until it is listed here, and is omitted from reports
/// until then. A report never actually says `adv`: the tier table
/// canonicalises the line first, and an `adv` the scan couldn't
/// place names nothing.
pub(crate) const SUBCOMMANDS: &[&str] = &[
    "adopt",
    "adv",
    "alias",
    "anchor",
    "answer",
    "approvals",
    "approve",
    "attach",
    "attach-self",
    "bind-profile",
    "bind-session",
    "cancel",
    "capabilities",
    "chat",
    "codex-goal",
    "command-guard-hook",
    "compact",
    "console",
    "coordinator",
    "delegate",
    "deny",
    "doctor",
    "drain",
    "failed",
    "goal",
    "handback",
    "handover",
    "headless-codex-exec-relay",
    "headless-muse-exec-relay",
    "health",
    "history",
    "hold",
    "idle",
    "inbox",
    "install-units",
    "interrupt",
    "kill-pid",
    "lean-hook",
    "list",
    "manage",
    "mcp",
    "migrate",
    "migrate-layout",
    "move",
    "org",
    "pacing",
    "pause",
    "profiles",
    "progress",
    "promote",
    "prompts",
    "purpose",
    "queue",
    "quickstart",
    "read",
    "rebind-slot",
    "receipt",
    "recovery",
    "redact",
    "rename",
    "repair",
    "replace",
    "requests",
    "reset",
    "restart",
    "restore",
    "restore-teams",
    "resume",
    "retire-stale-registration",
    "revive",
    "run-headless",
    "send",
    "services",
    "set",
    "set-effort",
    "set-model",
    "shutdown",
    "skill",
    "start",
    "start-recovery",
    "status",
    "stop",
    "strict-check",
    "strict-resume",
    "tabs",
    "tail",
    "takeover",
    "takeover-hold",
    "team",
    "trampoline",
    "tree",
    "turnover",
    "userguide",
    "wait",
    "watch",
    "watch-agents",
];

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// Where `agent`'s locks are: beside its directory's layout (#593 registry-agents-subdir). A
/// name that cannot be located (one in both layouts) answers layout 2, whose lock no older build
/// takes; whoever uses that name will meet the conflict.
fn lock_location(registry: &Path, agent: &str) -> agent_queue::registry::Location {
    agent_queue::registry::locate(registry, agent)
        .unwrap_or(agent_queue::registry::Location::Current)
}

/// The lifecycle lock file of `agent` in `registry`: `locks/<agent>.lock`, or `.<agent>.lock` for
/// an agent still in layout 1.
#[must_use]
pub fn lock_path(registry: &Path, agent: &str) -> PathBuf {
    agent_queue::registry::lock_paths(registry, agent, lock_location(registry, agent)).lifecycle
}

/// The urgent gate for `agent`'s lifecycle lock, under the rank companion's
/// old name: see the queue library's ranked locks (`lock_exclusive_ranked_all`).
#[must_use]
pub fn urgent_gate_path(registry: &Path, agent: &str) -> PathBuf {
    agent_queue::registry::lock_paths(registry, agent, lock_location(registry, agent)).urgent_gate
}

/// The watcher gate for `agent`'s lifecycle lock (#2834).
#[must_use]
pub fn watcher_gate_path(registry: &Path, agent: &str) -> PathBuf {
    agent_queue::registry::lock_paths(registry, agent, lock_location(registry, agent)).watcher_gate
}

fn waiting_directory(registry: &Path, agent: &str) -> PathBuf {
    registry.join(".waiting").join(agent)
}

/// The name of process `pid` (`/proc/PID/comm`, at most [`COMM_CHARS`] bytes), or `None` when
/// it cannot be read (the process is gone, or belongs to another user).
fn comm_of_process(pid: u64) -> Option<String> {
    let raw = fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let name = raw.trim_end_matches(['\n', '\r']);
    (!name.is_empty()).then(|| name.chars().take(COMM_CHARS).collect())
}

/// The name of process `pid`, for a report, or `None` when it cannot be read.
#[must_use]
pub(crate) fn comm_of(pid: u64) -> Option<String> {
    comm_of_process(pid)
}

/// The argument vector of process `pid`, read only to derive the fields
/// [`agentctl_action`] returns; it is never itself put in a report (#2217).
pub(crate) fn arguments_of(pid: u64) -> Option<Vec<String>> {
    parse_arguments(&fs::read(format!("/proc/{pid}/cmdline")).ok()?)
}

/// The argument vector in raw `/proc/PID/cmdline` bytes, or `None` for an
/// empty file. Only the one trailing NUL terminator is stripped: an empty
/// argument keeps its position (#2290), because dropping it would shift
/// every later token — a prompt included — into a proved position in
/// [`agentctl_action`].
fn parse_arguments(raw: &[u8]) -> Option<Vec<String>> {
    if raw.is_empty() {
        return None;
    }
    let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
    Some(
        raw.split(|byte| *byte == 0)
            .map(|word| String::from_utf8_lossy(word).into_owned())
            .collect(),
    )
}

/// The agentctl subcommand and target agent a process's arguments name, without exposing the
/// arguments themselves (#2217): `("send", Some("liaison"))` for `agentctl send liaison …`.
/// `None` when the process is not an agentctl process or names no subcommand this build can
/// prove.
///
/// Fail closed (#2290). Before the subcommand, only the listed top-level
/// options may stand, a value option with its value in either spelling and
/// `-C` in any of the three clap accepts (`-C DIR`, `-CDIR`, `-C=DIR`);
/// any other dashed token ends the derivation, because its value could
/// be the next token. The subcommand itself must be in [`SUBCOMMANDS`],
/// so no argument text is ever echoed as one. An agent is derived only
/// for [`AGENT_SUBCOMMANDS`] and only from the token directly after the
/// subcommand, when it has the registry's agent-name shape: an option
/// first (`send --message-id ID lane …`, `send --file PATH lane`) means
/// the positional is not proved here, so none is named, rather than
/// guessing which later token a subcommand option leaves. A `send`
/// carrying `--to-manager` or `--to-children` anywhere names no agent
/// either, because its first positional is then the prompt text, even
/// when the flag follows it. An `adv` line is canonicalised through
/// the tier table before any of that, so a holder is named by the
/// command it runs (`adv recovery takeover lane` is `takeover`, with
/// its agent) and a prefixed spelling either comes back whole or
/// names nothing at all.
fn agentctl_action(arguments: &[String]) -> Option<(String, Option<String>)> {
    let program = arguments.first()?;
    if Path::new(program).file_name()?.to_str()? != "agentctl" {
        return None;
    }
    let line = crate::cli_tier::canonical_arguments(&arguments[1..])?;
    let mut rest = line.iter().map(String::as_str);
    let token = loop {
        let token = rest.next()?;
        if token == "-C" {
            rest.next()?;
            continue;
        }
        if token.starts_with("-C") && token.len() > 2 {
            // `-CDIR` and `-C=DIR` carry the directory in the token, so
            // there's no following value to mistake for the subcommand.
            continue;
        }
        if TOP_LEVEL_VALUE_OPTIONS.contains(&token) {
            rest.next()?;
            continue;
        }
        if TOP_LEVEL_FLAG_OPTIONS.contains(&token)
            || token
                .split_once('=')
                .is_some_and(|(name, _)| TOP_LEVEL_VALUE_OPTIONS.contains(&name))
        {
            continue;
        }
        if token.starts_with('-') {
            return None;
        }
        break token;
    };
    if token == "adv" {
        // Still standing here, it sat behind a word the tier scan
        // couldn't place — `--userguide adv ...` and its kin run no
        // command at all — so there's no action to name.
        return None;
    }
    let subcommand = *SUBCOMMANDS.iter().find(|known| **known == token)?;
    let rest: Vec<&str> = rest.collect();
    let prompt_positional = subcommand == "send"
        && rest.iter().any(|token| {
            matches!(
                token.split('=').next(),
                Some("--to-manager" | "--to-children")
            )
        });
    let agent = (AGENT_SUBCOMMANDS.contains(&subcommand) && !prompt_positional)
        .then(|| rest.first().copied())
        .flatten()
        .filter(|token| agent_queue::registry::is_agent_name(token))
        .map(str::to_owned);
    Some((subcommand.to_owned(), agent))
}

/// How a report names process `pid`: `{"pid", "comm", "subcommand", "agent"}`, with `comm`
/// absent when the process cannot be read and `subcommand`/`agent` present only for an
/// agentctl process whose arguments name them. The raw command line never appears (#2217).
fn process_report(pid: u64) -> Value {
    report_for(pid, comm_of_process(pid), arguments_of(pid).as_deref())
}

/// [`process_report`] from its read pieces, so tests can plant arguments.
pub(crate) fn report_for(pid: u64, comm: Option<String>, arguments: Option<&[String]>) -> Value {
    let mut report = json!({"pid": pid});
    if let Some(comm) = comm {
        report["comm"] = json!(comm);
    }
    if let Some((subcommand, agent)) = arguments.and_then(agentctl_action) {
        report["subcommand"] = json!(subcommand);
        if let Some(agent) = agent {
            report["agent"] = json!(agent);
        }
    }
    report
}

/// A waiter record, removed when dropped.
#[derive(Debug)]
pub struct Waiting {
    path: PathBuf,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        // Leave no directories behind either: a caller that only waited (a
        // refused revive, a send that never got the lock) must not change the
        // registry tree. `remove_dir` only succeeds when the directory is
        // empty, so a concurrent waiter's record is never disturbed.
        if let Some(agent_directory) = self.path.parent() {
            let _ = fs::remove_dir(agent_directory);
            if let Some(waiting_root) = agent_directory.parent() {
                let _ = fs::remove_dir(waiting_root);
            }
        }
    }
}

/// Record that this process is waiting for `agent`'s lifecycle lock at `rank`.
/// Best effort: a record that cannot be written only makes the wait less
/// visible, so it never stops the send, and `None` is returned.
pub fn register(registry: &Path, agent: &str, rank: LockRank) -> Option<Waiting> {
    let directory = waiting_directory(registry, agent);
    crate::agent::create_private_directory(&directory, "lock waiter directory", true, true).ok()?;
    // Records left by senders that died while waiting are removed here, by a writer; readers
    // only skip them.
    if let Ok(entries) = fs::read_dir(&directory) {
        for entry in entries.flatten() {
            if entry.file_name().to_string_lossy().ends_with(".json")
                && live_record(&entry.path()).is_none()
            {
                let _ = fs::remove_file(entry.path());
            }
        }
    }
    let pid = u64::from(std::process::id());
    let starttime_ticks = agent_queue::identity::read_process_stat(pid)
        .ok()??
        .starttime_ticks;
    let path = directory.join(format!(
        "{pid}-{}.json",
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    // The record names this process the way a report does (#2217): `comm` plus the derived
    // subcommand and agent — never the raw command line other processes will read back.
    let mut record = json!({
        "pid": pid,
        "starttime_ticks": starttime_ticks,
        // One additive key (#2834): `priority` stays true only for urgent,
        // so a build that knows only the boolean reads this record as it
        // always did, and a watcher waiter never reads as a priority sender.
        "priority": rank == LockRank::Urgent,
        "rank": rank.as_str(),
        "since": now(),
        "comm": comm_of_process(pid),
    });
    let own_arguments: Vec<String> = std::env::args().collect();
    if let Some((subcommand, agent)) = agentctl_action(&own_arguments) {
        record["subcommand"] = json!(subcommand);
        if let Some(agent) = agent {
            record["agent"] = json!(agent);
        }
    }
    crate::agent::atomic_json(&path, &record).ok()?;
    Some(Waiting { path })
}

/// The waiter record at `path`, when it can be read and its process is still the one that
/// wrote it: a record left by a process that is gone, or whose PID was reused, is stale.
fn live_record(path: &Path) -> Option<Value> {
    let record: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let pid = record.get("pid")?.as_u64()?;
    let ticks = record.get("starttime_ticks")?.as_u64()?;
    matches!(
        agent_queue::identity::read_process_stat(pid),
        Ok(Some(stat)) if stat.starttime_ticks == ticks
    )
    .then_some(record)
}

/// The rank a waiter record names (#2834): its `rank` key when this build
/// knows the name, else the older boolean — an old `priority` record is
/// urgent, and anything else ordinary. An older watcher or chat priority
/// sender wrote `priority: true` on the gate that is now the urgent gate,
/// so urgent is also the rank its gate still holds.
fn record_rank(record: &Value) -> LockRank {
    record
        .get("rank")
        .and_then(Value::as_str)
        .and_then(LockRank::from_name)
        .unwrap_or(
            if record.get("priority").and_then(Value::as_bool) == Some(true) {
                LockRank::Urgent
            } else {
                LockRank::Ordinary
            },
        )
}

/// The live waiter records for `agent`, the longest waiting first.
fn waiters(registry: &Path, agent: &str, at: f64) -> Vec<Value> {
    let Ok(entries) = fs::read_dir(waiting_directory(registry, agent)) else {
        return Vec::new();
    };
    let mut found: Vec<(f64, Value)> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(".json"))
        .filter_map(|entry| {
            let record = live_record(&entry.path())?;
            let pid = record.get("pid")?.as_u64()?;
            let since = record.get("since")?.as_f64()?;
            // The identity is re-derived from the live process, so a record written by an
            // older build (which stored the raw command line) never surfaces it (#2217).
            let mut waiter = process_report(pid);
            let rank = record_rank(&record);
            waiter["priority"] = json!(rank == LockRank::Urgent);
            waiter["rank"] = json!(rank.as_str());
            waiter["waiting_seconds"] = json!((at - since).max(0.0).round());
            Some((since, waiter))
        })
        .collect();
    found.sort_by(|left, right| left.0.total_cmp(&right.0));
    found.into_iter().map(|(_, waiter)| waiter).collect()
}

/// The processes holding a `flock` on a file with inode `inode`, from the text of
/// `/proc/locks`, each with the device numbers printed there. Waiting entries (`->`) are
/// skipped.
fn flock_holders(locks: &str, inode: u64) -> Vec<(u32, u32, u64)> {
    locks
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // "N: FLOCK ADVISORY WRITE PID MAJ:MIN:INODE START END"
            if fields.get(1) != Some(&"FLOCK") {
                return None;
            }
            let mut place = fields.get(5)?.split(':');
            let major = u32::from_str_radix(place.next()?, 16).ok()?;
            let minor = u32::from_str_radix(place.next()?, 16).ok()?;
            let file_inode: u64 = place.next()?.parse().ok()?;
            (file_inode == inode).then_some((major, minor, fields.get(4)?.parse().ok()?))
        })
        .collect()
}

/// Whether process `pid` has a file with device `device` and inode `inode` open.
fn has_open(pid: u64, device: u64, inode: u64) -> bool {
    fs::read_dir(format!("/proc/{pid}/fd")).is_ok_and(|entries| {
        entries.flatten().any(|entry| {
            fs::metadata(entry.path())
                .is_ok_and(|metadata| metadata.dev() == device && metadata.ino() == inode)
        })
    })
}

/// The holder of a `flock` on the file with device `device` and inode `inode`. `/proc/locks`
/// prints the filesystem's device, which on some filesystems (a btrfs subvolume, for one)
/// differs from the device `stat` reports, so a holder on another device is accepted only when
/// it has the file itself open.
fn flock_holder(locks: &str, device: u64, inode: u64) -> Option<u64> {
    let (major, minor) = (libc::major(device), libc::minor(device));
    let holders = flock_holders(locks, inode);
    holders
        .iter()
        .find(|(file_major, file_minor, _)| (*file_major, *file_minor) == (major, minor))
        .or_else(|| {
            holders
                .iter()
                .find(|(_, _, pid)| has_open(*pid, device, inode))
        })
        .map(|(_, _, pid)| *pid)
}

/// The process holding a `flock` on the file at `path`, if any (reads `/proc/locks`).
#[must_use]
pub(crate) fn holder_of(path: &Path) -> Option<u64> {
    let metadata = fs::metadata(path).ok()?;
    let locks = fs::read_to_string("/proc/locks").ok()?;
    flock_holder(&locks, metadata.dev(), metadata.ino())
}

/// Who holds `agent`'s lifecycle lock in `registry` and who is waiting for it:
/// `{"holder": {"pid", "comm", "subcommand", "agent"} | null, "waiters": [{"pid", "comm",
/// "subcommand", "agent", "priority", "rank", "waiting_seconds"}]}`, waiters longest first. Each
/// process is named by pid, `comm` and, for an agentctl process, its subcommand and target
/// agent — never by its raw command line (#2217). Reads only; never takes the lock.
#[must_use]
pub fn contention(registry: &Path, agent: &str) -> Value {
    let at = now();
    let holder = fs::metadata(lock_path(registry, agent))
        .ok()
        .and_then(|metadata| {
            let locks = fs::read_to_string("/proc/locks").ok()?;
            flock_holder(&locks, metadata.dev(), metadata.ino())
        })
        .map(process_report);
    json!({
        "holder": holder,
        "waiters": waiters(registry, agent, at),
    })
}

/// Whether a ranked waiter at or above `own` is waiting for `agent`'s
/// lifecycle lock (records only, no `/proc/locks` scan): a drain about to
/// re-take the lock checks this at each release and yields (#2683, ranks
/// #2834). Ordinary work yields to a watcher or urgent waiter, watcher work
/// to a watcher or urgent waiter, and urgent work only to another urgent
/// waiter — never to a lower rank, and never to ordinary work, whose race
/// the gates already settle.
#[must_use]
pub fn has_ranked_waiter(registry: &Path, agent: &str, own: LockRank) -> bool {
    waiters(registry, agent, now()).iter().any(|waiter| {
        let rank = record_rank(waiter);
        rank != LockRank::Ordinary && rank >= own
    })
}

/// The longest any sender has been waiting, in seconds, in a [`contention`] report.
#[must_use]
pub fn longest_wait(report: &Value) -> f64 {
    report["waiters"]
        .as_array()
        .and_then(|waiters| waiters.first())
        .and_then(|waiter| waiter["waiting_seconds"].as_f64())
        .unwrap_or(0.0)
}

pub(crate) fn who(process: &Value) -> String {
    let pid = process["pid"].as_u64().unwrap_or_default();
    let mut name = format!("PID {pid}");
    if let Some(comm) = process["comm"].as_str() {
        name.push_str(&format!(" ({comm}"));
        if let Some(subcommand) = process["subcommand"].as_str() {
            name.push_str(&format!(" {subcommand}"));
            if let Some(agent) = process["agent"].as_str() {
                name.push_str(&format!(" {agent}"));
            }
        }
        name.push(')');
    }
    name
}

/// One sentence for a [`contention`] report, or `None` when nobody is waiting.
#[must_use]
pub fn describe(agent: &str, report: &Value) -> Option<String> {
    let waiters = report["waiters"]
        .as_array()
        .filter(|list| !list.is_empty())?;
    let longest = &waiters[0];
    let minutes = (longest["waiting_seconds"].as_f64().unwrap_or(0.0) / 60.0).floor();
    let mut sentence = format!(
        "{} sender{} waiting for agent {agent}'s lifecycle lock, the longest for {minutes:.0} min ({}{})",
        waiters.len(),
        if waiters.len() == 1 { "" } else { "s" },
        who(longest),
        match record_rank(longest) {
            LockRank::Urgent => ", priority",
            LockRank::Watcher => ", watcher",
            LockRank::Ordinary => "",
        }
    );
    match report["holder"].as_object() {
        Some(_) => sentence.push_str(&format!("; held by {}", who(&report["holder"]))),
        None => sentence.push_str("; no holder found in /proc/locks"),
    }
    Some(sentence)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flock_holders_are_found_by_inode_with_their_devices() {
        let locks = "1: FLOCK  ADVISORY  WRITE 4242 00:2b:991 0 EOF\n\
                     1: -> FLOCK  ADVISORY  WRITE 5151 00:2b:991 0 EOF\n\
                     2: POSIX  ADVISORY  WRITE 6262 00:2b:992 0 EOF\n\
                     3: FLOCK  ADVISORY  WRITE 7373 fd:01:993 0 EOF\n";
        assert_eq!(flock_holders(locks, 991), vec![(0, 0x2b, 4242)]);
        assert_eq!(flock_holders(locks, 993), vec![(0xfd, 1, 7373)]);
        assert_eq!(flock_holders(locks, 992), vec![]);
        assert_eq!(flock_holder(locks, libc::makedev(0, 0x2b), 991), Some(4242));
        // On another device, and not open by that process: not the holder.
        assert_eq!(flock_holder(locks, libc::makedev(0, 0x2c), 991), None);
    }

    #[test]
    fn a_waiter_is_reported_while_it_waits_and_the_holder_is_found() {
        let registry = std::env::temp_dir().join(format!(
            "agentctl-lock-wait-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        crate::agent::create_private_directory(&registry, "registry", true, true).unwrap();
        agent_queue::registry::prepare(&registry).unwrap();
        let lock =
            crate::agent::open_private_lock(&lock_path(&registry, "worker"), "lock").unwrap();
        fs2::FileExt::try_lock_exclusive(&lock).unwrap();

        assert_eq!(describe("worker", &contention(&registry, "worker")), None);
        let waiting = register(&registry, "worker", LockRank::Urgent).expect("waiter record");
        let report = contention(&registry, "worker");
        assert_eq!(report["holder"]["pid"], json!(std::process::id()));
        assert_eq!(report["waiters"][0]["pid"], json!(std::process::id()));
        assert_eq!(report["waiters"][0]["priority"], json!(true));
        assert_eq!(report["waiters"][0]["rank"], json!("urgent"));
        let sentence = describe("worker", &report).unwrap();
        assert!(sentence.starts_with("1 sender waiting for agent worker's lifecycle lock"));
        assert!(sentence.contains(", priority"), "{sentence}");
        assert!(sentence.contains("; held by PID"), "{sentence}");

        drop(waiting);
        assert_eq!(contention(&registry, "worker")["waiters"], json!([]));
        // The wait leaves nothing in the registry tree, not even the
        // `.waiting/worker` directories it created to become visible.
        assert!(!registry.join(".waiting").exists());
        let _ = fs::remove_dir_all(&registry);
    }

    fn arguments(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_owned()).collect()
    }

    #[test]
    fn an_agentctl_action_is_derived_without_its_arguments() {
        let sentinel = "SENTINEL-private-brief-path";
        assert_eq!(
            agentctl_action(&arguments(&[
                "/usr/local/bin/agentctl",
                "send",
                "liaison",
                "--file",
                sentinel,
            ])),
            Some(("send".to_owned(), Some("liaison".to_owned())))
        );
        // Global options before the subcommand are skipped, value included.
        assert_eq!(
            agentctl_action(&arguments(&[
                "agentctl",
                "--registry",
                "/some/registry",
                "console",
                "worker",
            ])),
            Some(("console".to_owned(), Some("worker".to_owned())))
        );
        // A subcommand that takes no agent names none, however it is invoked.
        assert_eq!(
            agentctl_action(&arguments(&[
                "agentctl", "chat", "run", "--token", sentinel
            ])),
            Some(("chat".to_owned(), None))
        );
        // Not an agentctl process: nothing is derived, whatever it runs.
        assert_eq!(agentctl_action(&arguments(&["sleep", "30"])), None);
        assert_eq!(agentctl_action(&arguments(&["agentctl"])), None);
    }

    #[test]
    fn an_unproved_agentctl_shape_names_no_argument_text() {
        // #2290 review: the derivation is fail closed. Every top-level
        // value option, the `--state` alias included, carries its value
        // past the subcommand in either spelling, so no session, URL or
        // path is read as one; the internal wake argv is the same shape.
        let sentinel = "SENTINEL-private-value";
        for option in TOP_LEVEL_VALUE_OPTIONS {
            let joined = format!("{option}={sentinel}");
            for words in [
                vec!["agentctl", option, sentinel, "send", "lane", "hello"],
                vec!["agentctl", &joined, "send", "lane"],
            ] {
                assert_eq!(
                    agentctl_action(&arguments(&words)),
                    Some(("send".to_owned(), Some("lane".to_owned()))),
                    "{words:?}"
                );
            }
        }
        for option in TOP_LEVEL_FLAG_OPTIONS {
            assert_eq!(
                agentctl_action(&arguments(&["agentctl", option, "send", "lane"])),
                Some(("send".to_owned(), Some("lane".to_owned()))),
                "{option}"
            );
        }
        // `-C` in every spelling clap accepts, repeated as well, so a
        // holder who changed directory first is still named by its action
        // and never by the directory.
        for words in [
            vec!["agentctl", "-C", sentinel, "send", "lane", "hello"],
            vec!["agentctl", "-CSENTINEL-private-value", "send", "lane"],
            vec!["agentctl", "-C=SENTINEL-private-value", "send", "lane"],
            vec!["agentctl", "--chdir", sentinel, "send", "lane"],
            vec!["agentctl", "--chdir=SENTINEL-private-value", "send", "lane"],
            vec!["agentctl", "-C", sentinel, "-C", "sub", "send", "lane"],
            vec![
                "agentctl",
                "-C",
                sentinel,
                "--registry",
                "/r",
                "send",
                "lane",
            ],
        ] {
            assert_eq!(
                agentctl_action(&arguments(&words)),
                Some(("send".to_owned(), Some("lane".to_owned()))),
                "{words:?}"
            );
        }
        // A `-C` with nothing after it, or another short option, proves
        // nothing: clap refuses both shapes, so no holder runs them.
        for words in [
            vec!["agentctl", "-C"],
            vec!["agentctl", "-V", "send", "lane"],
            vec!["agentctl", "-x", sentinel, "send", "lane"],
        ] {
            assert_eq!(agentctl_action(&arguments(&words)), None, "{words:?}");
        }
        assert_eq!(
            agentctl_action(&arguments(&[
                "agentctl",
                "--registry",
                "/some/registry",
                "--herdr-bin",
                sentinel,
                "team",
                "kick",
                "--state-dir",
                sentinel,
            ])),
            Some(("team".to_owned(), None))
        );
        // An option this build does not list, a terminal flag, or a
        // subcommand outside the allowlist proves nothing at all.
        for words in [
            vec!["agentctl", "--unknown", sentinel, "send", "lane"],
            vec!["agentctl", "--unknown=SENTINEL", "send", "lane"],
            vec!["agentctl", "--show-tokens=SENTINEL", "send", "lane"],
            vec!["agentctl", "--help", "send", "lane"],
            vec!["agentctl", "-h", "send", "lane"],
            vec!["agentctl", "--", "send", "lane"],
            vec!["agentctl", sentinel, "lane"],
            vec!["agentctl", "help", "send"],
            vec!["agentctl", "--from-session"],
        ] {
            assert_eq!(agentctl_action(&arguments(&words)), None, "{words:?}");
        }
        // After the subcommand only its direct positional is proved: a
        // subcommand or global option first, a prompt positional, or a
        // token without the agent-name shape names the subcommand alone.
        // The prompt cases use a name-shaped prompt, before the flag as
        // well as after it, so the shape check cannot save them.
        for words in [
            vec![
                "agentctl",
                "send",
                "--message-id",
                sentinel,
                "lane",
                "hello",
            ],
            vec!["agentctl", "send", "--file", sentinel, "lane"],
            vec!["agentctl", "send", "--registry", sentinel, "lane", "hello"],
            vec!["agentctl", "send", "--to-manager", sentinel],
            vec!["agentctl", "send", "sentinel-prompt", "--to-manager"],
            vec!["agentctl", "send", "sentinel-prompt", "--to-children"],
            vec!["agentctl", "send", sentinel, "hello"],
            vec!["agentctl", "send", "/some/lane", "hello"],
            vec!["agentctl", "send", "agents", "hello"],
            vec!["agentctl", "revive", "--all"],
        ] {
            let expected = words[1].to_owned();
            assert_eq!(
                agentctl_action(&arguments(&words)),
                Some((expected, None)),
                "{words:?}"
            );
        }
        let long = "a".repeat(33);
        assert_eq!(
            agentctl_action(&arguments(&["agentctl", "send", &long, "hello"])),
            Some(("send".to_owned(), None))
        );
        // The report built from a refused shape carries no sentinel.
        let report = report_for(
            4242,
            Some("agentctl".to_owned()),
            Some(&arguments(&[
                "agentctl",
                "--from-session",
                sentinel,
                "send",
                "--message-id",
                sentinel,
                "lane",
                sentinel,
            ])),
        );
        assert_eq!(report["subcommand"], json!("send"));
        assert!(report.get("agent").is_none(), "{report}");
        assert!(!report.to_string().contains(sentinel), "{report}");
    }

    #[test]
    fn an_adv_holder_is_named_by_the_command_it_runs() {
        // `adv` alone would tell a reader nothing, so the tier table
        // canonicalises the line and the ordinary rules judge it:
        // the canonical verb, with its agent where the verb takes one
        // directly, and `chat` for a bridge however it was spelled.
        let sentinel = "SENTINEL-private-value";
        for (words, expected) in [
            (
                vec!["agentctl", "adv", "recovery", "takeover", "lane"],
                Some(("takeover".to_owned(), Some("lane".to_owned()))),
            ),
            (
                vec!["agentctl", "--registry", "/r", "adv", "ops", "watch-agents"],
                Some(("watch-agents".to_owned(), None)),
            ),
            (
                vec![
                    "agentctl", "-C", sentinel, "adv", "chat", "run", "--state", sentinel,
                ],
                Some(("chat".to_owned(), None)),
            ),
            // A prefix a person typed comes back whole.
            (
                vec!["agentctl", "adv", "r", "take", "lane"],
                Some(("takeover".to_owned(), Some("lane".to_owned()))),
            ),
            (vec!["agentctl", "adv", "o", "w"], None),
            (vec!["agentctl", "adv"], None),
            (vec!["agentctl", "adv", "ops"], None),
            (
                vec!["agentctl", "adv", "--registry", "/r", "ops", "watch"],
                None,
            ),
            (vec!["agentctl", "--userguide", "adv", "ops", "watch"], None),
            (vec!["agentctl", "help", "adv", "ops", "watch"], None),
            (vec!["agentctl", "adv", "ops", sentinel], None),
            // The old spelling reads exactly as it did.
            (
                vec!["agentctl", "takeover", "lane"],
                Some(("takeover".to_owned(), Some("lane".to_owned()))),
            ),
        ] {
            assert_eq!(agentctl_action(&arguments(&words)), expected, "{words:?}");
        }
        let report = report_for(
            4242,
            Some("agentctl".to_owned()),
            Some(&arguments(&[
                "agentctl",
                "--registry",
                sentinel,
                "adv",
                "recovery",
                "takeover",
                "lane",
                sentinel,
            ])),
        );
        assert_eq!(report["subcommand"], json!("takeover"));
        assert_eq!(report["agent"], json!("lane"));
        assert!(!report.to_string().contains(sentinel), "{report}");
    }

    #[test]
    fn an_empty_argument_keeps_its_position_in_raw_cmdline_bytes() {
        // #2290 review: through the raw parsing seam, not planted slices.
        // `agentctl --agentcloud-url "" send status sentinel-prompt` is
        // runnable (`status` is a legal agent name); dropping the empty
        // value read `send` as the value, `status` as the subcommand and
        // the prompt as its proved positional.
        let words =
            parse_arguments(b"agentctl\0--agentcloud-url\0\0send\0status\0sentinel-prompt\0")
                .unwrap();
        assert_eq!(
            words,
            arguments(&[
                "agentctl",
                "--agentcloud-url",
                "",
                "send",
                "status",
                "sentinel-prompt"
            ])
        );
        assert_eq!(
            agentctl_action(&words),
            Some(("send".to_owned(), Some("status".to_owned())))
        );
        let report = report_for(4242, Some("agentctl".to_owned()), Some(&words));
        assert!(!report.to_string().contains("sentinel-prompt"), "{report}");
        // An empty direct positional names no agent, and keeps the prompt
        // out of that position; an empty subcommand proves nothing.
        let words = parse_arguments(b"agentctl\0send\0\0sentinel-prompt\0").unwrap();
        assert_eq!(agentctl_action(&words), Some(("send".to_owned(), None)));
        let words = parse_arguments(b"agentctl\0\0send\0lane\0").unwrap();
        assert_eq!(agentctl_action(&words), None);
        // Only one trailing terminator goes: a final empty argument stays.
        assert_eq!(
            parse_arguments(b"agentctl\0send\0\0"),
            Some(arguments(&["agentctl", "send", ""]))
        );
        assert_eq!(parse_arguments(b""), None);
    }

    #[test]
    fn a_process_report_names_pid_comm_and_action_never_the_command_line() {
        let sentinel = "SENTINEL-secret-argument";
        let report = report_for(
            4242,
            Some("agentctl".to_owned()),
            Some(&arguments(&[
                "/usr/local/bin/agentctl",
                "send",
                "liaison",
                "--file",
                sentinel,
            ])),
        );
        assert_eq!(report["pid"], json!(4242));
        assert_eq!(report["comm"], json!("agentctl"));
        assert_eq!(report["subcommand"], json!("send"));
        assert_eq!(report["agent"], json!("liaison"));
        let printed = report.to_string();
        assert!(!printed.contains(sentinel), "{printed}");
        assert!(!printed.contains("\"command\""), "{printed}");
        // The watch delivery alarm built from such a report is just as clean.
        let alarm = describe(
            "liaison",
            &json!({"holder": report.clone(), "waiters": [report]}),
        )
        .unwrap();
        assert!(!alarm.contains(sentinel), "{alarm}");
        assert!(
            alarm.contains("PID 4242 (agentctl send liaison)"),
            "{alarm}"
        );
    }

    #[test]
    fn a_legacy_waiter_records_command_line_is_never_reported() {
        let registry = std::env::temp_dir().join(format!(
            "agentctl-lock-wait-legacy-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let directory = waiting_directory(&registry, "worker");
        crate::agent::create_private_directory(&directory, "waiters", true, true).unwrap();
        let own_pid = u64::from(std::process::id());
        let ticks = agent_queue::identity::read_process_stat(own_pid)
            .unwrap()
            .unwrap()
            .starttime_ticks;
        let sentinel = "SENTINEL-legacy-brief";
        crate::agent::atomic_json(
            &directory.join(format!("{own_pid}-0.json")),
            &json!({"pid": own_pid, "starttime_ticks": ticks, "priority": false,
                    "since": now(), "command": format!("agentctl send worker {sentinel}")}),
        )
        .unwrap();
        let report = contention(&registry, "worker");
        assert_eq!(report["waiters"][0]["pid"], json!(own_pid));
        assert!(report["waiters"][0]["comm"].is_string(), "{report}");
        let printed = report.to_string();
        assert!(!printed.contains(sentinel), "{printed}");
        assert!(!printed.contains("\"command\""), "{printed}");
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn a_record_left_by_a_dead_process_is_ignored() {
        let registry = std::env::temp_dir().join(format!(
            "agentctl-lock-wait-stale-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let directory = waiting_directory(&registry, "worker");
        crate::agent::create_private_directory(&directory, "waiters", true, true).unwrap();
        crate::agent::atomic_json(
            &directory.join("1-0.json"),
            &json!({"pid": u64::from(std::process::id()), "starttime_ticks": 1,
                    "priority": false, "since": 1.0, "command": "gone"}),
        )
        .unwrap();
        assert_eq!(contention(&registry, "worker")["waiters"], json!([]));
        // The next sender that has to wait removes the stale record.
        let _waiting = register(&registry, "worker", LockRank::Ordinary).unwrap();
        assert!(!directory.join("1-0.json").exists());
        let _ = fs::remove_dir_all(&registry);
    }

    #[test]
    fn waiter_records_name_their_rank_and_old_records_read_by_the_boolean() {
        // #2834: one additive `rank` key, `priority` true only for urgent,
        // and a drain yields only to a ranked waiter at or above its rank.
        let registry = std::env::temp_dir().join(format!(
            "agentctl-lock-wait-rank-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        for (rank, yields) in [
            (LockRank::Urgent, [true, true, true]),
            (LockRank::Watcher, [true, true, false]),
            (LockRank::Ordinary, [false, false, false]),
        ] {
            let waiting = register(&registry, "worker", rank).expect("waiter record");
            let stored: Vec<Value> = fs::read_dir(waiting_directory(&registry, "worker"))
                .unwrap()
                .flatten()
                .map(|entry| serde_json::from_slice(&fs::read(entry.path()).unwrap()).unwrap())
                .collect();
            assert_eq!(stored.len(), 1, "{stored:?}");
            assert_eq!(stored[0]["rank"], json!(rank.as_str()));
            assert_eq!(stored[0]["priority"], json!(rank == LockRank::Urgent));
            let report = contention(&registry, "worker");
            assert_eq!(
                report["waiters"][0]["rank"],
                json!(rank.as_str()),
                "{report}"
            );
            assert_eq!(
                report["waiters"][0]["priority"],
                json!(rank == LockRank::Urgent)
            );
            for (own, expected) in [LockRank::Ordinary, LockRank::Watcher, LockRank::Urgent]
                .into_iter()
                .zip(yields)
            {
                assert_eq!(
                    has_ranked_waiter(&registry, "worker", own),
                    expected,
                    "{own:?} work against a {rank:?} waiter"
                );
            }
            if rank == LockRank::Watcher {
                let sentence = describe("worker", &report).unwrap();
                assert!(sentence.contains(", watcher"), "{sentence}");
            }
            drop(waiting);
        }
        // Records an older build wrote: no `rank` key at all.
        let directory = waiting_directory(&registry, "worker");
        crate::agent::create_private_directory(&directory, "waiters", true, true).unwrap();
        let own_pid = u64::from(std::process::id());
        let ticks = agent_queue::identity::read_process_stat(own_pid)
            .unwrap()
            .unwrap()
            .starttime_ticks;
        for (priority, rank) in [(true, "urgent"), (false, "ordinary")] {
            crate::agent::atomic_json(
                &directory.join(format!("{own_pid}-old.json")),
                &json!({"pid": own_pid, "starttime_ticks": ticks, "priority": priority,
                        "since": now()}),
            )
            .unwrap();
            let report = contention(&registry, "worker");
            assert_eq!(report["waiters"][0]["rank"], json!(rank), "{report}");
            assert_eq!(report["waiters"][0]["priority"], json!(priority));
        }
        // A rank this build does not know falls back to the boolean.
        assert_eq!(
            record_rank(&json!({"rank": "later", "priority": true})),
            LockRank::Urgent
        );
        assert_eq!(record_rank(&json!({})), LockRank::Ordinary);
        let _ = fs::remove_dir_all(&registry);
    }
}
