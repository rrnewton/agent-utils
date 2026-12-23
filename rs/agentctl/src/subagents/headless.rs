//! Headless agent records (`adapter: harness-wrapper`, `#565 headless-coordinator` M2).
//!
//! A headless agent has no pane. Its wrapper (`agentctl run-headless NAME`) is the only drainer
//! of its queue, so every command here only enqueues, asks the wrapper through its control
//! socket, or reads the event log. The record keeps the harness session in
//! `extra.headless.session`, and the harness arguments in `arguments`.

use super::*;
use crate::headless::adapter::HarnessAdapter as _;
use crate::headless::{self as hl, claude, control as hcontrol, events, wrapper};

mod slot;
pub(crate) use slot::slot_manager_for_record;
mod takeover;
mod turnover;
pub use takeover::TakeoverOptions;
use takeover::{takeover_marker, takeover_needs_handback};
pub use turnover::TurnoverOptions;

/// How a headless start launches its wrapper (#1879 D, #3402): whether
/// the launch is the detached setsid form, or why it refuses.
///
/// An absent `systemctl` and a manager that isn't answering look alike
/// to a probe and mean opposite things. No `systemctl` means this host
/// has no systemd product to lose, so the ordinary start somebody
/// would type gets the small product instead of a refusal naming a
/// flag only an insider knows. A manager that should be there and
/// isn't answering is usually transient -- a boot, a reload, a wedged
/// user manager -- and quietly downgrading that lane's supervision
/// would leave it unsupervised long after the manager came back, with
/// nothing saying so. That case keeps refusing, exactly as before.
///
/// This doesn't settle the larger question, and it shouldn't pretend
/// to: where a manager does answer, an ordinary start still installs
/// and enables a user unit, which is a service section 8.3 says core
/// doesn't create. Flipping that default would take supervision away
/// from every lane that has it today, so it's the owner's call and a
/// migration, not a fallback.
fn resolve_detached(
    detached: bool,
    needs_systemd: bool,
    systemctl_missing: bool,
    manager_answers: bool,
) -> std::result::Result<bool, &'static str> {
    if detached {
        return Ok(true);
    }
    if systemctl_missing {
        return if needs_systemd {
            Err("Antigravity headless requires systemd supervision, and systemctl is not installed")
        } else {
            Ok(true)
        };
    }
    if manager_answers {
        Ok(false)
    } else {
        Err(
            "start --mode headless runs the wrapper under its own systemd user unit, \
             but no systemd user manager answers; pass --detached for the setsid launch",
        )
    }
}

/// Whether a systemd user manager answers (#1879 D).
fn systemd_user_available() -> bool {
    std::process::Command::new(crate::restore::systemctl_program())
        .args(["--user", "show-environment"])
        .output()
        .is_ok_and(|out| out.status.success())
}

/// The systemd user unit directory.
fn systemd_user_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(dir).join("systemd/user"));
    }
    let home = std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .ok_or_else(|| fail("HOME is not set; cannot locate the systemd user directory"))?;
    Ok(PathBuf::from(home).join(".config/systemd/user"))
}

/// Run one `systemctl --user` command, naming its failure. Bounded
/// (#3328 review), because a launch holds the lane's lifecycle lock
/// across the reload and the enable, and a user manager that stops
/// answering must not hold every other operation behind it forever.
fn run_systemctl(args: &[&str]) -> Result<()> {
    let mut command = std::process::Command::new(crate::restore::systemctl_program());
    command.arg("--user").args(args);
    let output = crate::client::bounded_output(command, SYSTEMCTL_TIMEOUT)
        .map_err(|error| fail(format!("run systemctl --user {}: {error}", args.join(" "))))?;
    if output.status.success() {
        return Ok(());
    }
    Err(fail(format!(
        "systemctl --user {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr).trim()
    )))
}

/// Restart one headless unit, never merely start it (#3328 review).
///
/// A wrapper whose slot-owner bind is still being answered by wrkslots
/// has already dropped `headless.lock` and closed its socket, so every
/// proof a relaunch makes reads it as gone while its unit's main
/// process stays active in the thread join. `systemctl start` (and
/// `enable --now`) is a no-op in exactly that state, and the clean
/// exit that follows leaves `Restart=on-failure` nothing to revive.
/// A restart ends the lingering main process and starts the wrapper
/// the record now names, which is what turnover, handback, revive and
/// a fresh start each already proved they want: none of them reaches
/// here beside a wrapper that answers for the recorded session.
fn restart_headless_unit(unit: &str) -> std::result::Result<(), String> {
    restart_unit_with(
        &crate::restore::systemctl_program(),
        unit,
        UNIT_RESTART_TIMEOUT,
    )
}

fn restart_unit_with(
    program: &str,
    unit: &str,
    timeout: Duration,
) -> std::result::Result<(), String> {
    let mut command = std::process::Command::new(program);
    command.args(["--user", "restart", unit]);
    match crate::client::bounded_output(command, timeout) {
        Ok(output) if output.status.success() => Ok(()),
        Ok(output) => Err(String::from_utf8_lossy(&output.stderr)
            .trim()
            .chars()
            .take(2048)
            .collect()),
        Err(error) => Err(error.to_string()),
    }
}

/// Give `signals` their default action back once a wrapper or holder
/// has finished the work its handler protected (#3328 review). Past
/// that point the process only joins a slot-owner bind wrkslots may
/// take minutes to answer, and a handler that merely sets a flag (or
/// ignores the signal) would make a unit restart spend its whole
/// `TimeoutStopSec`, and a tab close leave a holder lingering beside
/// the lane handback already resumed.
fn restore_default_signals(signals: &[libc::c_int]) {
    // SAFETY: restoring a default disposition changes no memory.
    unsafe {
        for signal in signals {
            libc::signal(*signal, libc::SIG_DFL);
        }
    }
}

/// The wrkslots identity a box stamps on a process, which a wrapper
/// launched for another lane must never carry (#3328 review): the
/// wrapper stands outside its harness's box on purpose, and a stale
/// `WRKSLOTS_BOX` alone makes wrkslots refuse a userns `run` the
/// wrapper asks for, even from a caller whose cgroup box built no
/// mount view at all.
const WRKSLOTS_IDENTITY_ENV: [&str; 8] = [
    "WRKSLOTS_SANDBOX",
    "WRKSLOTS_BOX",
    "WRKSLOTS_BOX_WRITABLE",
    "WRKSLOTS_PROJECT_ROOT",
    "WRKSLOTS_SLOT",
    "WRKSLOTS_SLOT_TYPE",
    "WRKSLOTS_SLOT_PATH",
    "WRKSLOTS_SLOT_REPRESENTATION",
];

/// What a wrapper unsets at every harness spawn: the profile's own
/// list, plus the box identity above when the lane holds a slot.
///
/// A detached launch scrubs the wrapper it spawns, but a wrapper run
/// by hand is this process, so nothing scrubbed it (#3328 review).
/// The mount-view guard rightly lets a cgroup caller proceed, since
/// its box built no view, and then a cgroup coordinator's
/// `WRKSLOTS_BOX` made wrkslots refuse every userns spawn the
/// wrapper asked for. That failed closed, but it turned a supported
/// launch form into a crash loop. The wrapper's spawn is the right
/// place rather than this process's own environment, which other
/// threads are reading: `unset_env` already runs at each spawn, the
/// box restamps its own identity on the harness, and the proof and
/// bind calls a cgroup identity reaches judge it as no box at all.
/// A slotless lane keeps exactly the list its profile declared.
pub(super) fn boxed_unset_env(mut unset: Vec<String>, slotted: bool) -> Vec<String> {
    if slotted {
        for key in WRKSLOTS_IDENTITY_ENV {
            if !unset.iter().any(|name| name == key) {
                unset.push(key.to_owned());
            }
        }
    }
    unset
}

/// Scrub the box identity from a child this process spawns whole: a
/// detached wrapper, or a takeover holder's boxed session. The
/// mount-view guard promises a cgroup caller's launch proceeds with
/// the identity scrubbed where one is spawned, so every spawn form
/// has to keep that promise rather than only the detached one.
fn scrub_box_identity(command: &mut std::process::Command) {
    for key in WRKSLOTS_IDENTITY_ENV {
        command.env_remove(key);
    }
}

/// Which launch is asking to stand inside a mount view (#3328 review).
#[derive(Clone, Copy)]
pub(super) enum SlotLaunchForm {
    /// A detached wrapper this process would spawn with `setsid`.
    Detached,
    /// This process itself, run as the wrapper by hand.
    Direct,
    /// This process itself, holding a takeover's interactive session.
    Takeover,
}

/// Why a slotted lane's wrapper or holder can't stand inside a mount
/// view, when it can't (#3328 review).
///
/// There's no way out of a user namespace from inside it without
/// privilege the box was built to withhold, and `setsid` changes a
/// session rather than a namespace. A wrapper that stands there keeps
/// the caller's view whole: wrkslots refuses every userns spawn from
/// inside a coordinator box, because the box hides each slot's private
/// state, while a cgroup lane would quietly run its wrapper and
/// harness in the coordinator's view, with every slot writable,
/// instead of its own. The detached launch met this guard first, but
/// a hand-run `run-headless` and a takeover holder stand in exactly
/// the same place, so all three ask here. Proving a slot is a
/// different act and stays allowed inside a box, which is why this
/// doesn't live in the proof: revive, turnover and takeover all
/// legitimately prove a slot from a coordinator box before handing
/// the launch to the unit. Interactive panes don't meet this, because
/// Herdr starts them outside the box; the systemd user unit is the
/// headless equivalent, so the refusal names it. A cgroup caller
/// built no view (`box_kind` is `None` there), and its launch proceeds
/// with the box identity scrubbed where one is spawned.
fn mount_view_slot_refusal(
    agent_name: &str,
    slot: Option<&str>,
    caller_box: Option<crate::relay::BoxKind>,
    form: SlotLaunchForm,
) -> Option<String> {
    let (slot, caller_box) = (slot.filter(|slot| !slot.is_empty())?, caller_box?);
    let caller = match caller_box {
        crate::relay::BoxKind::Coordinator => "a coordinator box",
        crate::relay::BoxKind::Slot => "a slot box",
    };
    let (what, why, remedy) = match form {
        SlotLaunchForm::Detached => (
            "launch the detached wrapper of",
            "setsid can't leave a mount view, so the wrapper would keep this view",
            format!(
                "Run the wrapper under its systemd user unit instead (drop --detached, or \
                 `agentctl install-units --headless {agent_name}` and `systemctl --user \
                 restart agentctl-headless-{agent_name}.service`), which starts outside \
                 this box"
            ),
        ),
        SlotLaunchForm::Direct => (
            "run the wrapper of",
            "this process can't leave a mount view, so the wrapper would keep this view",
            format!(
                "Run the wrapper under its systemd user unit instead (`agentctl \
                 install-units --headless {agent_name}` and `systemctl --user restart \
                 agentctl-headless-{agent_name}.service`), which starts outside this box"
            ),
        ),
        SlotLaunchForm::Takeover => (
            "hold the interactive session of",
            "this process can't leave a mount view, so the session would keep this view",
            format!(
                "Run the takeover from a pane outside this box, or `agentctl handback \
                 {agent_name}` and let its systemd user unit run the wrapper"
            ),
        ),
    };
    Some(format!(
        "refusing to {what} {agent_name:?} from inside {caller} (#3328): {why} — wrkslots \
         refuses a userns spawn from inside one, and a cgroup lane would run in the \
         caller's view rather than slot {slot:?}. {remedy}"
    ))
}

/// Why masked paths can't join a headless launch, when they can't
/// (#3328 review, #1233 headless-codex). Claude's headless slots are
/// cgroup-only precisely because its binary can't enter a user
/// namespace, and the mask wrap puts it in one unconditionally: the
/// combination would die on every spawn and read as a crash loop rather
/// than a refusal. Codex's launcher has the same failure, and its relay
/// would hide it better — the wrapper would bind the slot and look alive
/// while every turn died — so a headless Codex refuses masked paths
/// outright, slotted or not.
fn masked_slot_refusal(harness: &str, slotted: bool, masked: &[String]) -> Option<String> {
    if masked.is_empty() {
        return None;
    }
    if harness == "codex" {
        return Some(
            "masked paths don't apply to a headless Codex lane (#1233 headless-codex): the \
             mask wrap puts the relay in a user namespace Codex's launcher can't enter, so \
             every turn would die inside a wrapper that looks alive. Drop the masked paths \
             for this lane, or give it to a harness that takes the confined view"
                .to_owned(),
        );
    }
    (harness == "claude" && slotted).then(|| {
        "masked paths don't combine with a headless Claude Code slot (#3328): the slot is \
         cgroup-only because Claude Code can't enter a user namespace, and the mask wrap \
         puts it in one on every spawn. Drop the masked paths for this lane, or give the \
         slot to a harness that takes the confined view"
            .to_owned()
    })
}

/// Why a headless Codex launch that asks the owner can't run, when it
/// asks (#1233 headless-codex). A nonzero approval timeout is what asks:
/// `codex exec` has no approval wire and the launch already requires the
/// bypass flag, so a timeout would promise a prompt nothing can raise.
/// The refusal names where the timeout came from, because a registry
/// default blocks every Codex lane until a profile sets 0.
fn codex_approvals_refusal(timeout_s: u64, source: &str) -> Option<String> {
    (timeout_s > 0).then(|| {
        format!(
            "approvals are on for this headless Codex lane (approval_timeout_s={timeout_s} \
             from {source}), and a headless Codex takes no approvals (#1233 \
             headless-codex): codex exec has no approval wire, so nothing could raise the \
             prompt the timeout waits for. Set approval_timeout_s to 0 for this profile, or \
             run the lane in a pane"
        )
    })
}

/// Which headless harness a binary name provably belongs to, when the
/// name is one of theirs. A renamed copy or a wrapper script proves
/// nothing either way and stays the operator's to name.
fn binary_harness(name: &str) -> Option<&'static str> {
    match name {
        "claude" => Some("claude"),
        "muse" | "muse.real" => Some("muse"),
        "pi" => Some("pi"),
        "agy" => Some("agy"),
        "codex" | "codex.real" => Some("codex"),
        _ => None,
    }
}

/// Why a `--claude-bin` override isn't the record's harness, when it
/// provably isn't (#3328 review). The flag keeps its name for every
/// headless harness, so the check is belonging, not the
/// flag: a unit that pinned whatever `claude` stood on PATH must
/// refuse a Muse or Pi lane by name rather than run Claude Code
/// boxed under a Muse adapter. Both the given spelling and the
/// launcher it canonicalises to count, so a symlink named for one
/// harness that lands on another's binary refuses too.
fn harness_binary_refusal(harness: &str, given: &Path, canonical: &Path) -> Option<String> {
    [given, canonical].iter().find_map(|path| {
        let owner = binary_harness(path.file_name()?.to_str()?)?;
        (owner != harness).then(|| {
            format!(
                "--claude-bin {} is the {owner} binary, and this lane records the {harness} \
                 harness (#3328); refusing to run the wrong program. Reinstall the unit with \
                 `agentctl install-units --headless NAME --force`, or name the {harness} binary",
                given.display()
            )
        })
    })
}

/// Schema of the `headless` block in an unslotted headless agent's record.
const SPEC_SCHEMA: &str = "agentctl-headless/v1";
/// The same block on a lane that holds a slot (#3328 review), stamped
/// the way #2558 stamps a launch spec carrying an override.
///
/// The slot reuses the pane fields, so a build from before headless
/// slots read a slotted record perfectly well and then ran its harness
/// in the slot directory with the whole host view, silently. A schema
/// that build doesn't know makes it refuse the lane as having no valid
/// session instead, which is the honest answer for a binary that can't
/// box anything. Start is the only writer that chooses between the
/// two; a save upgrades a slotted lane still carrying v1, and readers
/// here accept both, because a lane started before the stamp has to
/// keep running until its first write under a current build.
const SPEC_SCHEMA_SLOT: &str = "agentctl-headless/v2-slot";

/// Whether `schema` names a wrapper spec this build reads.
pub(super) fn known_headless_spec(schema: Option<&Value>) -> bool {
    schema
        .and_then(Value::as_str)
        .is_some_and(|schema| schema == SPEC_SCHEMA || schema == SPEC_SCHEMA_SLOT)
}

/// Whether `record` is a slotted headless lane still carrying the
/// unslotted schema, so its next save has to stamp it.
pub(super) fn headless_spec_needs_stamp(record: &AgentRecord) -> bool {
    record.is_headless()
        && record.slot.as_deref().is_some_and(|slot| !slot.is_empty())
        && record
            .extra
            .get("headless")
            .and_then(|spec| spec.get("schema"))
            .and_then(Value::as_str)
            == Some(SPEC_SCHEMA)
}

/// Stamp a slotted lane's wrapper spec (#3328 review). An unslotted
/// lane carrying the slot schema keeps it: start chooses the schema,
/// and nothing here should hand a record back to a build that may not
/// be able to run it.
pub(super) fn stamp_headless_spec(record: &mut AgentRecord) {
    if headless_spec_needs_stamp(record) {
        if let Some(spec) = record
            .extra
            .get_mut("headless")
            .and_then(Value::as_object_mut)
        {
            spec.insert("schema".to_owned(), json!(SPEC_SCHEMA_SLOT));
        }
    }
}

/// How long `stop` waits for a running wrapper to finish and release its lock.
const STOP_WAIT: Duration = Duration::from_secs(150);
/// How long a control request may take.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(20);
/// One stop attempt's wait for an answer (#2695): an unanswered stop is asked again
/// within [`STOP_ASK_WAIT`], never reported as refused on the first timeout.
const STOP_ASK_ATTEMPT: Duration = Duration::from_secs(5);
/// How long asking a wrapper to stop keeps retrying an unanswered request (#2695).
const STOP_ASK_WAIT: Duration = Duration::from_secs(60);
/// Hang backstop for a wrapper that neither opens its control socket nor exits
/// (#2742): minutes, not a startup deadline. [`wait_for_control_socket`] returns
/// on the socket answering or on the wrapper exiting; this only bounds a hang.
const CONTROL_SOCKET_BACKSTOP: Duration = Duration::from_secs(300);
/// How long a unit restart may run (#3328 review): well past the
/// unit's `TimeoutStopSec=120`, because a restart of a wrapper still
/// joining a slot-owner bind can spend that whole stop timeout before
/// systemd kills the main process and starts its replacement. A bound
/// at the timeout itself would kill the `systemctl` client mid-job and
/// read a restart that is landing as a failure to fall back from.
const UNIT_RESTART_TIMEOUT: Duration = Duration::from_secs(300);
/// How long a `systemctl --user` reload or enable may run (#3328
/// review): generous for a loaded user manager, and finite because the
/// launch holds the lifecycle lock across both.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(60);
/// How long one `systemctl show` or journal read in the socket wait may
/// run. The wait asks again on its next probe, so a show that hangs
/// costs one probe rather than the whole launch.
const SYSTEMCTL_SHOW_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a headless start waits, before any record or unit exists, for
/// the writers of a resumed session to exit (#3194
/// headless-session-writers). Brief on purpose: long enough for a Claude
/// Code the pane close is still ending, short enough that a session
/// somebody is legitimately running refuses by name instead of parking
/// the caller. `stop` waits longer, since ending the session is its job.
const RESUMED_SESSION_WAIT: Duration = Duration::from_secs(30);

/// The bounded, masked tail of the log at `path`, for naming a dead wrapper:
/// only the last bytes are read, decoded lossily, and kept within the harness
/// stderr tail's own caps (`headless/stderr_tail.rs`).
fn log_tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = fs::File::open(path) else {
        return format!("(no log at {})", path.display());
    };
    let size = file.metadata().map_or(0, |meta| meta.len());
    let start = size.saturating_sub(8192);
    let mut bytes = Vec::new();
    if file.seek(SeekFrom::Start(start)).is_err() || file.read_to_end(&mut bytes).is_err() {
        return format!("(the log at {} could not be read)", path.display());
    }
    let text = String::from_utf8_lossy(&bytes);
    // A mid-line start can cut a masked keyword, leaving a fragment that no
    // longer masks: drop that first partial line.
    let text = if start > 0 {
        text.split_once('\n').map_or("", |(_, rest)| rest)
    } else {
        &text
    };
    text_tail(text, "(the log is empty)")
}

/// The bounded, masked tail of `text`, oldest first.
fn text_tail(text: &str, empty: &str) -> String {
    let mut tail = hl::stderr_tail::Tail::default();
    for line in text.lines() {
        tail.push(line);
    }
    tail.to_value().map_or_else(
        || empty.to_owned(),
        |value| {
            value["lines"]
                .as_array()
                .map(|lines| {
                    lines
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default()
        },
    )
}

/// The bounded, masked journal tail of `unit`, for naming a dead wrapper.
fn journal_tail(unit: &str, agent_directory: &Path) -> String {
    let mut command = std::process::Command::new("journalctl");
    command.args(["--user", "-u", unit, "--no-pager", "-n", "50", "-o", "cat"]);
    match crate::client::bounded_output(command, SYSTEMCTL_SHOW_TIMEOUT) {
        Ok(out) => journal_tail_text(
            &String::from_utf8_lossy(&out.stdout),
            &String::from_utf8_lossy(&out.stderr),
            agent_directory,
        ),
        Err(error) => journal_tail_text(
            "",
            &format!("journalctl could not run: {error}"),
            agent_directory,
        ),
    }
}

/// One journalctl answer as the operator sees it (#3194
/// headless-session-writers). Its stderr is kept, because on a host whose
/// journal isn't readable by the user whose units write to it, that
/// permission error is the whole answer and stdout alone reads as an empty
/// journal. With no journal lines, the refusal the wrapper recorded in
/// `agent_directory` stands in: it's the reason the unit died, in the one
/// place the operator can always read.
fn journal_tail_text(stdout: &str, stderr: &str, agent_directory: &Path) -> String {
    let stderr = text_tail(stderr, "");
    let stderr = if stderr.is_empty() {
        String::new()
    } else {
        format!("\njournalctl said: {stderr}")
    };
    if stdout.lines().any(|line| !line.trim().is_empty()) {
        return format!("{}{stderr}", text_tail(stdout, "(no journal lines)"));
    }
    match wrapper::recorded_refusal(agent_directory) {
        Some(reason) => format!(
            "(no journal lines){stderr}\nthe wrapper recorded its refusal in {}: {}",
            agent_directory.join(wrapper::REFUSAL_FILE).display(),
            text_tail(&reason, "(an empty refusal)")
        ),
        None => format!("(no journal lines){stderr}"),
    }
}

/// Whether the detached wrapper `child` has exited, named with its log tail.
fn wrapper_exit(child: &mut std::process::Child, pid: u32, log_path: &Path) -> Option<String> {
    match child.try_wait() {
        Ok(Some(status)) => Some(format!(
            "the headless wrapper (pid {pid}) exited ({status}) before opening its control socket; log tail:\n{}",
            log_tail(log_path)
        )),
        Ok(None) => None,
        Err(error) => Some(format!(
            "the headless wrapper (pid {pid}) could not be checked for exit: {error}"
        )),
    }
}

/// The named failure for a systemd wrapper whose unit is `state`, if `state`
/// is terminal: a wrapper that exits cleanly before opening its socket (it
/// honors a recorded stop, #2695) leaves its `Restart=on-failure` unit
/// `inactive`, which is as final as `failed`. Journal text is the caller's.
fn systemd_exit(unit: &str, state: &str, result: &str, status: &str) -> Option<String> {
    if state != "failed" && state != "inactive" {
        return None;
    }
    Some(format!(
        "the headless wrapper unit {unit} is {state} before opening its control socket (Result={result}, ExecMainStatus={status})"
    ))
}

/// One `systemctl show` of `unit` as key/value pairs (systemd prints in its
/// own order, and a not-loaded unit prints fewer lines).
fn systemd_show(unit: &str) -> Vec<(String, String)> {
    let mut command = std::process::Command::new(crate::restore::systemctl_program());
    command.args([
        "--user",
        "show",
        "-p",
        "ActiveState",
        "-p",
        "Result",
        "-p",
        "ExecMainStatus",
        "-p",
        "MainPID",
        unit,
    ]);
    let shown = crate::client::bounded_output(command, SYSTEMCTL_SHOW_TIMEOUT)
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .unwrap_or_default();
    shown
        .lines()
        .filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            Some((key.trim().to_owned(), value.trim().to_owned()))
        })
        .collect()
}

fn shown_value<'a>(shown: &'a [(String, String)], key: &str) -> &'a str {
    shown
        .iter()
        .find(|(name, _)| name == key)
        .map_or("", |(_, value)| value.as_str())
}

/// Whether the systemd wrapper `unit` has exited before opening its socket.
fn systemd_wrapper_exit(unit: &str, agent_directory: &Path) -> Option<String> {
    let shown = systemd_show(unit);
    let named = systemd_exit(
        unit,
        shown_value(&shown, "ActiveState"),
        shown_value(&shown, "Result"),
        shown_value(&shown, "ExecMainStatus"),
    )?;
    Some(format!(
        "{named}; journal tail:\n{}",
        journal_tail(unit, agent_directory)
    ))
}

/// The pid a systemd wrapper's answer must come from: the unit's current
/// main pid, re-read on every probe. `MainPID` is 0 in every restart window,
/// and no wrapper reports pid 0, so 0 accepts nothing; only a `show` that
/// produced nothing at all (no systemd answer) accepts any pid.
fn systemd_expected_pid(unit: &str) -> Option<u32> {
    let shown = systemd_show(unit);
    if shown.is_empty() {
        return None;
    }
    Some(shown_value(&shown, "MainPID").parse::<u32>().unwrap_or(0))
}

/// Wait until the wrapper at `socket` answers a status request with `ok` from
/// the expected pid, `exited` reports it gone, or `backstop` passes (#2742).
/// Returns at once on the first of those events; probes back off so a loaded
/// host is not spun on. A probe that connects but times out is recorded as
/// accepted-but-silent, never read as an answer.
///
/// `held_until_locked` is the launch barrier (#3328 review). A caller
/// that judged the lane dead, or made it, hands its lifecycle lock in
/// here with the lane's `headless.lock` path, and the wait gives the
/// lifecycle lock back at the top of the first probe that finds
/// somebody holding that file. Holding it any longer would starve the
/// wrapper's spawn hook, which takes the lifecycle lock to pin its
/// harness and only waits five seconds for it before its loop has to
/// retry; giving it back any earlier is the race this closes, since
/// two revives that both judged a lane dead would then both write the
/// unit and restart it, and the slower restart could end a wrapper
/// that had already drained a queue item into a turn. Once
/// `headless.lock` stands held, a second launch that takes the
/// lifecycle lock judges the lane blocked or alive instead, and a
/// stop that takes it asks the wrapper it finds rather than replacing
/// the generation underneath this one.
///
/// The holder is read from `/proc/locks`, never tried. Probing with a
/// try-lock would take the file for the instant it needs, and a
/// wrapper that lost that instant exits 75 by design. The barrier and
/// the socket share the one backstop, and an exit or a timeout gives
/// the lock back by returning with it still in hand.
fn wait_for_control_socket(
    socket: &Path,
    label: &str,
    stop_hint: &str,
    mut expected_pid: impl FnMut() -> Option<u32>,
    backstop: Duration,
    mut held_until_locked: Option<(LifecycleLock, PathBuf)>,
    mut exited: impl FnMut() -> Option<String>,
) -> Result<Value> {
    let deadline = Instant::now() + backstop;
    let mut probe = Duration::from_millis(25);
    let mut last: String;
    loop {
        if held_until_locked
            .as_ref()
            .is_some_and(|(_, lock_file)| crate::lock_wait::holder_of(lock_file).is_some())
        {
            drop(held_until_locked.take());
        }
        // Re-read every probe: a unit that restarted its wrapper answers
        // from its new main pid, which is the pid to accept (#2742).
        let expected = expected_pid();
        match hcontrol::request(socket, &json!({"op": "status"}), Duration::from_secs(2)) {
            Ok(answer)
                if answer["ok"] == true
                    && expected.is_none_or(|pid| {
                        answer["wrapper_pid"].as_u64() == Some(u64::from(pid))
                    }) =>
            {
                return Ok(answer);
            }
            Ok(answer) if answer["ok"] == true => {
                last = format!(
                    "the socket answered from pid {} instead of {}",
                    answer["wrapper_pid"],
                    expected.unwrap_or_default()
                );
            }
            Ok(answer) => {
                last = format!("the wrapper answered ok=false ({})", answer["error"]);
            }
            Err(hcontrol::ClientError::NotRunning(detail)) => {
                last = format!("no wrapper listens ({detail})");
            }
            Err(hcontrol::ClientError::NotSent(detail)) => {
                last = format!("the probe was not sent ({detail})");
            }
            Err(hcontrol::ClientError::Unreachable(detail)) => {
                last = format!("a wrapper accepted the connection but did not answer ({detail})");
            }
        }
        if let Some(failure) = exited() {
            return Err(fail(failure));
        }
        if Instant::now() >= deadline {
            return Err(fail(format!(
                "{label} did not open its control socket within the {} s hang backstop; last probe: {last}. It has not exited: {stop_hint}",
                backstop.as_secs()
            )));
        }
        std::thread::sleep(probe);
        probe = (probe * 2).min(Duration::from_millis(500));
    }
}

/// One `ok: false` control answer as an error, by what it proves (#3045):
/// a request not run, or taken up without answering, is never a refusal.
fn control_error(agent_name: &str, subject: &str, answer: &Value) -> String {
    let error = answer["error"].as_str().unwrap_or("no reason given");
    // The socket kept the class, the turn and the harness's own
    // code and kind (#3091 review); the CLI used to drop all three
    // and leave a caller branching on prose.
    let mut kept = Vec::new();
    if let Some(class) = answer["class"].as_str() {
        kept.push(format!("class={class}"));
    }
    if let Some(turn) = answer["turn_id"].as_str() {
        kept.push(format!("turn={turn}"));
    }
    if let Some(code) = answer["harness_error"]["code"].as_i64() {
        kept.push(format!("harness_code={code}"));
    }
    if let Some(kind) = answer["harness_error"]["data"]["kind"].as_str() {
        kept.push(format!("harness_kind={kind}"));
    }
    let kept = if kept.is_empty() {
        String::new()
    } else {
        format!(" [{}]", kept.join(" "))
    };
    if hcontrol::may_have_applied(answer) || answer["retryable"] == true {
        format!("{agent_name}: {subject}: {error}{kept}")
    } else {
        format!("{agent_name}: the wrapper refused {subject}: {error}{kept}")
    }
}

/// The outcome of asking a wrapper to stop, retrying while it does not answer (#2695).
enum StopAsk {
    /// The wrapper answered (its `ok` says whether it accepted).
    Answered(Value),
    /// No wrapper listens (between generations): record the stop instead.
    NotRunning(String),
    /// A wrapper is there but never answered within the wait.
    Unreachable(String),
}

/// Ask the wrapper at `socket` to stop. A wrapper inside harness exit handling may not
/// answer an attempt (#2695); that is retried until `deadline`, never read as a refusal.
fn ask_stop(socket: &Path, attempt: Duration, deadline: Instant) -> StopAsk {
    loop {
        let unanswered = match hcontrol::request(socket, &json!({"op": "stop"}), attempt) {
            Ok(answer)
                if answer["ok"] == true
                    || !(answer["retryable"] == true
                        || hcontrol::may_have_applied(&answer)
                        || answer["error"] == "the wrapper did not answer in time") =>
            {
                // The error-string arm covers wrappers from older snapshots, whose
                // unanswered reply carries no `retryable` field. A stop is
                // idempotent, so an outcome-unknown one is asked again too.
                return StopAsk::Answered(answer);
            }
            Ok(answer) => answer["error"]
                .as_str()
                .unwrap_or("the wrapper did not answer in time")
                .to_owned(),
            Err(hcontrol::ClientError::NotRunning(detail)) => {
                return StopAsk::NotRunning(detail);
            }
            Err(hcontrol::ClientError::NotSent(detail)) => detail,
            Err(hcontrol::ClientError::Unreachable(detail)) => detail,
        };
        if Instant::now() >= deadline {
            return StopAsk::Unreachable(unanswered);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
/// How often the wrapper re-ensures its own console tab (#1973): at startup, when
/// Herdr (re)appears, and after a viewer is killed, without ever blocking the agent.
const VIEWER_ENSURE_INTERVAL: Duration = Duration::from_secs(15);
/// Cap for the wrapper viewer's exponential backoff when ensuring keeps failing
/// or the console keeps dying (#1973): 15 s doubling to at most five minutes.
const VIEWER_ENSURE_MAX_INTERVAL: Duration = Duration::from_secs(300);

/// How long the chat bridge waits for a wrapper to answer a wake. The input is already queued,
/// and a wrapper that does not answer takes it at its next queue poll.
const CHAT_WAKE_TIMEOUT: Duration = Duration::from_secs(2);

/// How `run-headless` treats the harness's permission prompts (`#671 headless-approval-surface`).
#[derive(Clone, Copy, Debug)]
pub struct HeadlessApprovals {
    /// Hold them for the owner's answer; false denies them at once.
    pub enabled: bool,
    /// How long one waits for the owner before it is denied, when the
    /// command line says (`run-headless --approval-timeout`); `None` takes
    /// the agent's permission policy (#2421: profile, then registry
    /// default, then 0 = deny at once).
    pub timeout: Option<Duration>,
    /// Refuse answers from the harness's control group ([`wrapper::WrapperConfig`]).
    pub cgroup_check: bool,
}

/// What `start --mode headless` registers.
#[derive(Clone, Debug, Default)]
pub struct HeadlessStart {
    /// Harness to run; only `claude` in this build.
    pub harness: String,
    /// Model passed to the harness as `--model`.
    pub model: Option<String>,
    /// Reasoning effort passed as `--effort` and recorded on the agent record (#1216).
    pub reasoning_effort: Option<String>,
    /// Further harness arguments, such as `--settings FILE` or `--permission-mode dontAsk`.
    pub arguments: Vec<String>,
    /// Session to resume (a UUID begun in the same working directory); a new one otherwise.
    pub session: Option<String>,
    /// Start the wrapper as a detached process; `false` only registers (for a systemd unit).
    pub launch: bool,
    /// First input, queued before the wrapper starts.
    pub brief: Option<String>,
    /// One-line description of what the agent is for (#1342 agent-purpose-line),
    /// recorded display-only; `None` falls back to the brief's first line.
    pub purpose: Option<String>,
    /// Record the calling agent as creator and manager.
    pub record_edges: bool,
    /// Muse transport (`serve` or `exec`), recorded for Muse agents;
    /// `None` selects the harness default. Never switched at runtime.
    pub transport: Option<String>,
    /// Launch the wrapper as a detached setsid process instead of under its
    /// own systemd user unit (#1879). The unit is the default: the wrapper is
    /// never parented to Herdr or the caller's shell.
    pub detached: bool,
    /// Launch profile the start resolved, recorded on the agent record.
    pub profile: Option<String>,
    /// Declared masked paths resolved from the launch profile (#2163).
    pub masked_paths: Vec<String>,
    /// Per-agent masked-path override from `--masked-paths` (#2163):
    /// recorded and winning over the profile on every launch.
    pub masked_paths_override: Option<Vec<String>>,
    /// Start with no MCP servers (#2163), from the profile's opt-in;
    /// relaunches re-derive it from the current profile.
    pub no_mcp_servers: bool,
    /// Box the wrapper's harness child to this wrkslots slot (#3328
    /// headless-slot-box): an explicit `--slot`, or the slot a profile's
    /// `write_sandbox` derived from `--cwd`. Recorded in the same fields
    /// a pane lane records, so every relaunch of `run-headless` re-enters
    /// it. A coordinator box isn't a headless form and refuses at start.
    pub slot: Option<SlotLaunch>,
    /// Record the agent as pinned, a persistent lane (#917). The
    /// interactive start always carried this; the headless one dropped
    /// `--pinned` and a profile's `pinned` alike, so a headless lane
    /// couldn't be the persistent lane the flag promises (#3402).
    pub pinned: Option<bool>,
}

/// Why `harness` cannot run headless, naming the support-matrix row (#1879 E).
/// `None` when this build has a headless adapter for it.
#[must_use]
pub fn headless_refusal(harness: &str) -> Option<String> {
    if hl::adapter::adapter_for(harness).is_some() {
        return None;
    }
    Some(format!(
        "harness {harness:?} has no headless adapter (harness-support-matrix: \
         \"Headless mode itself\" is none for {harness}); headless runs {} in this build",
        hl::harnesses().join(", ")
    ))
}

/// Whether a headless lane's wrapper is there (#3328 headless-slot-box),
/// judged by the wrapper alone, never by its harness.
///
/// A control socket that answers `status` is alive, including while the
/// wrapper is `starting` or holding its harness in restart backoff
/// (`unreachable` with no harness pid): in both cases the wrapper is
/// already doing the job a revive would ask for, and launching a second
/// one beside it is the only thing a revive could add. A socket that won't
/// answer while `headless.lock` stands held is blocked rather than dead,
/// because something holds the one lock a wrapper takes before it serves
/// anything — a wrapper still starting, one stuck in exit handling, or a
/// takeover holder. A takeover or turnover marker is blocked too:
/// `run-headless` exits 0 at once on one, so a launch would read as a
/// revive that did nothing.
#[derive(Debug)]
pub(crate) enum WrapperState {
    /// The socket answered `status` with this answer.
    Alive(Value),
    /// Nothing may launch beside whatever stands there, for this reason.
    Blocked(String),
    /// No wrapper listens and no process holds its lock.
    Dead,
}

/// Whether some process holds `headless.lock` in `directory`.
///
/// The lock file is opened where it stands and never created, so a dry
/// run leaves the directory exactly as it found it. The probe takes the
/// lock for the instant it needs to learn that nobody holds it, as the
/// registry layout checks do; a wrapper that loses that instant exits
/// with its ordinary "another wrapper" refusal, and the revive that
/// probed is the launch that starts it again.
fn wrapper_lock_held(directory: &Path) -> std::result::Result<bool, String> {
    let path = directory.join(wrapper::LOCK_FILE);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(format!("open {}: {error}", path.display())),
    };
    match FileExt::try_lock_exclusive(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
            Ok(false)
        }
        Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
            Ok(true)
        }
        Err(error) => Err(format!("lock {}: {error}", path.display())),
    }
}

/// Why a standing takeover or turnover marker blocks a wrapper launch,
/// naming the command that finishes the operation instead.
pub(super) fn marker_block(record: &AgentRecord) -> Option<String> {
    let marker = takeover_marker(record)?;
    Some(if marker["state"] == "turnover" {
        format!(
            "agent {:?} is turning over to a fresh session; rerun `agentctl turnover {}` to \
             finish it first",
            record.name, record.name
        )
    } else {
        format!(
            "agent {:?} is taken over by an interactive session (tab {}); run `agentctl \
             handback {}` to resume it headless",
            record.name,
            marker["tab"].as_str().unwrap_or("?"),
            record.name
        )
    })
}

/// Whether a wrapper's status answer serves `record`'s session. A
/// pending record's wrapper may already hold the thread Codex minted
/// while the record write is still owed (#1233 review); it says so
/// with `session_unpersisted`, and this lane's socket naming that
/// thread is this lane, not another one beside it. Where the sidecar
/// beside the record names the thread for this placeholder, the
/// answer must name that one and no other. A sidecar that couldn't
/// be written leaves the wrapper's memory as the only copy, so its
/// unpersisted answer still counts there rather than the lane
/// reading as a stranger's.
pub(super) fn wrapper_serves_record(
    record: &AgentRecord,
    directory: &Path,
    answer: &Value,
) -> bool {
    let Some(recorded) = record.headless_session().ok() else {
        return false;
    };
    let Some(serving) = answer["session"].as_str() else {
        return false;
    };
    if serving == recorded {
        return true;
    }
    if !record.headless_session_pending()
        || answer["session_unpersisted"] != true
        || !claude::is_uuid(serving)
    {
        return false;
    }
    wrapper::discovered_session(directory, &recorded)
        .filter(|session| claude::is_uuid(session))
        .is_none_or(|session| session == serving)
}

/// How a blocked-wrapper message names `record`'s session: the real
/// one, a pending lane in words, or none. The placeholder itself
/// names no conversation, so no message prints it as one.
pub(super) fn recorded_session_words(record: &AgentRecord) -> String {
    if record.headless_session_pending() {
        "a pending session with no thread yet".to_owned()
    } else {
        record
            .headless_session()
            .unwrap_or_else(|_| "no valid session".to_owned())
    }
}

/// Keep a pending placeholder out of a presented wrapper answer: the
/// control socket names it so identity checks can agree on the lane,
/// but status and doctor mustn't print an id no rollout answers to.
/// A real thread the record hasn't taken yet stays, because it's true.
fn scrub_pending_wrapper_session(record: &AgentRecord, answer: &mut Value) {
    if record.headless_session_pending()
        && answer["session"].as_str() == record.headless_session().ok().as_deref()
    {
        answer["session"] = Value::Null;
        answer["session_pending"] = json!(true);
    }
}

/// The wrapper state of `record`, whose directory is `directory` — named
/// rather than derived, so an archived record is probed where it sits,
/// before anything renames it back.
pub(super) fn wrapper_state_at(record: &AgentRecord, directory: &Path) -> WrapperState {
    if let Some(blocked) = marker_block(record) {
        return WrapperState::Blocked(blocked);
    }
    let socket = hcontrol::socket_path(directory);
    // An archive directory regularly puts the socket past what a Unix
    // socket path holds, and `serve` refuses to bind there, so no
    // wrapper can be answering at one. The lock is the whole question
    // in that case, rather than a client error nobody can act on.
    let answer = if socket.as_os_str().len() >= 108 {
        Err(hcontrol::ClientError::NotRunning(
            "the control socket path is too long for a wrapper to serve".to_owned(),
        ))
    } else {
        hcontrol::request(&socket, &json!({"op": "status"}), Duration::from_secs(5))
    };
    let silent = match answer {
        Ok(answer) if answer["ok"] == true => {
            // A wrapper serving another session in this directory isn't
            // this record's wrapper, whatever it calls itself.
            let recorded = record.headless_session().ok();
            if let (Some(_), Some(serving)) = (&recorded, answer["session"].as_str()) {
                if !wrapper_serves_record(record, directory, &answer) {
                    return WrapperState::Blocked(format!(
                        "the wrapper in the directory of {:?} serves session {serving}, while \
                         the record names {}; refusing to treat it as this agent or to \
                         launch beside it",
                        record.name,
                        recorded_session_words(record)
                    ));
                }
            }
            return WrapperState::Alive(answer);
        }
        Ok(answer) => {
            // Something accepted the request and answered for the
            // socket, so the lane isn't dead however unusable the
            // answer is (`busy`, `outcome_unknown`, an older wrapper's
            // refusal).
            return WrapperState::Blocked(format!(
                "the headless wrapper of {:?} did not answer status usable ({})",
                record.name,
                answer["error"].as_str().unwrap_or("no reason given")
            ));
        }
        Err(hcontrol::ClientError::NotRunning(detail)) => detail,
        Err(error) => {
            return WrapperState::Blocked(format!(
                "the headless wrapper of {:?} could not be judged: {error}",
                record.name
            ));
        }
    };
    match wrapper_lock_held(directory) {
        Ok(true) => WrapperState::Blocked(format!(
            "no wrapper answers the control socket of {:?} ({silent}), but {} is held, so a \
             wrapper is starting, stuck, or held by a takeover; refusing to launch a second \
             one beside it",
            record.name,
            wrapper::LOCK_FILE
        )),
        Ok(false) => WrapperState::Dead,
        Err(error) => WrapperState::Blocked(format!(
            "the wrapper lock of {:?} could not be judged: {error}",
            record.name
        )),
    }
}

/// A wrapper launch a test pretends happened, in place of the systemd
/// unit or detached process `launch_wrapper` would really start.
///
/// Restore's scripted host scripts `host.run` alone, and a wrapper
/// launch reaches systemctl, this binary and the filesystem, so without
/// a seam here revive and restore could only be tested by weakening the
/// launch itself. The seam sits inside `launch_wrapper`, after the
/// recorded stop is cleared, so a test still proves the production path
/// cleared it. Like the wrkslots executable a revive test names, it's
/// test-only: production always launches the unit or the process.
#[cfg(test)]
#[derive(Clone)]
pub(crate) struct FakeWrapperLaunch {
    /// The pid the launch reports, and the socket answers from.
    pub wrapper_pid: u32,
    /// The `status` answer the fake wrapper serves. A missing session
    /// or wrapper pid is filled in from the record, as a real wrapper
    /// would answer them.
    pub status: Value,
    /// The harness identity the wrapper's spawn hook pins, when the
    /// test wants a harness to have spawned. `None` leaves the record
    /// as it stood, which is how a wrapper still starting — or one
    /// whose record still pins the previous boot — reaches restore.
    pub harness_identity: Option<CustomProcessIdentity>,
    /// A launch refusal, instead of a wrapper.
    pub error: Option<String>,
}

#[cfg(test)]
impl Default for FakeWrapperLaunch {
    fn default() -> Self {
        Self {
            wrapper_pid: 4242,
            status: json!({"ok": true, "status": "idle", "busy": false, "harness_pid": null,
                           "running_turn": null}),
            harness_identity: None,
            error: None,
        }
    }
}

#[cfg(test)]
type FakeLaunchCalls = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

#[cfg(test)]
thread_local! {
    static FAKE_WRAPPER_LAUNCH: std::cell::RefCell<Option<(FakeWrapperLaunch, FakeLaunchCalls)>> =
        const { std::cell::RefCell::new(None) };
}

/// The launches a test pretended, by agent name; dropping it ends the
/// pretense.
#[cfg(test)]
pub(crate) struct FakeWrapperLaunches(FakeLaunchCalls);

#[cfg(test)]
impl FakeWrapperLaunches {
    pub(crate) fn calls(&self) -> Vec<String> {
        self.0.borrow().clone()
    }
}

#[cfg(test)]
impl Drop for FakeWrapperLaunches {
    fn drop(&mut self) {
        FAKE_WRAPPER_LAUNCH.with(|cell| *cell.borrow_mut() = None);
    }
}

/// Pretend every wrapper launch on this thread starts `fake`.
#[cfg(test)]
#[must_use]
pub(crate) fn pretend_wrapper_launch(fake: FakeWrapperLaunch) -> FakeWrapperLaunches {
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    FAKE_WRAPPER_LAUNCH.with(|cell| *cell.borrow_mut() = Some((fake, calls.clone())));
    FakeWrapperLaunches(calls)
}

/// Serve `answer` for every control request in `directory`, bound
/// before this returns so a probe can never see an absent socket. The
/// server thread outlives the test, as the other fake wrappers' do.
#[cfg(test)]
pub(crate) fn serve_fake_wrapper(directory: &Path, answer: Value) {
    let (sender, receiver) = hcontrol::channel();
    hcontrol::serve(&hcontrol::socket_path(directory), sender, |request| request).unwrap();
    std::thread::spawn(move || {
        while let Ok(request) = receiver.recv() {
            let _ = request.reply.send(answer.clone());
        }
    });
}

#[cfg(test)]
impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// The pretended launch of `agent_name`, or `None` when this thread
    /// pretends nothing and the real unit or process should start.
    fn fake_launch_wrapper(&self, agent_name: &str) -> Option<Result<u32>> {
        let (fake, calls) = FAKE_WRAPPER_LAUNCH.with(|cell| cell.borrow().clone())?;
        calls.borrow_mut().push(agent_name.to_owned());
        Some((|| {
            if let Some(error) = &fake.error {
                return Err(fail(error.clone()));
            }
            let mut record = self.load(agent_name)?;
            if let Some(identity) = &fake.harness_identity {
                record.harness_identity = Some(identity.clone());
                // The real spawn hook skips a pinned record and
                // keeps the identity owed, while the wrapper it
                // belongs to comes up either way. A guarded save
                // here would instead fail a revive launch under its
                // own restart journal, which production doesn't.
                let _ = self.save_skipping_pinned(&record)?;
            }
            let mut answer = fake.status.clone();
            if answer["session"].is_null() {
                answer["session"] = json!(record.headless_session().ok());
            }
            if answer["wrapper_pid"].is_null() {
                answer["wrapper_pid"] = json!(fake.wrapper_pid);
            }
            serve_fake_wrapper(&self.directory(agent_name)?, answer);
            Ok(fake.wrapper_pid)
        })())
    }
}

impl AgentRecord {
    /// A headless agent driven by `agentctl run-headless`.
    pub(super) fn is_headless(&self) -> bool {
        self.adapter == hl::ADAPTER
    }

    /// A valid wrapper-spec session, borrowed: the census form.
    fn valid_headless_session(&self) -> Option<&str> {
        self.extra
            .get("headless")
            .filter(|spec| known_headless_spec(spec.get("schema")))
            .and_then(|spec| {
                let session = spec["session"].as_str()?;
                let harness = spec["harness"].as_str().unwrap_or("claude");
                let valid = hl::adapter::adapter_for(harness).map_or_else(
                    || claude::is_uuid(session),
                    |adapter| adapter.valid_session_id(session),
                );
                valid.then_some(session)
            })
    }

    /// The session the one recorded-session census counts (#2731):
    /// a real wrapper record's valid `headless.session`, never a
    /// stray `headless` key on another adapter.
    pub(super) fn recorded_headless_session(&self) -> Option<&str> {
        // A pending session is a placeholder agentctl minted for a
        // harness that mints its own (#1233): no census may count it as
        // a conversation, and no stop may wait for its writers.
        (self.is_headless() && !self.headless_session_pending())
            .then(|| self.valid_headless_session())
            .flatten()
    }

    /// Whether the recorded session is still pending: Codex hasn't named
    /// its thread yet, so the spec's session is only a placeholder.
    pub(super) fn headless_session_pending(&self) -> bool {
        self.is_headless()
            && self
                .extra
                .get("headless")
                .and_then(|spec| spec.get("session_pending"))
                .and_then(Value::as_bool)
                == Some(true)
    }

    /// Drop the wrapper's session, keeping its spec's shape (#2731).
    pub(super) fn clear_headless_session(&mut self) {
        if self.is_headless() {
            if let Some(headless) = self.extra.get_mut("headless") {
                headless["session"] = Value::Null;
            }
        }
    }

    /// The harness session of a headless record.
    pub(super) fn headless_session(&self) -> Result<String> {
        self.valid_headless_session()
            .map(str::to_owned)
            .ok_or_else(|| {
                fail(format!(
                    "headless agent {:?} has no valid session in its record",
                    self.name
                ))
            })
    }
}

/// `arguments` with any `--effort` setting replaced by `effort` (#1216).
pub(crate) fn with_effort_argument(arguments: &[String], effort: &str) -> Vec<String> {
    let mut kept = Vec::new();
    let mut iter = arguments.iter();
    while let Some(argument) = iter.next() {
        if argument == "--effort" {
            let _ = iter.next();
        } else if !argument.starts_with("--effort=") {
            kept.push(argument.clone());
        }
    }
    kept.extend(["--effort".to_owned(), effort.to_owned()]);
    kept
}

/// `arguments` with any `--model` setting replaced by `model` (#1396).
pub(crate) fn with_model_argument(arguments: &[String], model: &str) -> Vec<String> {
    let mut kept = Vec::new();
    let mut iter = arguments.iter();
    while let Some(argument) = iter.next() {
        if argument == "--model" {
            let _ = iter.next();
        } else if !argument.starts_with("--model=") {
            kept.push(argument.clone());
        }
    }
    kept.extend(["--model".to_owned(), model.to_owned()]);
    kept
}

/// The harness arguments a headless launch of `record` runs: its recorded
/// arguments with the declared effort and model applied (#1396).
pub(crate) fn declared_arguments(record: &AgentRecord) -> Vec<String> {
    let mut arguments = record.arguments.clone();
    if let Some(effort) = record.reasoning_effort.as_deref() {
        arguments = with_effort_argument(&arguments, effort);
    }
    if let Some(model) = record.declared_model() {
        arguments = with_model_argument(&arguments, &model);
    }
    arguments
}

/// Records each harness process the wrapper starts as the record's `harness_identity`, the
/// process whose descendants act for the agent: agentctl's caller-ancestry checks and
/// agent-teams sender proof find a headless coordinator through it.
struct RecordIdentity<'m, 'a, A: ManagedApi + ?Sized> {
    manager: &'m ManagedAgents<'a, A>,
    name: String,
    token: String,
    /// Spawned harness pids for the slot-owner bind thread (#3328), when
    /// the lane holds a slot. The harness is the owner rather than the
    /// wrapper, even though the wrapper outlives it: `transfer-owner`
    /// accepts a process in the caller's ancestry or inside the slot's
    /// own box, and the wrapper runs outside the box on purpose. The
    /// bind runs on its own thread because a busy registry lock can hold
    /// it for minutes, and this loop is what drains the queue.
    slot_binds: Option<std::sync::mpsc::Sender<u32>>,
    /// The pid last sent for binding, so the pin retry — which re-runs
    /// this hook while an identity settles — queues one transfer a spawn.
    slot_bind_sent: Mutex<Option<u32>>,
}

impl<A: ManagedApi + ?Sized> wrapper::Hooks for RecordIdentity<'_, '_, A> {
    fn harness_spawned(&self, pid: u32) -> std::result::Result<(), String> {
        // No previous run's identity survives a new spawn (#1221): clear it
        // first, then re-observe until stable and post-exec. A failed
        // observation leaves the record cleared, never stale, and the
        // wrapper keeps retrying in the background / on init.
        self.with_record(|record| {
            record.harness_identity = None;
            Ok::<(), String>(())
        })?;
        let observed =
            agent_queue::identity::observe_stable(u64::from(pid), Duration::from_secs(2))
                .map_err(|error| format!("observe harness process {pid}: {error}"))?;
        self.with_record(|record| {
            record.harness_identity = Some(observed.identity.clone());
            Ok::<(), String>(())
        })?;
        if let Some(binds) = &self.slot_binds {
            let mut sent = self
                .slot_bind_sent
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if *sent != Some(pid) {
                *sent = Some(pid);
                let _ = binds.send(pid);
            }
        }
        Ok(())
    }

    fn session_discovered(
        &self,
        session: &str,
    ) -> std::result::Result<(), wrapper::SessionPersistError> {
        // The thread Codex minted becomes the lane's session in every
        // form the record carries (#1233), before the wrapper settles
        // the turn that named it. A record that already names a real,
        // different thread refuses: two threads can't both be this lane.
        self.with_record(|record| {
            if !record.headless_session_pending()
                && record.valid_headless_session() != Some(session)
            {
                return Err(wrapper::SessionPersistError::Mismatch(format!(
                    "the record already names session {:?}, not the discovered {session}",
                    record.valid_headless_session()
                )));
            }
            record.clear_session_selectors_differing_from(Some(session));
            if let Some(spec) = record
                .extra
                .get_mut("headless")
                .and_then(Value::as_object_mut)
            {
                spec.insert("session".to_owned(), json!(session));
                spec.remove("session_pending");
            }
            record.set_observed_native_session(session);
            Ok(())
        })
    }
}

impl<'m, 'a, A: ManagedApi + ?Sized> RecordIdentity<'m, 'a, A> {
    fn with_record<E: From<String>>(
        &self,
        update: impl FnOnce(&mut super::AgentRecord) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        // A stop holds the lifecycle lock while it waits for this wrapper; never wait long.
        let _lock = self
            .manager
            .lock_with_runtime(
                &self.name,
                &agent::GraceRuntime::new(Duration::from_secs(5)),
            )
            .map_err(|error| E::from(format!("lock the record: {error}")))?;
        let mut record = self
            .manager
            .load(&self.name)
            .map_err(|error| E::from(error.to_string()))?;
        if record.token != self.token {
            return Err(E::from(
                "the record was replaced; not recording the harness".to_owned(),
            ));
        }
        update(&mut record)?;
        // The wrapper's own bookkeeping, not an operator's ask. A
        // pinned lane keeps the bytes its journal or stop judged,
        // and the skip travels as the hook's error, which the
        // wrapper already logs as an error event and keeps owed:
        // a harness identity re-pins on its retry loop, and a
        // discovered session stays in its sidecar for the next
        // init. Claiming success here would drop that retry.
        match self.manager.save_skipping_pinned(&record) {
            Ok(None) => Ok(()),
            Ok(Some(reason)) => Err(E::from(format!(
                "the record update was skipped, because {reason}"
            ))),
            Err(error) => Err(E::from(error.to_string())),
        }
    }
}

/// The `from` a headless enqueue is stamped with, refusing a sender
/// identity this path may not claim (#2590). A `:` identity is never an
/// agent name: the owner's console lines are `console:<user>`, written by
/// the wrapper itself with its own origin stamp and never through here,
/// and the designed timer identity (`turnover-timer`) has no colon.
/// `owner` IS a valid agent name, so it is not refused; the enqueue stamps
/// it `sender_agent: owner` and the wrapper gives it no owner standing.
/// Callers whose enqueue follows side effects (a start's record, a
/// turnover's journal and session switch) call this first.
fn headless_sender() -> Result<String> {
    let from = std::env::var("AGENTCTL_AGENT")
        .ok()
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "agentctl".to_owned());
    if from.contains(':') {
        return Err(fail(format!(
            "AGENTCTL_AGENT {from:?} is not a usable sender name (no ':')"
        )));
    }
    Ok(from)
}

/// Stamp an `owner`-agent item so the wrapper does not read its
/// `from: owner` as the human owner's own item (#2590).
fn stamp_owner_agent(item: &mut Value, from: &str) {
    if from == "owner" {
        item["sender_agent"] = json!("owner");
    }
}

/// The stamps only agentctl's own headless work carries, beside the
/// routing fields every enqueue writes.
#[derive(Default)]
struct HeadlessStamps<'a> {
    /// How the wrapper must order the item. An item carrying one
    /// stays in ordinary `inbox/`, never the `inbox.v2/` every other
    /// headless item takes, so both editions' drainers can see and
    /// honour it.
    delivery_order: Option<&'a agent_queue::queue::DeliveryOrder>,
    /// The brief's own header sender, when it had one.
    sender: Option<&'a str>,
    /// Derive no sender from `$AGENTCTL_AGENT`. The headless model
    /// has no absent sender — `from` is what the wrapper and the
    /// event log read — so agentctl's own words say `agentctl`,
    /// which is the truth and what those readers already default to,
    /// rather than borrowing the shell that queued them.
    no_derived_sender: bool,
}

/// A slash pair's second write, settled: the brief when it queued,
/// else the orientation withdrawn and the state named. Orientation
/// first is what makes a crash leave visible teaching whose missing
/// dependency releases it; an error the process can see is different,
/// because teaching standing alone beside a brief that never queued
/// would spend a fresh conversation's first turn on nothing, and the
/// operator can still stop the record or send work deliberately.
/// Its own function so a test can hand it the failure a fixture can't
/// cause between two writes.
fn finish_slash_pair(
    queue_root: &Path,
    agent_name: &str,
    orientation_id: &str,
    brief: Result<agent_queue::queue::Enqueued>,
) -> Result<agent_queue::queue::Enqueued> {
    let error = match brief {
        Ok(brief) => return Ok(brief),
        Err(error) => error,
    };
    let withdrawn = match agent_queue::queue::cancel(
        queue_root,
        orientation_id,
        "its slash brief could not be queued, so the orientation was withdrawn",
    ) {
        Ok(agent_queue::queue::CancelOutcome::SetAside) => {
            "the orientation was withdrawn untyped".to_owned()
        }
        Ok(outcome) => {
            format!("withdrawing the orientation answered {outcome:?}, so check its receipt")
        }
        Err(cancel) => format!("withdrawing the orientation also failed: {cancel}"),
    };
    Err(fail(format!(
        "agent {agent_name:?} is registered and running with no wrapper launched and          nothing queued for it, because its slash brief couldn't be queued: {error};          {withdrawn}. Stop it, or send work deliberately"
    )))
}

/// How long to wait for queue items to settle, and whether they did.
struct Settled {
    delivered: Vec<String>,
    pending: Vec<String>,
    quarantined: Vec<String>,
    cancelled: Vec<String>,
    unknown: Vec<String>,
    /// Why the queue itself could not be read, when it could not.
    errors: Vec<String>,
}

fn settle(queue_root: &Path, ids: &[String], wait: Duration) -> Settled {
    let deadline = Instant::now() + wait;
    loop {
        let mut settled = Settled {
            delivered: Vec::new(),
            pending: Vec::new(),
            quarantined: Vec::new(),
            cancelled: Vec::new(),
            unknown: Vec::new(),
            errors: Vec::new(),
        };
        for id in ids {
            // `settled_message_state` looks again while a rename can
            // explain two phases or none (#3091 review), even at a
            // zero deadline, so a transient duplicate keeps the wait
            // running below and only a persistent one reaches here.
            match agent_queue::queue::settled_message_state(queue_root, id) {
                Ok(Some(agent_queue::queue::MessageState::Processed)) => {
                    settled.delivered.push(id.clone())
                }
                Ok(Some(agent_queue::queue::MessageState::Failed)) => {
                    settled.quarantined.push(id.clone())
                }
                Ok(Some(agent_queue::queue::MessageState::Cancelled)) => {
                    settled.cancelled.push(id.clone())
                }
                // #3091: absent may be a rename caught mid-flight,
                // so it keeps the wait running below; absent at the
                // deadline is `unknown`, never delivered by default.
                Ok(None) => settled.unknown.push(id.clone()),
                Ok(Some(_)) => settled.pending.push(id.clone()),
                // A queue that cannot be read is unknown, never
                // pending (#3091 review): an item in two phases, a
                // mismatched artifact or a sealed queue is not still
                // queued, and `still_queued: true` would invite a
                // caller to wait for a delivery nothing can make.
                Err(error) => {
                    settled.unknown.push(id.clone());
                    settled.errors.push(format!("{id}: {error}"));
                }
            }
        }
        if settled.pending.is_empty() && settled.unknown.is_empty() {
            return settled;
        }
        if Instant::now() >= deadline {
            return settled;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn queue_result(
    message_id: String,
    settled: Settled,
    blocked: Option<String>,
    superseded: Vec<String>,
) -> QueueResult {
    // #3091: delivered is earned by `processed/` alone. A vanished
    // item outranks every other state, a quarantine outranks a wait,
    // and a send whose only item was set aside is `cancelled`; an
    // empty drain stays vacuously delivered, as a cloud drain does.
    let outcome = if !settled.unknown.is_empty() {
        agent::QueueOutcome::Unknown
    } else if !settled.quarantined.is_empty() {
        agent::QueueOutcome::PossiblySubmitted
    } else if !settled.pending.is_empty() {
        agent::QueueOutcome::Pending
    } else if !settled.cancelled.is_empty() && settled.delivered.is_empty() {
        agent::QueueOutcome::Cancelled
    } else {
        agent::QueueOutcome::Delivered
    };
    let blocked = blocked.or_else(|| {
        if !settled.errors.is_empty() {
            return Some(format!(
                "the queue could not be read for {}; check agentctl receipt before sending anything again",
                settled.errors.join("; ")
            ));
        }
        if !settled.unknown.is_empty() {
            return Some(
                "the input has no artifact in any queue state; check agentctl receipt for it before sending anything again".to_owned(),
            );
        }
        (!settled.pending.is_empty()).then(|| {
            "the headless agent has not started every input yet; it is between tool calls or running a long one (see agentctl tail)".to_owned()
        })
    });
    QueueResult {
        message_id,
        delivered: settled.delivered,
        quarantined: settled.quarantined,
        pending: settled.pending,
        cancelled: settled.cancelled,
        unknown: settled.unknown,
        superseded,
        blocked,
        blocked_id: None,
        reclassified: Vec::new(),
        outcome,
    }
}

/// Judge the chat bridge's one headless input (#601, #3091 review).
/// Success means the model started it: its entry is in `processed/`.
/// Only a prompt the queue still holds is `Pending` with
/// `still_queued`; one set aside untyped is `Cancelled`, and one
/// with no artifact in any state is `Unknown`, because no drain
/// types either and a reminder must not count them typed. The
/// bridge still reads the queue again after any error, so a state
/// that changes under it loses no request.
fn chat_send_outcome(
    name: &str,
    id: &str,
    queue_root: &Path,
    result: QueueResult,
) -> Result<QueueResult> {
    let undelivered = |state: &str, still_queued: bool| agent::UndeliveredMessage {
        message: format!(
            "queued for headless agent {name:?}, which has {state}: {}",
            result.blocked.as_deref().unwrap_or("see agentctl tail")
        ),
        message_id: id.to_owned(),
        artifact: queue_root.to_path_buf(),
        still_queued,
        blocked_id: result.blocked_id.clone(),
    };
    match result.outcome {
        agent::QueueOutcome::Delivered if result.delivered.iter().any(|done| done == id) => {
            Ok(result)
        }
        agent::QueueOutcome::Cancelled => Err(AgentError::Cancelled(undelivered(
            "set it aside untyped (cancelled or expired)",
            false,
        ))),
        agent::QueueOutcome::Unknown => Err(AgentError::Unknown(undelivered(
            "no readable artifact for it in any queue state",
            false,
        ))),
        agent::QueueOutcome::PossiblySubmitted => Err(AgentError::PossiblySubmitted(undelivered(
            "set it aside as possibly submitted",
            false,
        ))),
        _ if result.pending.iter().any(|waiting| waiting == id) => {
            Err(AgentError::Pending(undelivered("not started it yet", true)))
        }
        // An aggregate naming this id nowhere claims nothing.
        _ => Err(AgentError::Unknown(undelivered(
            "no artifact for it in any queue state",
            false,
        ))),
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Whether a registered agent is headless.
    pub fn is_headless(&self, agent_name: &str) -> Result<bool> {
        Ok(self.load(agent_name)?.is_headless())
    }

    /// Whether this headless lane can ever ask an approval, for the
    /// console's banner and help (#1233 review). Codex exec, Antigravity and Pi
    /// have no approval surface and the Muse exec relay has no approval
    /// wire, so offering `approve aN` there promises a command that
    /// can only refuse.
    pub(crate) fn headless_takes_approvals(&self, agent_name: &str) -> bool {
        let Ok(record) = self.load(agent_name) else {
            return false;
        };
        match record.harness.as_str() {
            "claude" => true,
            "muse" => {
                record
                    .extra
                    .get("headless")
                    .and_then(|spec| spec["transport"].as_str())
                    != Some("exec")
            }
            _ => false,
        }
    }

    /// Whether this headless lane's adapter takes an interrupt, for
    /// the console's banner and help. Antigravity's positional stream
    /// has no interrupt command, so offering one there would promise
    /// a command that can only refuse.
    pub(crate) fn headless_supports_interrupt(&self, agent_name: &str) -> bool {
        let Ok(record) = self.load(agent_name) else {
            return false;
        };
        hl::adapter::adapter_for(&record.harness)
            .is_some_and(|adapter| adapter.supports_interrupt())
    }

    /// Whether `agent_name` is driven by the generic rules (`--harness unknown`): agentctl reads
    /// no transcript of it, so the chat bridge cannot capture reply blocks from it reliably and
    /// asks it to reply with `chat reply` (#896 chat-receipt-needs-evidence).
    pub fn is_unknown_harness(&self, agent_name: &str) -> Result<bool> {
        Ok(crate::unknown_harness::is_unknown(
            &self.load(agent_name)?.harness,
        ))
    }

    /// Register a headless agent and, unless `options.launch` is false, start its wrapper as a
    /// detached process.
    pub fn start_headless(
        &self,
        agent_name: &str,
        cwd: &Path,
        options: HeadlessStart,
    ) -> Result<Value> {
        let brief = options.brief.clone();
        let result = self.start_headless_inner(agent_name, cwd, options);
        self.finish_direct_report_start(agent_name, brief, result)
    }

    fn start_headless_inner(
        &self,
        agent_name: &str,
        cwd: &Path,
        mut options: HeadlessStart,
    ) -> Result<Value> {
        name(agent_name)?;
        // Before a slot query, a record, a unit, or a tab. The
        // locked recheck below is the binding one.
        self.refuse_reserved_name(agent_name, "headless start")?;
        // A whitespace-only brief is no brief at all, and it
        // refuses before any record exists (owner 358 review). An
        // empty string still means no brief here, as it always has;
        // the composed text couldn't say this, because an
        // orientation above blank work isn't blank.
        if options
            .brief
            .as_deref()
            .is_some_and(|brief| !brief.is_empty() && brief.trim().is_empty())
        {
            return Err(fail("brief must not be blank (white space only)"));
        }
        // #2590: a brief's sender is refused before any record or queue
        // change, never after the agent is half registered.
        if options
            .brief
            .as_deref()
            .is_some_and(|text| !text.is_empty())
        {
            headless_sender()?;
        }
        if let Some(purpose) = options.purpose.as_deref() {
            super::control::validated_purpose(purpose)?;
        }
        let Some(adapter) = hl::adapter::adapter_for(&options.harness) else {
            return Err(fail(headless_refusal(&options.harness).unwrap_or_default()));
        };
        if options.harness == "agy" && options.session.is_some() {
            return Err(fail(
                "Antigravity headless starts a fresh conversation; wrapper restarts resume its bound conversation",
            ));
        }
        if options.harness == "agy" && options.detached {
            return Err(fail("Antigravity headless requires systemd supervision"));
        }
        // #1879 D, #3402: settle the launch form before any record,
        // unit or tab change, so a refusal writes nothing and the slot
        // preflight below judges the form that will really run. No
        // systemctl at all means the detached form; a manager that
        // isn't answering still refuses (see `resolve_detached`).
        if options.launch {
            let missing = crate::restore::program_missing(&crate::restore::systemctl_program());
            options.detached = resolve_detached(
                options.detached,
                options.harness == "agy",
                missing,
                !options.detached && !missing && systemd_user_available(),
            )
            .map_err(|refusal| fail(refusal.to_owned()))?;
        }
        if let Some(effort) = options.reasoning_effort.as_deref() {
            crate::profiles::validate_effort(&options.harness, effort)?;
        }
        adapter
            .validate_arguments(&options.arguments)
            .map_err(fail)?;
        // A transport this harness doesn't take refuses before any
        // directory exists, like every other start refusal.
        let transport = match options.transport.as_deref() {
            Some(transport) => {
                let parsed = hl::muse::Transport::parse(transport).ok_or_else(|| {
                    fail(format!(
                        "headless Muse transport is \"serve\" or \"exec\", not {transport:?}"
                    ))
                })?;
                if options.harness != "muse" {
                    return Err(fail(
                        "--transport applies only to a headless Muse (--harness muse)".to_owned(),
                    ));
                }
                Some(parsed)
            }
            None => None,
        };
        if let Some(refusal) = masked_slot_refusal(
            &options.harness,
            options.slot.is_some(),
            &crate::masked::effective_masked_paths(
                &options.masked_paths,
                options.masked_paths_override.as_deref(),
            ),
        ) {
            return Err(fail(refusal));
        }
        // #1822 (coordb): headless Claude has no bypass carve-out; the
        // launch's own harness args must carry it, alongside the wrapper's
        // --permission-prompts mediation. Codex and Antigravity have
        // none either (#1233): neither stream gives the wrapper an
        // approval prompt it can hold, so the bypass is what keeps a
        // turn from parking on a prompt nobody can answer.
        if matches!(options.harness.as_str(), "claude" | "codex" | "agy") {
            crate::profiles::require_permission_bypass(
                &format!("agent {agent_name:?} launch"),
                &options.harness,
                &options.arguments,
            )?;
        }
        let cwd = fs::canonicalize(cwd)
            .map_err(|error| fail(format!("working directory {}: {error}", cwd.display())))?;
        // The profile file that governs this lane, settled from where
        // the caller stands and before a slot moves the lane anywhere
        // (#3328 review). A named profile takes the refusing search the
        // CLI already made, so both read one file; a lane that names
        // none pins a file only when one actually stands there. The
        // record carries the root from here on, because every later
        // search would start in a directory the lane itself writes.
        let configuration_root = if options.profile.is_some() {
            Some(crate::profiles::configuration_root(
                &cwd,
                &self.registry,
                false,
            )?)
        } else {
            crate::profiles::configuration_root_if_present(&cwd, &self.registry)?
        };
        // Approvals-on refuses at start for Codex (#1233), before any
        // record or unit: a unit that refused on launch would burn its
        // whole start limit saying so. A policy that can't be read
        // leaves the built-in default, as the wrapper launch does.
        if options.harness == "codex" {
            let policy = configuration_root
                .as_ref()
                .and_then(|root| {
                    crate::profiles::permission_policy_at(root, options.profile.as_deref()).ok()
                })
                .unwrap_or_default();
            if let Some(refusal) =
                codex_approvals_refusal(policy.approval_timeout_s, &policy.source)
            {
                return Err(fail(refusal));
            }
        }
        // #3015: the cap preflight, unlocked, before any slot query,
        // record or queue.
        self.direct_report_preflight(agent_name, options.record_edges, options.brief.as_deref())?;
        // #3328 headless-slot-box: the slot is resolved through the slot
        // manager before any record exists, by the same path a pane start
        // takes, and the lane works where the slot lands whatever
        // directory the caller stood in. Only the harness child enters
        // the box, at wrapper launch; the wrapper needs the registry.
        let (cwd, slot, wrkslots_bin) = match options.slot.as_ref() {
            Some(launch) => {
                if launch.project_box {
                    return Err(fail(
                        "--project-box doesn't apply to a headless agent (#3328): a coordinator                          box leaves every slot and the registry writable, which is the opposite                          of what boxing a headless harness is for. Give the lane its own slot                          with --slot, or start the coordinator interactively",
                    ));
                }
                // Both refusals land before the slot manager is asked
                // and before any record exists (#3328 review), so a
                // start that can't launch leaves nothing half-written.
                if options.launch && options.detached {
                    if let Some(refusal) = mount_view_slot_refusal(
                        agent_name,
                        Some(&launch.slot),
                        crate::relay::box_kind(),
                        SlotLaunchForm::Detached,
                    ) {
                        return Err(fail(refusal));
                    }
                }
                if let Some(refusal) = masked_slot_refusal(
                    &options.harness,
                    true,
                    &crate::masked::effective_masked_paths(
                        &options.masked_paths,
                        options.masked_paths_override.as_deref(),
                    ),
                ) {
                    return Err(fail(refusal));
                }
                // The source first (#3328 review): once the
                // configuration fills the executable in, a manager only
                // this shell knew about reads exactly like a configured
                // one, and the record is where a timer or a pane later
                // has to find it.
                let wrkslots_bin = self.shell_only_wrkslots(launch.executable.as_deref())?;
                let mut launch = launch.clone();
                if launch.executable.is_none() {
                    launch.executable = self.headless_wrkslots(None)?;
                }
                let resolved =
                    resolve_slot_launch(&self.registry, &launch, &cwd, &options.harness, true)?;
                (resolved.cwd.clone(), Some(resolved), wrkslots_bin)
            }
            None => (cwd, None, None),
        };
        // A lane must not be governed by a file inside the ground it
        // writes (#3328 review). The landing directory counts beside
        // the slot directory, since an Eden mount or its alias sits
        // outside the slot and the lane writes both. This refuses
        // before any record exists, and it also catches the honest
        // case: a checkout carrying its own `.agentctl/profiles.json`,
        // started from inside its slot, where the CLI read that file
        // and the wrapper would have gone on reading whatever the lane
        // made of it.
        if let (Some(root), Some(slot)) = (&configuration_root, &slot) {
            let root = fs::canonicalize(root).unwrap_or_else(|_| root.clone());
            if root.starts_with(&slot.slot_path) || root.starts_with(&slot.cwd) {
                return Err(fail(format!(
                    "the profile configuration at {} sits inside slot {:?} (slot directory \
                     {}, working directory {}), which {agent_name:?} itself writes; refusing \
                     to let a file there govern the lane's masks, environment and timeouts, \
                     and nothing was recorded. Start the lane from the project that holds its \
                     profiles, or keep the profile file beside the registry",
                    root.display(),
                    slot.launch.slot,
                    slot.slot_path.display(),
                    slot.cwd.display()
                )));
            }
        }
        if let Some(root) = &configuration_root {
            let (registry_required, selected, profiles) =
                crate::profiles::required_env_at(root, None)?;
            crate::profiles::check_required_env(
                &options.harness,
                &crate::profiles::effective_environment(&[]),
                &registry_required,
                selected.as_ref(),
                &profiles,
            )?;
        }
        let (session, resumed) = match options.session {
            Some(session) if adapter.valid_session_id(&session) => {
                (session.to_ascii_lowercase(), true)
            }
            Some(session) => {
                return Err(fail(format!(
                    "--resume for a headless agent takes a session UUID, not {session:?}"
                )))
            }
            None => (
                adapter
                    .new_input_id()
                    .map_err(|error| fail(format!("make a session ID: {error}")))?,
                false,
            ),
        };
        if resumed {
            // #3194 headless-session-writers: the wrapper's second-writer
            // guard, applied before it can cost anything. A conversion made
            // 125 ms after `stop` once wrote a record and a unit for a
            // session the old Claude Code still held, and the unit burned
            // its whole start limit refusing. Wait briefly for the writers
            // to exit, then refuse by name with their pids and programs,
            // with no record, directory or unit written. The writers aren't
            // signalled: a legitimate interactive session looks exactly
            // like a lingering one, and `stop` is the command that owns
            // ending one. A fresh session needs none of this, since nobody
            // can be writing a UUID this call just minted.
            let wait = self.writer_wait(RESUMED_SESSION_WAIT);
            let writers = wrapper::wait_for_session_clear(&session, wait);
            if !writers.is_empty() {
                return Err(refused(format!(
                    "process(es) {} already run session {session} after waiting {} s; \
                     refusing to register {agent_name:?} headless on it, and nothing was \
                     written. Stop the agent running that session (or exit it), then start \
                     again; agentctl didn't signal those processes, because one of them \
                     may be a session somebody is using",
                    wrapper::describe_writers(&writers),
                    wait.as_secs()
                )));
            }
        }
        let mut arguments = Vec::new();
        if let Some(model) = options.model.as_deref() {
            arguments.extend(["--model".to_owned(), model.to_owned()]);
        }
        if let Some(effort) = options.reasoning_effort.as_deref() {
            arguments.extend(["--effort".to_owned(), effort.to_owned()]);
        }
        arguments.extend(options.arguments.iter().cloned());
        if options.harness == "agy" {
            adapter.validate_arguments(&arguments).map_err(fail)?;
        }

        let lock = self.lock(agent_name)?;
        self.refuse_reserved_name(agent_name, "headless start")?;
        // The lock resolved a kept alias to the renamed agent; the
        // old name itself must not be registered while the alias
        // lives, or this directory's queue and status would resolve
        // through it to that agent (#3015).
        self.refuse_live_alias(agent_name)?;
        let directory = self.directory(agent_name)?;
        if fs::symlink_metadata(&directory).is_ok() {
            return Err(fail(format!(
                "agent {agent_name:?} already registered; stop it before reusing the name"
            )));
        }
        let (direct_lock, prepared) = self.direct_report_authoritative(
            agent_name,
            options.record_edges,
            options.brief.as_deref(),
        )?;
        self.create_agent_directory(&directory)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|error| fail(error.to_string()))?;
        let mut extra = BTreeMap::new();
        // Start is the only writer that chooses the schema (#3328
        // review): a slotted lane names the schema a build without
        // headless slots refuses, rather than one it would run unboxed.
        let schema = if slot.is_some() {
            SPEC_SCHEMA_SLOT
        } else {
            SPEC_SCHEMA
        };
        let mut spec = json!({"schema": schema, "harness": options.harness, "session": session});
        if options.harness == "codex" && !resumed {
            // Codex mints its thread on the first turn (#1233): this
            // session is only a placeholder until the wrapper records
            // the real thread, and no census may count it.
            spec["session_pending"] = json!(true);
        }
        if let Some(transport) = transport {
            spec["transport"] = json!(transport.as_str());
        }
        if let Some(wrkslots_bin) = &wrkslots_bin {
            spec[slot::WRKSLOTS_BIN_KEY] = json!(wrkslots_bin.display().to_string());
        }
        extra.insert("headless".to_owned(), spec);
        let mut record = AgentRecord {
            storage_directory: None,
            nested: None,
            adapter: hl::ADAPTER.to_owned(),
            mode: hl::MODE.to_owned(),
            backend: "none".to_owned(),
            paused: false,
            runtime_home: None,
            pane_reported_by_agentctl: false,
            custom_process_identity: None,
            foreign_shell_identity: None,
            terminal_id: None,
            harness_identity: None,
            name_history: Vec::new(),
            anchor_rule: None,
            former_names: Vec::new(),
            native_session: None,
            profile: options.profile.clone(),
            configuration_root: configuration_root
                .as_ref()
                .map(|root| root.display().to_string()),
            slot: slot.as_ref().map(|slot| slot.launch.slot.clone()),
            slot_project: slot
                .as_ref()
                .map(|slot| slot.recorded_project.display().to_string()),
            slot_isolation: slot.as_ref().map(|slot| slot.isolation.clone()),
            slot_path: slot
                .as_ref()
                .map(|slot| slot.slot_path.display().to_string()),
            slot_checkout_alias: slot.as_ref().and_then(|slot| {
                slot.launch
                    .checkout_alias
                    .as_ref()
                    .map(|alias| alias.display().to_string())
            }),
            masked_paths: crate::masked::effective_masked_paths(
                &options.masked_paths,
                options.masked_paths_override.as_deref(),
            ),
            masked_paths_override: options.masked_paths_override.clone(),
            reasoning_effort: options.reasoning_effort.clone(),
            environment_names: Vec::new(),
            agentcloud: None,
            launch_spec: None,
            extra,
            name: agent_name.to_owned(),
            token: format!("{}-{}", now.as_nanos(), std::process::id()),
            harness: options.harness.clone(),
            cwd: cwd.display().to_string(),
            created_at: now.as_secs_f64(),
            schema: 1,
            lifecycle: "running".to_owned(),
            workspace_id: None,
            tab_id: None,
            pane_id: None,
            session_agent: None,
            session_value: None,
            model: options.model.clone(),
            model_override: None,
            args_override: None,
            user_args: Some(options.arguments.clone()),
            args_change: None,
            resolved_model: None,
            resume: None,
            arguments,
            startup_warning: None,
            effective_reasoning_effort: None,
            error: None,
            goal: None,
            goal_delivery: None,
            goal_session_id: None,
            goal_command: None,
            goal_messages: BTreeMap::new(),
            goal_message_id: None,
        };
        self.apply_prepared_edges(&mut record, &prepared);
        if let Some(pinned) = options.pinned {
            record.set_pinned(Some(pinned));
        }
        if let Some(purpose) = super::control::resolve_purpose(
            options.purpose.as_deref(),
            None,
            options.brief.as_deref(),
        ) {
            record.set_purpose(Some(&purpose));
        }
        self.save(&record)?;
        drop(direct_lock);
        let queue_root = self.queue(agent_name)?;
        agent_queue::queue::prepare(&queue_root)?;
        // Owner 358: a fresh conversation with a brief gets the
        // orientation inside the brief's own queue item, so batching
        // can't split the pair or order the teaching after the task.
        // Composed here, after the purpose and cap reads above, and
        // `options.brief` stays pristine for the roster message. A
        // resumed session, and a start with no brief, queue exactly
        // what they queued before.
        let brief_id = match options.brief.as_deref().filter(|text| !text.is_empty()) {
            Some(text) => {
                // Raw selectors resume too (owner 358 review).
                let orientation = (!resumed
                    && !crate::profiles::raw_resume_selector(&options.harness, &options.arguments))
                .then(|| self.orientation_for_record(&record, &record.name, false));
                let slash = orientation
                    .as_ref()
                    .filter(|_| crate::orientation::slash_brief(text));
                if let Some(orientation) = slash {
                    // A single-line slash brief travels bare, so the
                    // pair queues whole before any wrapper exists,
                    // under one delivery lock, orientation first. Its
                    // `after` names the brief's deterministic id, so
                    // the wrapper can't pick or batch the teaching
                    // ahead of the command, and a crash between the
                    // writes leaves visible teaching whose missing
                    // dependency releases it rather than an untaught
                    // slash alone. Both texts are checked before the
                    // first write, which takes the deterministic
                    // failures off the table; a second write that
                    // still fails withdraws the first. The brief
                    // carries the work and the teaching doesn't, so
                    // a crash that leaves the orientation standing
                    // alone hasn't given the lane anything a verdict
                    // stamp or contact proof could count.
                    for candidate in [orientation.as_str(), text] {
                        if let Some(refusal) = crate::agent::enqueue_refusal(candidate, false, None)
                        {
                            return Err(fail(format!(
                                "agent {agent_name:?} is registered and running with no \
                                 wrapper launched and nothing queued for it: {refusal}"
                            )));
                        }
                    }
                    let suffix = &format!("{:x}", Sha256::digest(record.token.as_bytes()))[..16];
                    let brief_id = format!("brief-{suffix}");
                    let orientation_id = format!("orientation-{suffix}");
                    let order = agent_queue::queue::DeliveryOrder::After {
                        id: brief_id.clone(),
                    };
                    let header_sender = crate::agent::header_sender(text);
                    let identity = agent_queue::queue::directory_identity(&queue_root)?;
                    let brief = {
                        let _delivery = agent_queue::queue::lock_delivery(
                            &queue_root,
                            identity,
                            &agent_queue::fsio::Blocking,
                        )?;
                        self.enqueue_headless_stamped(
                            &queue_root,
                            orientation,
                            Some(&orientation_id),
                            "normal",
                            "turn-boundary",
                            None,
                            false,
                            None,
                            SendKind::Orientation,
                            &HeadlessStamps {
                                delivery_order: Some(&order),
                                sender: header_sender.as_deref(),
                                no_derived_sender: true,
                            },
                            false,
                        )
                        .map_err(|error| {
                            fail(format!(
                                "agent {agent_name:?} is registered and running with no \
                                 wrapper launched and nothing queued for it, because its \
                                 orientation couldn't be queued: {error}"
                            ))
                        })?;
                        self.enqueue_headless_stamped(
                            &queue_root,
                            text,
                            Some(&brief_id),
                            "normal",
                            "turn-boundary",
                            None,
                            false,
                            None,
                            SendKind::Brief,
                            &HeadlessStamps::default(),
                            false,
                        )
                    };
                    // The lock is down, so withdrawing sets the item
                    // aside rather than only tombstoning it.
                    Some(finish_slash_pair(&queue_root, agent_name, &orientation_id, brief)?.id)
                } else {
                    // One item, and it's the brief whether or not
                    // the teaching rides above it: a resumed lane's
                    // brief is work on exactly the same terms.
                    let prompt = match &orientation {
                        Some(orientation) => crate::orientation::with_brief(orientation, text),
                        None => text.to_owned(),
                    };
                    Some(
                        self.enqueue_headless(
                            &queue_root,
                            &prompt,
                            None,
                            "normal",
                            "turn-boundary",
                            None,
                            false,
                            None,
                            SendKind::Brief,
                        )?
                        .id,
                    )
                }
            }
            None => None,
        };
        // The lock goes into the launch rather than down here (#3328
        // review): dropping it first let a stop, a second start under
        // the same name or a revive judge the record in the window
        // before the wrapper stood, and the socket wait gives it back
        // as soon as the wrapper holds `headless.lock`. Either way the
        // viewer ensure below runs unlocked, which is the order it
        // needs, since it takes the viewer lock and then the record
        // lock briefly inside it.
        let launched = if options.launch {
            Some(if options.detached {
                self.launch_wrapper_detached(agent_name, lock)?
            } else {
                self.launch_wrapper_systemd(agent_name, crate::units::LaunchOrigin::Fresh, lock)?
            })
        } else {
            drop(lock);
            None
        };
        // #1973: a headless agent always shows in a Herdr tab running the console.
        // This goes through the ONE ensure path, unconditionally (a stale, blank or
        // tail viewer heals here too); best-effort, so viewer failure never fails
        // the start, and the wrapper keeps ensuring its own tab while it runs.
        if options.launch {
            match self.ensure_headless_console_tab(agent_name) {
                Ok(Some(tab)) => {
                    eprintln!("agentctl: viewer tab {tab} opened for {agent_name}")
                }
                // #3402: no workspace is known, so there is no tab to
                // open and nothing to warn about. The result's `next`
                // still names the console for whoever wants one.
                Ok(None) => {}
                Err(error) => {
                    eprintln!("agentctl: warning: no viewer tab for {agent_name}: {error}")
                }
            }
        }
        let mut result = self.status(agent_name)?;
        result["brief_message_id"] = json!(brief_id);
        result["wrapper_launched_pid"] = json!(launched);
        // Which form really ran (#3402). A host with no systemctl
        // launches detached without being asked, and the caller
        // shouldn't have to infer that from an absent unit.
        result["wrapper_launch"] = if !options.launch {
            Value::Null
        } else if options.detached {
            json!("detached")
        } else {
            json!("systemd-unit")
        };
        result["next"] = json!(if options.launch {
            format!("agentctl console {agent_name}")
        } else {
            format!(
                "register no detached wrapper: run `agentctl --registry {} run-headless {agent_name}` under a supervisor (agentctl install-units --headless {agent_name})",
                self.registry.display()
            )
        });
        Ok(result)
    }

    /// Start `agentctl run-headless NAME` under its own systemd user unit
    /// (#1879 D): the unit parents the wrapper, never Herdr or the caller.
    ///
    /// `lock` is the caller's lifecycle lock, held across the unit
    /// write, the reload, the enable and the restart, because that
    /// window is wide and a second launch inside it restarts a wrapper
    /// the first one started (#3328 review). The socket wait gives it
    /// back once the wrapper holds its own lock.
    fn launch_wrapper_systemd(
        &self,
        agent_name: &str,
        origin: crate::units::LaunchOrigin,
        lock: LifecycleLock,
    ) -> Result<u32> {
        let executable = std::env::current_exe()
            .map_err(|error| fail(format!("locate this agentctl: {error}")))?;
        let options = crate::units::InstallOptions {
            dest: systemd_user_dir()?,
            agentctl: executable,
            herdr: PathBuf::from("herdr"),
            registry: self.registry.clone(),
            bridge_unit: None,
            dry_run: false,
            force: true,
        };
        // A slot manager this caller named rides along (#3328): a
        // project that configures it only through the shell variable
        // would otherwise box a detached lane and refuse the same lane
        // under its unit. The slot itself stays in the record, never in
        // the unit, so refresh and turnover can't leave a stale copy,
        // and a relaunch that named no manager drops the unit's old
        // line so the record and the configuration decide. Every path
        // here is made absolute from where this command stands, since
        // the unit doesn't run there.
        let cwd = std::env::current_dir()
            .map_err(|error| fail(format!("locate the working directory: {error}")))?;
        let wrkslots = wrkslots_executable();
        let environment = crate::units::headless_unit_environment(
            &cwd,
            std::env::var("PATH").ok().as_deref(),
            std::env::var("CLAUDE_CONFIG_DIR").ok().as_deref(),
            std::env::var("CODEX_HOME").ok().as_deref(),
            wrkslots.as_deref(),
        );
        // Only the base file is read, and only a relaunch may keep
        // anything from it; a drop-in beside it isn't opened here.
        let existing = fs::read_to_string(
            options
                .dest
                .join(format!("agentctl-headless-{agent_name}.service")),
        )
        .ok();
        let unit = crate::units::headless_unit_for_launch(
            origin,
            existing.as_deref(),
            &self.registry,
            agent_name,
            environment,
        );
        let (file, contents) = crate::units::rendered_headless(&options, agent_name, &unit)?;
        // The shared installer path, not a bare write (#2622
        // agentctl-unit-names-collide-across-registries): a same-named
        // unit that provably names another registry is refused here,
        // before any reload or enable, however `force` is set above.
        crate::units::write_files(&options, &[(file.clone(), contents)])?;
        let unit = file.display().to_string();
        run_systemctl(&["daemon-reload"])?;
        run_systemctl(&["enable", &unit])?;
        // Restart, not `enable --now` (#3328 review): a unit whose old
        // main process is still joining a slot-owner bind reads as
        // active, so starting it would do nothing and its clean exit
        // would leave the lane down. Every caller already proved no
        // wrapper answers for this record, so the restart only ever
        // ends a lingering process or starts the first one.
        restart_headless_unit(&unit)
            .map_err(|error| fail(format!("systemctl --user restart {unit} failed: {error}")))?;
        let directory = self.directory(agent_name)?;
        let socket = hcontrol::socket_path(&directory);
        let pid_unit = unit.clone();
        let answer = wait_for_control_socket(
            &socket,
            &format!("the headless wrapper unit {unit}"),
            &format!("stop it with systemctl --user stop {unit}"),
            move || systemd_expected_pid(&pid_unit),
            CONTROL_SOCKET_BACKSTOP,
            Some((lock, directory.join(wrapper::LOCK_FILE))),
            || systemd_wrapper_exit(&unit, &directory),
        )?;
        Ok(answer["wrapper_pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
            .unwrap_or(0))
    }

    /// Whether a registered headless agent's wrapper answers, or why
    /// it doesn't count as there; `None` when the record isn't headless
    /// or won't read. Restore judges survival and its reboot holds
    /// through this, since neither question has a pane to ask about
    /// (#3328). A blocked wrapper answers with its reason rather than
    /// as alive, because a lane whose wrapper won't speak hasn't
    /// proved it survived anything.
    pub(crate) fn check_headless_wrapper(
        &self,
        agent_name: &str,
    ) -> Option<std::result::Result<Value, String>> {
        let record = self
            .load(agent_name)
            .ok()
            .filter(|record| record.is_headless())?;
        Some(
            match wrapper_state_at(&record, &self.directory(agent_name).ok()?) {
                WrapperState::Alive(answer) => Ok(answer),
                WrapperState::Blocked(reason) => Err(reason),
                WrapperState::Dead => Err(format!(
                    "no wrapper answers the control socket of {agent_name:?} and none holds \
                     its lock"
                )),
            },
        )
    }

    /// The harness pid of `agent_name` once the record pins one from
    /// `boot_id` and the wrapper names that same pid as its child.
    ///
    /// Both halves matter after a launch. The control socket serves
    /// before the first harness spawns, so the record can still pin the
    /// previous boot's harness; and a current-boot pin alone can name a
    /// harness that already exited into backoff, which no slot transfer
    /// should be asked for. The wrapper's own answer settles the second,
    /// and the boot settles the first even when a pid comes back around.
    pub(crate) fn current_boot_harness_pid(&self, agent_name: &str, boot_id: &str) -> Option<u64> {
        let record = self
            .load(agent_name)
            .ok()
            .filter(|record| record.is_headless())?;
        let identity = record
            .harness_identity
            .as_ref()
            .filter(|identity| identity.valid() && identity.boot_id == boot_id)?;
        let WrapperState::Alive(answer) =
            wrapper_state_at(&record, &self.directory(agent_name).ok()?)
        else {
            return None;
        };
        (answer["harness_pid"].as_u64() == Some(identity.pid)).then_some(identity.pid)
    }

    /// Re-prove a headless record's slot through the slot manager,
    /// without launching anything: the check `run-headless` runs before
    /// the wrapper exists, asked early so a revive plan refuses a gone
    /// or moved slot by name instead of planning a launch that dies.
    /// A slotless record asks wrkslots nothing.
    pub(super) fn prove_recorded_headless_slot(&self, record: &AgentRecord) -> Result<()> {
        let slot = self.recorded_headless_slot(record)?;
        if let Some(refusal) = masked_slot_refusal(
            &record.harness,
            slot.is_some(),
            &self.effective_masked_paths(record),
        ) {
            return Err(fail(refusal));
        }
        Ok(())
    }

    /// The harness a registered headless lane records, when the record
    /// stands and is headless: what a unit installer scopes its pinned
    /// binary to, so it never pins Claude Code into another harness's unit
    /// (#3328 review). A name with no record yet answers `None`, and
    /// the installer pins nothing rather than guessing.
    pub(crate) fn recorded_headless_harness(&self, agent_name: &str) -> Option<String> {
        self.load(agent_name)
            .ok()
            .filter(|record| record.is_headless())
            .map(|record| record.harness)
    }

    /// The command the wrapper spawns for `named`, the harness binary
    /// as the launch named it (#3328 review).
    ///
    /// An override names the harness, never the whole command: a Muse
    /// lane on the exec transport carries the named binary as its
    /// relay's `--muse-bin`, because replacing the command wholesale
    /// dropped the relay and ran the binary under an adapter speaking
    /// the relay's protocol. Inside a namespace the binary takes its
    /// runtime form in either shape, and the relay disables the
    /// runtime's own sandbox for each exec it starts.
    pub(super) fn headless_harness_command(
        &self,
        record: &AgentRecord,
        named: &str,
        in_namespace: bool,
    ) -> Result<Vec<String>> {
        let harness_bin = if in_namespace {
            // Muse's launcher dies setting its effective UID to root
            // in a namespace with no inner root (#2163, as in a slot
            // box): run its runtime directly; the box is the sandbox.
            self.namespace_harness_binary(&record.harness, named)?
        } else {
            named.to_owned()
        };
        // The transport is Muse's alone, judged with the harness: a
        // record of another harness that somehow carries one must not
        // run Muse's relay under its own adapter.
        let recorded_transport = (record.harness == "muse")
            .then(|| {
                record
                    .extra
                    .get("headless")
                    .and_then(|spec| spec["transport"].as_str())
                    .and_then(hl::muse::Transport::parse)
            })
            .flatten();
        let relay = if record.harness == "codex" {
            // Every Codex turn is its own exec, so the relay is always
            // the wrapper's harness and the named binary rides as its
            // --codex-bin. Boxed, the relay is the slot owner and each
            // exec inherits the box.
            Some(("headless-codex-exec-relay", "--codex-bin"))
        } else if recorded_transport == Some(hl::muse::Transport::Exec) {
            Some(("headless-muse-exec-relay", "--muse-bin"))
        } else {
            None
        };
        let Some((relay, binary_flag)) = relay else {
            return Ok(vec![harness_bin]);
        };
        let executable = std::env::current_exe()
            .map_err(|error| fail(format!("locate this agentctl: {error}")))?;
        let mut command = vec![
            executable.display().to_string(),
            relay.to_owned(),
            binary_flag.to_owned(),
            harness_bin,
        ];
        if in_namespace && record.harness == "muse" {
            command.push("--disable-sandbox".to_owned());
        }
        Ok(command)
    }

    /// Relaunch the wrapper the way it was launched (turnover/takeover): under
    /// its systemd unit when one is installed for the agent, otherwise the
    /// detached launch its start used. Existing unit-run agents therefore
    /// keep their supervisor untouched until a deliberate turnover (#1879).
    ///
    /// The caller hands over the lifecycle lock it judged the lane
    /// under, and this launch is always a relaunch, so a proved unit
    /// keeps its environment and harness pin. A test's pretended launch
    /// needs no barrier of its own: it takes no `headless.lock`, pins a
    /// harness through `save`, which locks nothing, and serves the
    /// socket before it returns, so the lock simply goes back with the
    /// answer.
    pub(super) fn launch_wrapper(&self, agent_name: &str, lock: LifecycleLock) -> Result<u32> {
        // An explicit (re)launch supersedes a recorded stop (#2695). A
        // revive wants exactly that: the operator, or restore acting
        // for a lane that was running at shutdown, asked for this lane
        // back, and a stop recorded while no wrapper listened must not
        // make the relaunched wrapper exit at once.
        hcontrol::clear_stop_marker(&self.directory(agent_name)?)
            .map_err(|error| fail(format!("{agent_name}: clear the recorded stop: {error}")))?;
        #[cfg(test)]
        if let Some(launched) = self.fake_launch_wrapper(agent_name) {
            return launched;
        }
        let unit_installed = systemd_user_dir()
            .map(|dir| {
                dir.join(format!("agentctl-headless-{agent_name}.service"))
                    .exists()
            })
            .unwrap_or(false);
        if unit_installed && systemd_user_available() {
            self.launch_wrapper_systemd(agent_name, crate::units::LaunchOrigin::Relaunch, lock)
        } else {
            self.launch_wrapper_detached(agent_name, lock)
        }
    }

    /// Wait for the wrapper of a unit restarted directly (turnover and
    /// handback) to open its control socket (#2742): a restart that
    /// reports success before the wrapper can be spoken to is no start.
    /// `lock` is the caller's lifecycle lock, given back once the
    /// wrapper holds `headless.lock`, as every other launch does it.
    fn wait_for_unit_wrapper(
        &self,
        agent_name: &str,
        unit: &str,
        lock: LifecycleLock,
    ) -> Result<()> {
        let directory = self.directory(agent_name)?;
        let socket = hcontrol::socket_path(&directory);
        let owned = unit.to_owned();
        wait_for_control_socket(
            &socket,
            &format!("the headless wrapper unit {unit}"),
            &format!("stop it with systemctl --user stop {unit}"),
            move || systemd_expected_pid(&owned),
            CONTROL_SOCKET_BACKSTOP,
            Some((lock, directory.join(wrapper::LOCK_FILE))),
            || systemd_wrapper_exit(unit, &directory),
        )?;
        Ok(())
    }

    /// Start `agentctl run-headless NAME` in its own session, logging to the agent directory.
    /// Only behind the explicit detached flag (#1879 D).
    fn launch_wrapper_detached(&self, agent_name: &str, lock: LifecycleLock) -> Result<u32> {
        // Every detached path meets this one guard (#3328 review): an
        // explicit --detached start, which also refuses earlier so no
        // record stands, and the unitless relaunch a revive, turnover
        // or handback falls back to.
        let record = self.load(agent_name)?;
        if let Some(refusal) = mount_view_slot_refusal(
            agent_name,
            record.slot.as_deref(),
            crate::relay::box_kind(),
            SlotLaunchForm::Detached,
        ) {
            return Err(fail(refusal));
        }
        let executable = std::env::current_exe()
            .map_err(|error| fail(format!("locate this agentctl: {error}")))?;
        let log_path = self.directory(agent_name)?.join("headless.log");
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log_path)
            .map_err(|error| fail(format!("open {}: {error}", log_path.display())))?;
        let log_err = log.try_clone().map_err(|error| fail(error.to_string()))?;
        let mut command = std::process::Command::new(executable);
        command
            .arg("--registry")
            .arg(&self.registry)
            .args(["run-headless", agent_name])
            .stdin(std::process::Stdio::null())
            .stdout(log)
            .stderr(log_err);
        if record.slot.as_deref().is_some_and(|slot| !slot.is_empty()) {
            // The caller may sit in a cgroup box or carry a stale
            // identity; either way it isn't this lane's, and a stale
            // WRKSLOTS_BOX would make wrkslots refuse the wrapper's
            // first userns spawn (#3328 review). A slotless wrapper
            // keeps the environment it was launched in, as before.
            scrub_box_identity(&mut command);
        }
        // SAFETY: setsid is async-signal-safe and touches no memory of this process.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, || {
                libc::setsid();
                Ok(())
            });
        }
        let directory = self.directory(agent_name)?;
        let socket = hcontrol::socket_path(&directory);
        let mut child = command
            .spawn()
            .map_err(|error| fail(format!("start the headless wrapper: {error}")))?;
        let pid = child.id();
        let waited = wait_for_control_socket(
            &socket,
            &format!(
                "the headless wrapper (pid {pid}, log {})",
                log_path.display()
            ),
            &format!("kill {pid}, then agentctl stop {agent_name} and start it again"),
            move || Some(pid),
            CONTROL_SOCKET_BACKSTOP,
            Some((lock, directory.join(wrapper::LOCK_FILE))),
            || wrapper_exit(&mut child, pid, &log_path),
        );
        // The wrapper runs on its own; reap it in the background if it exits while we live.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        waited?;
        Ok(pid)
    }

    /// Run the wrapper for a headless agent in the foreground until it stops.
    pub fn run_headless(
        &self,
        agent_name: &str,
        claude_bin: Option<&Path>,
        tool_preview_lines: Option<usize>,
        approvals: Option<HeadlessApprovals>,
        terminate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<i32> {
        self.run_headless_with_effort(
            agent_name,
            claude_bin,
            None,
            None,
            tool_preview_lines,
            approvals,
            terminate,
        )
    }

    /// CLI entry for `run-headless` (#1216, owner reply 321): refuses when neither
    /// `--effort` nor the agent record declares an effort, so a wrapper never runs
    /// at a harness or machine default.
    #[allow(clippy::too_many_arguments)]
    pub fn run_headless_declared(
        &self,
        agent_name: &str,
        claude_bin: Option<&Path>,
        effort: Option<&str>,
        masked_override: Option<Vec<String>>,
        tool_preview_lines: Option<usize>,
        approvals: Option<HeadlessApprovals>,
        terminate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<i32> {
        let declared = self.load(agent_name)?;
        if effort.is_none() && declared.reasoning_effort.is_none() {
            let levels = crate::profiles::effort_levels(&declared.harness)
                .map(|levels| levels.join(", "))
                .unwrap_or_default();
            return Err(fail(format!(
                "no reasoning effort declared for headless agent {agent_name:?}: record one with agentctl set-effort {agent_name} LEVEL or pass --effort LEVEL (accepted levels: {levels})"
            )));
        }
        self.run_headless_with_effort(
            agent_name,
            claude_bin,
            effort,
            masked_override,
            tool_preview_lines,
            approvals,
            terminate,
        )
    }

    /// `run_headless` with an optional effort override (#1216): a given level is
    /// validated, recorded on the agent record, and applied to this launch; without
    /// one, the recorded effort (from start or set-effort) is applied.
    #[allow(clippy::too_many_arguments)]
    pub fn run_headless_with_effort(
        &self,
        agent_name: &str,
        claude_bin: Option<&Path>,
        effort: Option<&str>,
        masked_override: Option<Vec<String>>,
        tool_preview_lines: Option<usize>,
        approvals: Option<HeadlessApprovals>,
        terminate: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<i32> {
        self.run_headless_from_box(
            agent_name,
            claude_bin,
            effort,
            masked_override,
            tool_preview_lines,
            approvals,
            terminate,
            crate::relay::box_kind(),
        )
    }

    /// [`Self::run_headless_with_effort`] with the caller's box named,
    /// so a test can stand this process in a mount view without
    /// entering one (#3328 review).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_headless_from_box(
        &self,
        agent_name: &str,
        claude_bin: Option<&Path>,
        effort: Option<&str>,
        masked_override: Option<Vec<String>>,
        tool_preview_lines: Option<usize>,
        approvals: Option<HeadlessApprovals>,
        terminate: std::sync::Arc<std::sync::atomic::AtomicBool>,
        caller_box: Option<crate::relay::BoxKind>,
    ) -> Result<i32> {
        let mut record = self.load(agent_name)?;
        // Before anything is written or asked (#3328 review): a wrapper
        // run by hand inside a mount view keeps that view, so a cgroup
        // lane would run with every slot writable while a userns one
        // only fails later, inside wrkslots. The refusal therefore
        // comes ahead of the effort and mask saves below and ahead of
        // the slot proof, and it leaves the record exactly as it stood.
        // Only a running slotted headless lane meets it; the checks
        // below still name every other record in their own words.
        if record.is_headless() && record.lifecycle == "running" {
            if let Some(refusal) = mount_view_slot_refusal(
                agent_name,
                record.slot.as_deref(),
                caller_box,
                SlotLaunchForm::Direct,
            ) {
                return Err(fail(refusal));
            }
        }
        // The launch's own record updates, judged whole and saved
        // once. A slotted lane started before the slot schema takes
        // its stamp now, before the harness spawns (#3328 review):
        // waiting for some later save would leave a window in which
        // an older binary still reads this lane as one it can run
        // unboxed, and a wrapper that runs for days may not save the
        // record again for as long.
        //
        // The save skips a pinned lane instead of exiting on it. A
        // preserved unit tail can carry an `--effort` from before a
        // switch journalled this very relaunch, and the guarded save
        // made the wrapper die on the pin of the operation that asked
        // for it. This process can't take the lifecycle lock to bind
        // the check either, since its launcher holds that lock until
        // `headless.lock` stands. The values below still govern this
        // launch from memory, the stamp included, and the write stays
        // owed: the journal owner's own save stamps the record, and
        // a later unpinned launch repeats the update from its tail.
        let mut updated = false;
        if headless_spec_needs_stamp(&record) {
            stamp_headless_spec(&mut record);
            updated = true;
        }
        if let Some(effort) = effort {
            crate::profiles::validate_effort(&record.harness, effort)?;
            if record.reasoning_effort.as_deref() != Some(effort) {
                record.reasoning_effort = Some(effort.to_owned());
                updated = true;
            }
        }
        if let Some(masked) = masked_override {
            let masked =
                crate::masked::validate_masked_paths(&masked, "masked paths").map_err(fail)?;
            if record.masked_paths_override.as_deref() != Some(masked.as_slice()) {
                record.masked_paths_override = Some(masked);
                updated = true;
            }
        }
        if updated {
            if let Some(reason) = self.save_skipping_pinned(&record)? {
                eprintln!(
                    "agentctl run-headless: {agent_name}: the launch's record update was \
                     skipped and stays owed, because {reason}; this launch runs with the \
                     values it was given"
                );
            }
        }
        if !record.is_headless() {
            return Err(fail(format!(
                "agent {agent_name:?} is not a headless agent (adapter {:?})",
                record.adapter
            )));
        }
        if let Some(refusal) = headless_refusal(&record.harness) {
            return Err(fail(refusal));
        }
        if record.lifecycle != "running" {
            return Err(fail(format!(
                "headless agent {agent_name:?} is {}; nothing to run",
                record.lifecycle
            )));
        }
        {
            let root = self.configuration_root_for_record(&record, true)?;
            let (registry_required, selected, profiles) =
                crate::profiles::required_env_at(&root, record.profile.as_deref())?;
            crate::profiles::check_required_env(
                &record.harness,
                &crate::profiles::effective_environment(&[]),
                &registry_required,
                selected.as_ref(),
                &profiles,
            )?;
        }
        if let Some(marker) = takeover_marker(&record) {
            // Exit 0, so a supervisor that restarts on failure does not loop.
            eprintln!(
                "agentctl run-headless: {agent_name} is taken over by an interactive session (tab {}); run `agentctl handback {agent_name}` to resume it headless",
                marker["tab"].as_str().unwrap_or("?")
            );
            return Ok(0);
        }
        // Profile environment never reaches a headless harness (#3328
        // review), on any lane and not only a slotted one. The CLI
        // refuses it at start and the loader refuses it on a profile
        // that declares itself headless, but `--mode headless`
        // legitimately starts an interactive profile and a profile can
        // gain entries after the lane started, so neither guard covers
        // a relaunch. The wrapper would set those entries on the whole
        // child it spawns, which for a slotted lane is the slot manager
        // standing outside the box: `LD_PRELOAD` there isn't the lane's
        // environment at all. A profile that can't be read isn't judged
        // here, because the argument rendering below refuses a named
        // profile it can't read in its own words. The Muse ultra gate
        // agentctl synthesizes isn't profile environment and stays.
        let launch_profile = self.profile_for_record(&record);
        if let Some(profile) = launch_profile
            .as_ref()
            .filter(|profile| !profile.environment.is_empty())
        {
            let names: Vec<&str> = profile
                .environment
                .iter()
                .filter_map(|entry| entry.split_once('=').map(|(name, _)| name))
                .collect();
            return Err(fail(format!(
                "launch profile {:?} carries environment entries ({}), which don't apply to \
                 headless agent {agent_name:?}; refusing to run its wrapper with them, since \
                 the wrapper would set them on the whole child it spawns, slot manager \
                 included. Drop the entries from the profile, or start the lane from a \
                 headless profile that passes harness options with --harness-arg",
                profile.name,
                names.join(", ")
            )));
        }
        let session = record.headless_session()?;
        // #3328: re-prove the recorded slot through the slot manager
        // before the wrapper exists, so a gone, moved or unmounted slot
        // refuses this launch by name instead of starting a harness in a
        // bare mount point — at boot especially, where the unit has no
        // ordering against restore.
        let slot = self.recorded_headless_slot(&record)?;
        let masked = self.effective_masked_paths(&record);
        if let Some(refusal) = masked_slot_refusal(&record.harness, slot.is_some(), &masked) {
            return Err(fail(refusal));
        }
        // A userns slot box and a mask namespace withhold the same
        // launcher step, so either one wants Muse's runtime form.
        let in_namespace =
            slot.as_ref().is_some_and(|slot| slot.isolation == "userns") || !masked.is_empty();
        let directory = self.directory(agent_name)?;
        let mut config =
            wrapper::WrapperConfig::new(agent_name, &directory, Path::new(&record.cwd), &session);
        let mut named = config.command[0].clone();
        if let Some(adapter) = hl::adapter::adapter_for(&record.harness) {
            named = adapter.default_binary().to_owned();
            config.tool_preview_lines = adapter.preview_lines();
            config.config_directory = adapter.config_directory();
            config.adapter = adapter;
        }
        // A Muse recorded on the exec transport runs the per-turn relay
        // (selected at start, never switched at runtime): the wrapper's
        // harness process is this binary's internal relay, which drives
        // one `muse exec --json` per prompt behind the same adapter.
        let recorded_transport = (record.harness == "muse")
            .then(|| {
                record
                    .extra
                    .get("headless")
                    .and_then(|spec| spec["transport"].as_str())
                    .and_then(hl::muse::Transport::parse)
            })
            .flatten();
        if record.harness == "codex" {
            // Whether the recorded session is a thread or only the
            // placeholder a fresh lane starts with (#1233).
            config.adapter = std::sync::Arc::new(hl::codex::CodexHarness::new(
                record.headless_session_pending(),
            ));
        }
        if let Some(deadline) = config.adapter.ack_deadline() {
            config.ack_deadline = deadline;
        }
        if recorded_transport == Some(hl::muse::Transport::Exec) {
            let relay = hl::muse::MuseHarness::exec();
            named = relay.default_binary().to_owned();
            config.tool_preview_lines = relay.preview_lines();
            config.config_directory = relay.config_directory();
            config.adapter = std::sync::Arc::new(relay);
        }
        if let Some(bin) = claude_bin {
            // Spawn the launcher as given (#1221 follow-up): canonicalising
            // a symlink to the launcher script is fine, but never resolve
            // past it, so its environment setup runs. The wrapper pins the
            // post-exec identity after it execs the real binary. The
            // override names this lane's harness or it refuses (#3328
            // review), and it joins the command the transport needs
            // rather than replacing it.
            let launcher = claude::canonical_launcher_path(bin).map_err(fail)?;
            if let Some(refusal) = harness_binary_refusal(&record.harness, bin, &launcher) {
                return Err(fail(refusal));
            }
            named = launcher.display().to_string();
        }
        config.command = self.headless_harness_command(&record, &named, in_namespace)?;
        config.arguments =
            self.rendered_launch_arguments(&record, declared_arguments(&record), agent_name)?;

        // Masked paths (#2163): wrap the harness command so the wrapper's
        // harness, its MCP children and every restart spawn inside the
        // mask namespace with the real uid/gid. An empty list leaves the
        // command exactly as before.
        record.masked_paths = masked.clone();
        if !masked.is_empty() {
            // #3036: the record keeps the declared spellings; a missing,
            // file or root mask refuses by name before a wrapper spawns.
            let prepared = crate::masked::prepare_masked_paths(&masked).map_err(fail)?;
            config.command = crate::masked::wrap_command(&prepared, config.command);
        }
        // #3328 headless-slot-box: the slot box goes outside the mask, as
        // it does in a pane, and it wraps only the harness command. The
        // wrapper itself stays out here with the queue, the control
        // socket and the event log, which a slot box binds read-only.
        // `wrkslots run` execs, so the harness keeps the pid and process
        // group the wrapper spawns and speaks its protocol over the same
        // pipes; every restart, relaunch and console override respawns
        // this command and lands in the same slot.
        if let Some(slot) = &slot {
            config.command = self.boxed_headless_command(&record, slot, config.command)?;
        }
        // A wrapper run by hand wasn't spawned by anyone who could
        // scrub it, so its own spawn drops the caller's box identity
        // beside the profile's list (#3328 review).
        config.unset_env = boxed_unset_env(self.profile_unset_env(&record), slot.is_some());
        // #1822 (coordb): a wrapper (re)launch — run-headless, restart,
        // revive — refuses when the recorded harness args lack the bypass.
        if matches!(record.harness.as_str(), "claude" | "codex" | "agy") {
            crate::profiles::require_permission_bypass(
                &format!("agent {agent_name:?} launch"),
                &record.harness,
                &config.arguments,
            )?;
        }
        // What agentctl itself synthesizes for the profile it already
        // read at the record's root: the Muse ultra gate (#1216), and
        // nothing the profile declares, which the refusal above has
        // already turned away. A record that names no profile carries
        // none, as its first launch did.
        if let Some(profile) = &launch_profile {
            config.environment = Self::relaunch_environment(&record, profile);
        }
        // Transcript lookups must follow the environment the harness is
        // actually launched with (#2668 review): the profile launch_env /
        // unset_env set above can move the harness config directory from
        // where this process would look.
        config.config_directory = config
            .adapter
            .config_directory_in(&config.environment, &config.unset_env);
        if let Some(lines) = tool_preview_lines {
            config.tool_preview_lines = lines;
        }
        // #2421 agentctl-asks-never-block: how long a permission prompt
        // waits for a person comes from the agent's permission policy
        // (profile, then registry default, then 0 = deny at once) unless
        // the command line names one. A profile file that cannot be read
        // leaves the built-in default: an agent is never left waiting
        // because its configuration is broken.
        let policy = self
            .configuration_root_for_record(&record, true)
            .and_then(|root| {
                crate::profiles::permission_policy_at(&root, record.profile.as_deref())
            })
        .unwrap_or_else(|error| {
            eprintln!(
                "agentctl: agent {agent_name:?}: permission policy unreadable ({error}); prompts are denied at once"
            );
            crate::profiles::PermissionPolicy::default()
        });
        config.approval_timeout = Duration::from_secs(policy.approval_timeout_s);
        let mut approval_source = policy.source.clone();
        if approvals
            .as_ref()
            .is_some_and(|approvals| approvals.timeout.is_some())
        {
            approval_source = "--approval-timeout".to_owned();
        }
        if let Some(approvals) = approvals {
            config.approvals = approvals.enabled;
            if let Some(timeout) = approvals.timeout {
                config.approval_timeout = timeout;
            }
            config.approval_cgroup_check = approvals.cgroup_check;
        }
        if record.harness == "pi" {
            // Pi asks nothing before tool calls, and the adapter
            // cancels extension dialogs at once (#3128
            // agentctl-pi-headless). Approvals stay off however the
            // profile or command line spelled them, because the
            // default unit passes no --no-approvals and must still run.
            config.approvals = false;
            config.approval_timeout = Duration::ZERO;
        }
        if record.harness == "codex" {
            // Approvals-on refuses by name (#1233), where Pi's are coerced
            // off: Codex in a pane really does prompt, so a timeout here
            // is an operator asking for something exec can't give them.
            // A zero timeout asks nobody and runs, with approvals off.
            if config.approvals {
                if let Some(refusal) =
                    codex_approvals_refusal(config.approval_timeout.as_secs(), &approval_source)
                {
                    return Err(fail(refusal));
                }
            }
            config.approvals = false;
            config.approval_timeout = Duration::ZERO;
        }
        // #3328: each spawned harness binds as its slot's owner on a
        // thread of its own, so a slow registry lock never stalls the
        // queue this wrapper drains.
        let (slot_bind_tx, slot_bind_rx) = if slot.is_some() {
            let (tx, rx) = std::sync::mpsc::channel::<u32>();
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let hooks = RecordIdentity {
            manager: self,
            name: agent_name.to_owned(),
            token: record.token.clone(),
            slot_binds: slot_bind_tx,
            slot_bind_sent: Mutex::new(None),
        };
        // #1973: the wrapper ensures its own console tab, so every path that starts
        // or restarts it (the systemd unit's ExecStart/Restart, restore, revive,
        // turnover, handback) gets the tab with no separate step to remember. The
        // thread retries while the wrapper lives: Herdr not being up yet never
        // blocks the agent, and the tab appears when Herdr does. It stands down
        // while the agent is taken over (the interactive session owns the tab).
        let viewer_stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let expected_token = record.token.clone();
        let result = std::thread::scope(|scope| {
            if let (Some(slot), Some(binds)) = (&slot, slot_bind_rx) {
                let bind_stop = viewer_stop.clone();
                let bind_token = expected_token.clone();
                scope.spawn(move || {
                    // Short slices, so a stopping wrapper is never held
                    // up by a bind still waiting for its box.
                    loop {
                        if bind_stop.load(std::sync::atomic::Ordering::Relaxed) {
                            break;
                        }
                        match binds.recv_timeout(Duration::from_millis(200)) {
                            Ok(pid) => {
                                self.bind_headless_slot_owner(
                                    agent_name,
                                    &bind_token,
                                    slot,
                                    pid,
                                    &bind_stop,
                                );
                            }
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                });
            }
            let viewer_stop_thread = viewer_stop.clone();
            let terminate_thread = terminate.clone();
            scope.spawn(move || {
                let stopped = |stop: &std::sync::Arc<std::sync::atomic::AtomicBool>| {
                    stop.load(std::sync::atomic::Ordering::Relaxed)
                        || terminate_thread.load(std::sync::atomic::Ordering::Relaxed)
                };
                // Short slices, so a stopping wrapper is never held up; the first
                // wait also lets `wrapper::run` claim the wrapper lock first.
                let wait_slices =
                    |total: Duration, stop: &std::sync::Arc<std::sync::atomic::AtomicBool>| {
                        let mut waited = Duration::ZERO;
                        while waited < total && !stopped(stop) {
                            std::thread::sleep(Duration::from_millis(200));
                            waited += Duration::from_millis(200);
                        }
                    };
                wait_slices(Duration::from_secs(1), &viewer_stop_thread);
                let mut last_outcome: Option<String> = None;
                let mut delay = VIEWER_ENSURE_INTERVAL;
                let mut stable_tab: Option<String> = None;
                loop {
                    if stopped(&viewer_stop_thread) {
                        break;
                    }
                    // Only this record generation, still headless and running, and
                    // not taken over, gets a console tab from the wrapper.
                    let ours = self.load(agent_name).is_ok_and(|record| {
                        record.token == expected_token
                            && record.is_headless()
                            && record.lifecycle == "running"
                            && takeover_marker(&record).is_none()
                    });
                    if ours {
                        let outcome = match self.ensure_headless_console_tab_automatic(agent_name) {
                            Ok(None) => {
                                // Nothing configured a workspace (#3402).
                                // Keep the ordinary interval rather than
                                // backing off, so a coordinator designated
                                // later gets its tab promptly.
                                delay = VIEWER_ENSURE_INTERVAL;
                                "no console workspace is known".to_owned()
                            }
                            Ok(Some(tab)) => {
                                // A different tab than last tick means churn (the
                                // console keeps dying): back off like a failure.
                                if stable_tab.as_deref() == Some(tab.as_str()) {
                                    delay = VIEWER_ENSURE_INTERVAL;
                                } else {
                                    stable_tab = Some(tab.clone());
                                    delay = (delay * 2).min(VIEWER_ENSURE_MAX_INTERVAL);
                                }
                                format!("console tab {tab}")
                            }
                            Err(error) => {
                                delay = (delay * 2).min(VIEWER_ENSURE_MAX_INTERVAL);
                                format!("no console tab yet: {error}")
                            }
                        };
                        if last_outcome.as_deref() != Some(outcome.as_str()) {
                            eprintln!("agentctl run-headless: {agent_name}: {outcome}");
                            last_outcome = Some(outcome);
                        }
                    }
                    wait_slices(delay, &viewer_stop_thread);
                }
            });
            let result = wrapper::run(config, terminate, &hooks);
            viewer_stop.store(true, std::sync::atomic::Ordering::Relaxed);
            // The queue is no longer this process's: the lock dropped
            // inside `wrapper::run`, and only a bind already asked of
            // wrkslots can keep the scope's join waiting. A restart's
            // SIGTERM ends that lingering process at once instead of
            // spending the unit's stop timeout on a flag nobody reads.
            restore_default_signals(&[libc::SIGTERM, libc::SIGINT]);
            result
        });
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_headless(
        &self,
        queue_root: &Path,
        text: &str,
        message_id: Option<&str>,
        priority: &str,
        deliver: &str,
        not_after: Option<u64>,
        raw: bool,
        supersede_key: Option<&str>,
        kind: SendKind,
    ) -> Result<agent_queue::queue::Enqueued> {
        self.enqueue_headless_stamped(
            queue_root,
            text,
            message_id,
            priority,
            deliver,
            not_after,
            raw,
            supersede_key,
            kind,
            &HeadlessStamps::default(),
            true,
        )
    }

    /// [`Self::enqueue_headless`] with agentctl's own stamps.
    /// `serialize` is false only when the caller already holds the
    /// delivery lock across a pair of writes, since the lock isn't
    /// re-entrant. The kind is the caller's to name on this path
    /// too, since a pair's two items aren't the same prompt and
    /// neither may inherit the other's answer.
    #[allow(clippy::too_many_arguments)]
    fn enqueue_headless_stamped(
        &self,
        queue_root: &Path,
        text: &str,
        message_id: Option<&str>,
        priority: &str,
        deliver: &str,
        not_after: Option<u64>,
        raw: bool,
        supersede_key: Option<&str>,
        kind: SendKind,
        stamps: &HeadlessStamps<'_>,
        serialize: bool,
    ) -> Result<agent_queue::queue::Enqueued> {
        let from = match stamps.sender.filter(|sender| !sender.contains(':')) {
            Some(sender) => sender.to_owned(),
            None if stamps.no_derived_sender => "agentctl".to_owned(),
            None => headless_sender()?,
        };
        // A text the wrapper could never hand over is refused here, so the sender learns it
        // (#2804); a headless harness reads its input from a pipe, so no size limit applies.
        if let Some(refusal) = crate::agent::enqueue_refusal(text, raw, None) {
            return Err(fail(refusal));
        }
        if let Some(key) = supersede_key {
            agent_queue::queue::validate_supersede_key(key)?;
        }
        if stamps.delivery_order.is_some()
            && (not_after.is_some() || supersede_key.is_some() || raw)
        {
            return Err(fail(
                "a delivery_order item stays in inbox/: it cannot also carry not_after, \
                 a supersede key or raw provenance",
            ));
        }
        Ok(agent_queue::queue::enqueue_into_outcome(
            queue_root,
            if stamps.delivery_order.is_some() {
                agent_queue::queue::Lane::Inbox
            } else {
                agent_queue::queue::Lane::InboxV2
            },
            message_id,
            serialize,
            &agent_queue::fsio::Blocking,
            |identifier| {
                // A raw item is the one shared definition (`agent::enqueued_item`, #1223
                // bridge-raw-headless): marked `raw`, text exactly as given, no
                // deferred-time opening. The headless routing fields ride along.
                if raw {
                    let mut item = crate::agent::enqueued_item(identifier, text, true);
                    item["from"] = json!(from);
                    item["priority"] = json!(priority);
                    item["deliver"] = json!(deliver);
                    item["not_after"] = json!(not_after);
                    if let Some(key) = supersede_key {
                        item[agent_queue::queue::SUPERSEDE_KEY] = json!(key);
                    }
                    stamp_owner_agent(&mut item, &from);
                    agent_queue::schema::stamp_send_kind(&mut item, kind);
                    return item;
                }
                // A chat request prompt names its message's create time, as for a pane queue:
                // open it with the delay as of queuing, so the stored text stays printable.
                let mut item = json!({
                    "id": identifier,
                    "text": text,
                    "queued_at": agent_queue::queue::unix_seconds(),
                    "delivery_attempts": 0,
                    "from": from,
                    "priority": priority,
                    "deliver": deliver,
                    "not_after": not_after,
                });
                if let Some(key) = supersede_key {
                    item[agent_queue::queue::SUPERSEDE_KEY] = json!(key);
                }
                if let Some(order) = stamps.delivery_order {
                    item[agent_queue::queue::DELIVERY_ORDER] =
                        serde_json::to_value(order).expect("a delivery order serializes");
                }
                if let Some(queued) =
                    crate::prompt_time::queue_deferred(text, crate::prompt_time::now_millis())
                {
                    item["text"] = json!(queued.text);
                    item["sent_at"] = json!(queued.sent_at);
                    item["opening"] = json!(queued.opening);
                }
                // Stored under the text rule once the send-time field is resolved (#2804).
                crate::agent::store_shown(&mut item, identifier);
                stamp_owner_agent(&mut item, &from);
                agent_queue::schema::stamp_send_kind(&mut item, kind);
                item
            },
        )?)
    }

    /// Ask the running wrapper of `agent_name` to act: `wake`, `status`, `interrupt` or `stop`.
    pub fn headless_control(&self, agent_name: &str, op: &str) -> Result<Value> {
        let record = self.load(agent_name)?;
        if !record.is_headless() {
            return Err(fail(format!(
                "{op} applies to headless agents; {agent_name:?} has adapter {:?}",
                record.adapter
            )));
        }
        let directory = self.directory(agent_name)?;
        let socket = hcontrol::socket_path(&directory);
        if op == "stop" {
            // No CLI verb routes a bare stop here today (`agentctl stop` retires
            // through retire_headless, which shares ask_stop); this branch keeps the
            // API's bare control stop on the same rules.
            // #2695: a stop is never lost or read as refused because the wrapper was
            // between generations or busy in exit handling. Answered stops return as
            // before; with no wrapper listening the stop is recorded durably and the
            // caller gets a definite answer; an unanswered stop is retried, and only
            // the final silence is an error, named as such.
            return match ask_stop(&socket, STOP_ASK_ATTEMPT, Instant::now() + STOP_ASK_WAIT) {
                StopAsk::Answered(answer) if answer["ok"] == true => {
                    Ok(json!({"name": agent_name, "op": op, "answer": answer}))
                }
                StopAsk::Answered(answer) => Err(fail(format!(
                    "{agent_name}: the wrapper refused stop: {}",
                    answer["error"].as_str().unwrap_or("no reason given")
                ))),
                StopAsk::NotRunning(detail) => {
                    hcontrol::write_stop_marker(&directory, "stop-request").map_err(|error| {
                        fail(format!("{agent_name}: record the stop: {error}"))
                    })?;
                    Ok(json!({
                        "name": agent_name,
                        "op": op,
                        "answer": {"ok": true, "stopping": true, "recorded": true},
                        "note": format!(
                            "the wrapper is not running ({detail}); the stop is recorded and the next wrapper start will honor it without launching the harness; an explicit start clears it"
                        ),
                    }))
                }
                StopAsk::Unreachable(detail) => Err(fail(format!(
                    "{agent_name}: the wrapper did not answer a stop within {} s ({detail}); it may still be stopping — check agentctl status {agent_name}",
                    STOP_ASK_WAIT.as_secs()
                ))),
            };
        }
        let answer = hcontrol::request(&socket, &json!({"op": op}), CONTROL_TIMEOUT)
            .map_err(|error| fail(format!("{agent_name}: {error}")))?;
        if answer["ok"] != true {
            return Err(fail(control_error(agent_name, op, &answer)));
        }
        Ok(json!({"name": agent_name, "op": op, "answer": answer}))
    }

    /// The turn a self-heal step may act on (#3473
    /// agentctl-stuck-turn-selfheal), rechecked now rather than trusted
    /// from a pass that looked minutes ago: the same record generation,
    /// the same turn still open at the same progress, the same tool
    /// counters freshly sampled, and the same declared progress metric.
    /// Work that resumed during route discovery or note queueing is
    /// progress, and the step refuses by name.
    pub(crate) fn self_heal_recheck(&self, agent_name: &str, proof: &Value) -> Result<PathBuf> {
        let record = self.load(agent_name)?;
        if !record.is_headless() {
            return Err(fail(format!(
                "self-healing applies to headless agents; {agent_name:?} has adapter {:?}",
                record.adapter
            )));
        }
        if let Some(token) = proof["record_token"].as_str() {
            Self::check_stop_token(
                agent_name,
                &record,
                &StopOptions {
                    expected_token: Some(token.to_owned()),
                    keep_slot: true,
                    ..StopOptions::default()
                },
            )
            .map_err(|error| fail(format!("self-heal-moved: {error}")))?;
        }
        let directory = self.directory(agent_name)?;
        let view = crate::headless::watch::read(&events::directory(&directory))
            .map_err(|error| fail(format!("{agent_name}: read the event log: {error}")))?;
        if view.busy_since.is_none()
            || Some(view.turn) != proof["turn"].as_u64()
            || Some(view.last_progress_seq) != proof["progress_seq"].as_u64()
            || view.pending_approval.is_some_and(|(id, ..)| {
                !view
                    .unresolved_decisions
                    .iter()
                    .any(|(open, ..)| *open == id)
            })
        {
            return Err(fail(format!(
                "self-heal-moved: {agent_name}: the turn moved since the watcher judged                  it (turn {}, progress {}, open {}); nothing was touched",
                view.turn,
                view.last_progress_seq,
                view.busy_since.is_some()
            )));
        }
        let row = self.watch_status(agent_name, &mut FleetCache::new());
        let work = crate::agent_watch::work_for_row(&row, &crate::work_state::PassProc::default())
            .ok_or_else(|| {
                fail(format!(
                    "self-heal-unknown: {agent_name}: its harness processes can't be sampled, \
                 so stillness can't be re-proved"
                ))
            })?;
        if work.scope_unverified || work.cgroup_unreadable || !work.scoped_live.is_empty() {
            return Err(fail(format!(
                "self-heal-unknown: {agent_name}: work stands in a scope the watcher can't name"
            )));
        }
        let counters: std::collections::BTreeMap<String, (u64, u64)> = work
            .items
            .iter()
            .map(|item| (item.key.clone(), (item.cpu_ticks, item.io_bytes)))
            .collect();
        let expected: std::collections::BTreeMap<String, (u64, u64)> =
            serde_json::from_value(proof["counters"].clone()).unwrap_or_default();
        let progress = match crate::progress_metric::load(&self.registry, agent_name) {
            Ok(Some(declaration)) => {
                let cwd = row["cwd"]
                    .as_str()
                    .map_or_else(|| self.registry.clone(), PathBuf::from);
                let reading = crate::progress_metric::read(&declaration, &cwd);
                if reading.error.is_some() {
                    return Err(fail(format!(
                        "self-heal-unknown: {agent_name}: its progress metric can't be read"
                    )));
                }
                reading.value
            }
            Ok(None) => None,
            Err(error) => {
                return Err(fail(format!(
                    "self-heal-unknown: {agent_name}: its progress declaration can't be read: {error}"
                )));
            }
        };
        if counters != expected || progress.as_deref() != proof["progress"].as_str() {
            return Err(fail(format!(
                "self-heal-moved: {agent_name}: its tools or progress metric moved since \
                 the watcher judged it; nothing was touched"
            )));
        }
        Ok(directory)
    }

    /// Interrupt one provably stuck turn (#3473). The request names the
    /// judged turn and progress, and the wrapper refuses it atomically
    /// with its own state if either moved, so this can't land on a
    /// successor however long the request waited in its channel.
    pub fn self_heal_interrupt(&self, agent_name: &str, proof: &Value) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let directory = self.self_heal_recheck(agent_name, proof)?;
        let socket = hcontrol::socket_path(&directory);
        let answer = hcontrol::request(
            &socket,
            &json!({"op": "interrupt", "release_queue": true,
                    "expected_turn": proof["turn"],
                    "expected_progress_seq": proof["progress_seq"]}),
            CONTROL_TIMEOUT,
        )
        .map_err(|error| fail(format!("self-heal-unknown: {agent_name}: {error}")))?;
        if answer["ok"] != true {
            let class = if answer["class"] == "self-heal-moved" {
                "self-heal-moved: "
            } else {
                ""
            };
            return Err(fail(format!(
                "{class}{}",
                control_error(agent_name, "interrupt", &answer)
            )));
        }
        Ok(json!({"name": agent_name, "op": "interrupt", "answer": answer}))
    }

    /// Restart a stuck agent's wrapper (#3473), keeping its session,
    /// queue, record and slot. The ordinary stop guards run first, the
    /// wrapper itself proves the judged turn still stands before it
    /// stops, and any failure after an accepted stop is named as a
    /// relaunch owed rather than a restart that happened.
    pub fn self_heal_restart_wrapper(&self, agent_name: &str, proof: &Value) -> Result<Value> {
        let lock = self.lock(agent_name)?;
        let directory = self.self_heal_recheck(agent_name, proof)?;
        let record = self.load(agent_name)?;
        self.headless_stop_guards(
            &record,
            &StopOptions {
                expected_token: proof["record_token"].as_str().map(str::to_owned),
                keep_slot: true,
                ..StopOptions::default()
            },
        )?;
        let socket = hcontrol::socket_path(&directory);
        let answer = hcontrol::request(
            &socket,
            &json!({"op": "stop-if-turn", "expected_turn": proof["turn"],
                    "expected_progress_seq": proof["progress_seq"]}),
            CONTROL_TIMEOUT,
        )
        .map_err(|error| {
            fail(format!(
                "self-heal-unknown: {agent_name}: the wrapper didn't answer a recovery \
                 stop, which may still have applied: {error}"
            ))
        })?;
        if answer["ok"] != true {
            let class = if answer["class"] == "self-heal-moved" {
                "self-heal-moved: "
            } else {
                ""
            };
            return Err(fail(format!(
                "{class}{agent_name}: the wrapper refused to stop: {}",
                answer["error"].as_str().unwrap_or("no reason given")
            )));
        }
        self.self_heal_launch_owed(agent_name, &directory, lock)
            .map_err(|error| fail(format!("self-heal-owed: {error}")))
    }

    /// Finish a recovery restart whose wrapper already stopped (#3473):
    /// wait for its lock, prove no harness was left behind, and run the
    /// ordinary relaunch. A wrapper already running again is success,
    /// since the relaunch somebody else did is the one that was owed.
    pub fn self_heal_relaunch(&self, agent_name: &str, proof: &Value) -> Result<Value> {
        let lock = self.lock(agent_name)?;
        let directory = self.directory(agent_name)?;
        // An unknown stop may not have applied at all. A wrapper still
        // busy on the judged turn gets the same expected stop again; one
        // that moved, or started fresh, owes nothing.
        let socket = hcontrol::socket_path(&directory);
        if let Ok(answer) = hcontrol::request(&socket, &json!({"op": "status"}), CONTROL_TIMEOUT) {
            if answer["ok"] == true && answer["stopping"].is_null() {
                if answer["busy"].as_bool().is_none()
                    || answer["turn"].as_u64().is_none()
                    || answer["last_progress_seq"].as_u64().is_none()
                {
                    return Err(fail(format!(
                        "self-heal-unknown: {agent_name}: its wrapper status names no \
                         turn or progress, so it's probably an older build"
                    )));
                }
                let same = answer["busy"] == true
                    && answer["turn"] == proof["turn"]
                    && answer["last_progress_seq"] == proof["progress_seq"];
                if !same {
                    return Ok(json!({"name": agent_name, "op": "restart-wrapper",
                                     "already_running": true}));
                }
                self.self_heal_recheck(agent_name, proof)?;
                let stopped = hcontrol::request(
                    &socket,
                    &json!({"op": "stop-if-turn", "expected_turn": proof["turn"],
                            "expected_progress_seq": proof["progress_seq"]}),
                    CONTROL_TIMEOUT,
                )
                .map_err(|error| fail(format!("self-heal-unknown: {agent_name}: {error}")))?;
                if stopped["ok"] != true {
                    return Err(fail(format!(
                        "{}the wrapper refused a recovery stop: {}",
                        if stopped["class"] == "self-heal-moved" {
                            "self-heal-moved: "
                        } else {
                            ""
                        },
                        stopped["error"].as_str().unwrap_or("no reason given")
                    )));
                }
            }
        }
        self.self_heal_launch_owed(agent_name, &directory, lock)
    }

    /// Which state a judged coordinator stands in (#3473): `gone`,
    /// `stopped` (its wrapper wrote lifecycle.stopped at the judged
    /// token), `running` (the same turn at the same progress), or
    /// `moved` (anything else, an idle turn that ended on its own
    /// included).
    pub(crate) fn self_heal_state(&self, agent_name: &str, proof: &Value) -> String {
        let Ok(_lock) = self.lock(agent_name) else {
            return "unknown".to_owned();
        };
        let Ok(directory) = self.directory(agent_name) else {
            return "unknown".to_owned();
        };
        if !directory.join("agent.json").exists() {
            return "gone".to_owned();
        }
        let Ok(record) = self.load(agent_name) else {
            // A corrupt record isn't a missing one, and starting over a
            // directory that stands would make things worse.
            return "unknown".to_owned();
        };
        if proof["record_token"]
            .as_str()
            .is_some_and(|token| !token_matches(token, &record.token))
        {
            return "moved".to_owned();
        }
        let Ok(view) = crate::headless::watch::read(&events::directory(&directory)) else {
            return "unknown".to_owned();
        };
        // A killed wrapper wrote no lifecycle.stopped, so its log ends
        // busy forever. The wrapper lock is the proof it isn't running,
        // and a live orphan harness is a person's call rather than a debt.
        let wrapper_lock = match wrapper::try_lock(&directory) {
            Ok(lock) => lock,
            Err(_) => return "unknown".to_owned(),
        };
        if wrapper_lock.is_some() {
            return if wrapper::live_previous_harness(&directory).is_some() {
                "orphan".to_owned()
            } else if view.busy_since.is_some()
                || view.lifecycle.as_deref() == Some("lifecycle.stopped")
            {
                "stopped".to_owned()
            } else {
                "moved".to_owned()
            };
        }
        if view.busy_since.is_some()
            && Some(view.turn) == proof["turn"].as_u64()
            && Some(view.last_progress_seq) == proof["progress_seq"].as_u64()
        {
            "running".to_owned()
        } else {
            "moved".to_owned()
        }
    }

    /// Stop the judged wrapper for a replacement (#3473), atomically with
    /// its own state, and wait until it has gone. The record retirement
    /// that follows can't race a successor turn, because no wrapper runs.
    pub(crate) fn self_heal_stop_for_replacement(
        &self,
        agent_name: &str,
        proof: &Value,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let directory = self.self_heal_recheck(agent_name, proof)?;
        let record = self.load(agent_name)?;
        self.headless_stop_guards(
            &record,
            &StopOptions {
                expected_token: proof["record_token"].as_str().map(str::to_owned),
                keep_slot: true,
                ..StopOptions::default()
            },
        )?;
        let socket = hcontrol::socket_path(&directory);
        let answer = hcontrol::request(
            &socket,
            &json!({"op": "stop-if-turn", "expected_turn": proof["turn"],
                    "expected_progress_seq": proof["progress_seq"]}),
            CONTROL_TIMEOUT,
        )
        .map_err(|error| {
            fail(format!(
                "self-heal-unknown: {agent_name}: the recovery stop may still have applied: {error}"
            ))
        })?;
        if answer["ok"] != true {
            return Err(fail(format!(
                "{}{agent_name}: the wrapper refused to stop: {}",
                if answer["class"] == "self-heal-moved" {
                    "self-heal-moved: "
                } else {
                    ""
                },
                answer["error"].as_str().unwrap_or("no reason given")
            )));
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        while wrapper::try_lock(&directory)?.is_none() {
            if Instant::now() >= deadline {
                return Err(fail(format!(
                    "self-heal-owed: {agent_name}: its wrapper still holds its lock"
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        Ok(json!({"stopped_wrapper": true}))
    }

    fn self_heal_launch_owed(
        &self,
        agent_name: &str,
        directory: &Path,
        lock: LifecycleLock,
    ) -> Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(60);
        let wrapper_lock = loop {
            if let Some(lock) = wrapper::try_lock(directory)? {
                break lock;
            }
            if Instant::now() + Duration::from_secs(55) < deadline {
                let socket = hcontrol::socket_path(directory);
                if hcontrol::request(&socket, &json!({"op": "status"}), Duration::from_secs(5))
                    .is_ok_and(|a| a["ok"] == true && a["stopping"].is_null())
                {
                    return Ok(json!({"name": agent_name, "op": "restart-wrapper",
                                     "already_running": true}));
                }
            }
            // A wrapper answering its socket is running again, whoever
            // launched it; one still stopping answers nothing useful and
            // its lock frees inside the wait.
            if Instant::now() >= deadline {
                let socket = hcontrol::socket_path(directory);
                if hcontrol::request(&socket, &json!({"op": "status"}), CONTROL_TIMEOUT)
                    .is_ok_and(|answer| answer["ok"] == true && answer["stopping"].is_null())
                {
                    return Ok(json!({"name": agent_name, "op": "restart-wrapper",
                                     "already_running": true}));
                }
                return Err(fail(format!(
                    "the headless wrapper of {agent_name:?} still holds its lock 60 s \
                     after it was asked to stop"
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        Self::refuse_live_orphan_harness(agent_name, directory)?;
        drop(wrapper_lock);
        let pid = self.launch_wrapper(agent_name, lock)?;
        Ok(json!({"name": agent_name, "op": "restart-wrapper", "pid": pid}))
    }

    /// The console's view of one override (#1396): harness-valid options,
    /// the declared value and its source, and the effective value the
    /// harness last reported.
    pub fn override_options(&self, agent_name: &str, kind: &str) -> Result<Value> {
        let record = self.load(agent_name)?;
        let (options, declared, effective, source) = match kind {
            "effort" => (
                crate::profiles::effort_levels(&record.harness)
                    .map(|levels| levels.iter().map(|level| level.to_string()).collect())
                    .unwrap_or_default(),
                record.reasoning_effort.clone(),
                record
                    .effective_reasoning_effort
                    .clone()
                    .or_else(|| record.reasoning_effort.clone()),
                record.effort_source(),
            ),
            "model" => {
                let mut options: Vec<String> = Vec::new();
                let mut push = |value: Option<String>| {
                    if let Some(value) = value {
                        if !options.contains(&value) {
                            options.push(value);
                        }
                    }
                };
                push(record.declared_model());
                push(record.resolved_model.clone());
                push(record.model.clone());
                if let Some(profile_name) = record.profile.as_deref() {
                    if let Ok(root) = self.configuration_root_for_record(&record, false) {
                        if let Ok((_, profiles)) = crate::profiles::load_profiles(&root, false) {
                            for profile in profiles.values() {
                                if profile.harness == record.harness {
                                    push(profile.model.clone());
                                }
                            }
                            if let Some(profile) = profiles.get(profile_name) {
                                push(profile.model.clone());
                            }
                        }
                    }
                }
                (
                    options,
                    record.declared_model(),
                    record
                        .resolved_model
                        .clone()
                        .or_else(|| record.declared_model()),
                    record.model_source(),
                )
            }
            _ => return Err(fail(format!("unknown override kind {kind:?}"))),
        };
        Ok(json!({
            "name": agent_name,
            "kind": kind,
            "harness": record.harness,
            "options": options,
            "declared": declared,
            "effective": effective,
            "source": source,
        }))
    }

    /// Ask the running wrapper to relaunch its harness at the next turn
    /// boundary with the record's declared arguments (#1396): same session,
    /// token, queue and slot; a running turn is never cut.
    /// The wrapper-launch rendering (#2163/#2322/#2558): no-MCP,
    /// strict-MCP and coordinator-lean arguments re-derived from the
    /// current profile. Shared by the wrapper launch and the console
    /// relaunch so both run the same vector.
    fn rendered_launch_arguments(
        &self,
        record: &AgentRecord,
        arguments: Vec<String>,
        _agent_name: &str,
    ) -> Result<Vec<String>> {
        // The renderer fails closed on a profile that cannot be read
        // (#2994), as every real launch does.
        let arguments = self.render_relaunch_arguments(record, arguments, true)?;
        if record.harness == "agy" {
            hl::adapter::adapter_for("agy")
                .expect("Antigravity is a headless adapter")
                .validate_arguments(&arguments)
                .map_err(fail)?;
        }

        if record.harness == "codex" {
            // The one seam both the wrapper launch and the console
            // relaunch pass through (#1233): approvals-on, trust and a
            // missing bypass refuse here too, so a hand-edited record
            // can't sail through a relaunch start would have refused.
            hl::codex::CodexHarness::default()
                .validate_arguments(&arguments)
                .map_err(fail)?;
            crate::profiles::require_permission_bypass(
                &format!("agent {:?} launch", record.name),
                &record.harness,
                &arguments,
            )?;
        }
        // The namespace half lives here, with the rest of the rendering
        // (#3328 review): a console /model or /effort sends these fresh
        // arguments to a running wrapper, and rendering them anywhere
        // else put Muse's own shell sandbox back on inside the box
        // that replaced it. The recorded isolation is enough, because
        // run-headless refuses a slot whose isolation moved.
        let in_namespace = (record.slot.as_deref().is_some_and(|slot| !slot.is_empty())
            && record.slot_isolation.as_deref() == Some("userns"))
            || !self.effective_masked_paths(record).is_empty();
        Ok(if in_namespace && record.harness == "muse" {
            crate::harness::muse::boxed_arguments(arguments)
        } else {
            arguments
        })
    }

    /// Relaunch a headless agent's wrapper with its rendered arguments.
    pub fn relaunch_headless(&self, agent_name: &str) -> Result<Value> {
        let record = self.load(agent_name)?;
        if !record.is_headless() {
            return Err(fail(format!(
                "relaunch applies to headless agents; {agent_name:?} has adapter {:?}",
                record.adapter
            )));
        }
        let socket = hcontrol::socket_path(&self.directory(agent_name)?);
        let arguments =
            self.rendered_launch_arguments(&record, declared_arguments(&record), agent_name)?;
        let body = json!({"op": "relaunch", "arguments": arguments});
        let answer = hcontrol::request(&socket, &body, CONTROL_TIMEOUT)
            .map_err(|error| fail(format!("{agent_name}: {error}")))?;
        if answer["ok"] != true {
            return Err(fail(control_error(agent_name, "relaunch", &answer)));
        }
        Ok(json!({"name": agent_name, "answer": answer}))
    }

    /// Offer an owner's chat message to a headless agent's approval surface (`#671
    /// headless-approval-surface`). When `text` reads as an answer ([`hl::approval::parse_reply`])
    /// and the wrapper holds a prompt it names (or the only one, when it names none), the wrapper
    /// takes the decision with approver `chat:SENDER` and will take the queued prompt
    /// `message_id` as consumed instead of typing it. `Ok(None)` when the message is not an
    /// answer, the agent is not headless, or no such prompt is pending: the message is then
    /// delivered as usual. The bridge calls this only for messages it admitted from its verified
    /// owners.
    pub fn headless_approval_reply(
        &self,
        agent_name: &str,
        text: &str,
        sender: &str,
        message_id: &str,
    ) -> Result<Option<Value>> {
        // A bare answer could meet a prompt the owner has not been shown; it stays a message.
        let Some(reply) = hl::approval::parse_reply(text).filter(|reply| reply.id.is_some()) else {
            return Ok(None);
        };
        if !self.load(agent_name)?.is_headless() {
            return Ok(None);
        }
        let socket = hcontrol::socket_path(&self.directory(agent_name)?);
        let body = json!({
            "op": "approval",
            "id": reply.id,
            "decision": reply.decision.as_str(),
            "reason": reply.reason,
            "by": format!("chat:{sender}"),
            "queue_id": message_id,
        });
        let answer = hcontrol::request(&socket, &body, CONTROL_TIMEOUT)
            .map_err(|error| fail(format!("{agent_name}: {error}")))?;
        match (answer["ok"].as_bool(), answer["class"].as_str()) {
            (Some(true), _) => Ok(Some(answer)),
            (_, Some("not_pending")) => Ok(None),
            _ => Err(fail(control_error(
                agent_name,
                "the approval answer",
                &answer,
            ))),
        }
    }

    /// The permission prompts a headless agent's wrapper holds for the owner.
    pub fn headless_approvals(&self, agent_name: &str) -> Result<Value> {
        let answer = self.headless_control(agent_name, "approvals")?;
        let mut result = json!({"name": agent_name, "approvals": answer["answer"]["approvals"]});
        // A backlog past one response lists its oldest rows (#3045); an
        // older wrapper names neither count.
        for field in ["pending", "omitted"] {
            if !answer["answer"][field].is_null() {
                result[field] = answer["answer"][field].clone();
            }
        }
        Ok(result)
    }

    /// Answer a headless agent's permission prompt as the owner at a terminal (`#671
    /// headless-approval-surface`; `agentctl approve|deny`). Refused unless standard input and
    /// output are terminals and the caller is no agent (`AGENTCTL_AGENT` unset), so a lane's
    /// tool call cannot use it; the wrapper also refuses the agent's own processes.
    pub fn headless_answer(
        &self,
        agent_name: &str,
        id: Option<&str>,
        decision: hl::approval::Decision,
        reason: Option<&str>,
    ) -> Result<Value> {
        // SAFETY: isatty only inspects the descriptors.
        let terminal = unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 };
        if !terminal {
            return Err(fail(
                "approve and deny answer for the owner at a terminal: standard input and output must be a terminal",
            ));
        }
        if let Some(agent) = std::env::var("AGENTCTL_AGENT")
            .ok()
            .filter(|agent| !agent.is_empty())
        {
            return Err(fail(format!(
                "approve and deny answer for the owner, not an agent (AGENTCTL_AGENT={agent})"
            )));
        }
        let record = self.load(agent_name)?;
        if !record.is_headless() {
            return Err(fail(format!(
                "{agent_name:?} is not a headless agent (adapter {:?})",
                record.adapter
            )));
        }
        let user = std::env::var("USER")
            .ok()
            .filter(|user| !user.is_empty() && !user.chars().any(char::is_whitespace))
            // SAFETY: getuid cannot fail.
            .unwrap_or_else(|| format!("uid{}", unsafe { libc::getuid() }));
        let body = json!({
            "op": "approval",
            "id": id,
            "decision": decision.as_str(),
            "reason": reason,
            "by": format!("console:{user}"),
        });
        let socket = hcontrol::socket_path(&self.directory(agent_name)?);
        let answer = hcontrol::request(&socket, &body, CONTROL_TIMEOUT)
            .map_err(|error| fail(format!("{agent_name}: {error}")))?;
        if answer["ok"] != true {
            return Err(fail(control_error(agent_name, "the answer", &answer)));
        }
        Ok(json!({"name": agent_name, "approval": answer["approval"]}))
    }

    /// The event log directory of a headless agent, or `None` for another kind of agent.
    pub(crate) fn headless_events_directory(&self, agent_name: &str) -> Result<Option<PathBuf>> {
        if !self.load(agent_name)?.is_headless() {
            return Ok(None);
        }
        Ok(Some(events::directory(&self.directory(agent_name)?)))
    }

    fn wake(&self, agent_name: &str) -> Option<String> {
        self.wake_within(agent_name, CONTROL_TIMEOUT)
    }

    fn wake_within(&self, agent_name: &str, timeout: Duration) -> Option<String> {
        let socket = hcontrol::socket_path(&self.directory(agent_name).ok()?);
        match hcontrol::request(&socket, &json!({"op": "wake"}), timeout) {
            Ok(answer) if answer["ok"] == true => None,
            Ok(answer) => Some(
                if hcontrol::may_have_applied(&answer) || answer["retryable"] == true {
                    format!(
                        "wake: {}",
                        answer["error"].as_str().unwrap_or("no reason given")
                    )
                } else {
                    format!(
                        "the headless wrapper refused wake: {}",
                        answer["error"].as_str().unwrap_or("no reason given")
                    )
                },
            ),
            Err(error) => Some(format!(
                "{error}; the input stays queued until the wrapper starts"
            )),
        }
    }

    /// Queue one input for a headless agent, wake its wrapper, and wait up to `wait` for the
    /// model to start it. `urgent` delivers mid-turn, between tool calls.
    #[allow(clippy::too_many_arguments)]
    pub fn send_headless(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        urgent: bool,
        not_after: Option<u64>,
        supersede_key: Option<&str>,
        wait: Duration,
    ) -> Result<QueueResult> {
        self.send_headless_inner(
            agent_name,
            text,
            message_id,
            urgent,
            urgent,
            not_after,
            supersede_key,
            wait,
            &|_| {},
            None,
            SendKind::Ordinary,
        )
    }

    /// [`Self::send_headless`] aimed at one generation (#3015), with
    /// the roster brief's plain queueing: the token is checked under
    /// the lifecycle lock, so a replacement that won the lock wait is
    /// enqueued nothing.
    pub(super) fn send_headless_for_generation(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        expected_token: &str,
    ) -> Result<QueueResult> {
        // The delegate roster brief is this path's caller.
        self.send_headless_for_generation_kind(
            agent_name,
            text,
            message_id,
            expected_token,
            SendKind::Brief,
        )
    }

    /// [`Self::send_headless_for_generation`] for a prompt of
    /// `kind`: a grant charter is a charter, never a brief.
    pub(super) fn send_headless_for_generation_kind(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        expected_token: &str,
        kind: SendKind,
    ) -> Result<QueueResult> {
        self.send_headless_inner(
            agent_name,
            text,
            message_id,
            false,
            false,
            None,
            None,
            Duration::ZERO,
            &|_| {},
            Some(expected_token),
            kind,
        )
    }

    /// #2590: as [`Self::send_headless`], but `deliver_while_working` makes
    /// the input mid-turn-eligible (`deliver: now`) without raising its
    /// priority, and `receipt` runs with the message id right after the
    /// durable enqueue, before any wait for delivery.
    #[allow(clippy::too_many_arguments)]
    pub fn send_headless_with_receipt(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        urgent: bool,
        deliver_while_working: bool,
        not_after: Option<u64>,
        supersede_key: Option<&str>,
        wait: Duration,
        receipt: &dyn Fn(&str),
    ) -> Result<QueueResult> {
        self.send_headless_inner(
            agent_name,
            text,
            message_id,
            urgent,
            urgent || deliver_while_working,
            not_after,
            supersede_key,
            wait,
            receipt,
            None,
            SendKind::Ordinary,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn send_headless_inner(
        &self,
        agent_name: &str,
        text: &str,
        message_id: Option<&str>,
        urgent: bool,
        deliver_now: bool,
        not_after: Option<u64>,
        supersede_key: Option<&str>,
        wait: Duration,
        receipt: &dyn Fn(&str),
        expected_token: Option<&str>,
        kind: SendKind,
    ) -> Result<QueueResult> {
        // #2834: the urgent flag alone raises the lifecycle-lock rank, as an
        // interactive urgent send does. `turnover --interrupt` sets it for its
        // handoff request, so that request waits urgent and the guard ends the
        // rise with the send. `deliver_now` without it
        // (--deliver-while-working) keeps the manager's rank, and the managed
        // internal senders below never reach this path: a watcher notice
        // waits at watcher rank however urgent its queue item is, and the
        // bridge at the urgent rank it already holds.
        let _rank = urgent.then(|| self.raised_lock_rank(LockRank::Urgent));
        let (queue_root, enqueued) = {
            let _lock = self.lock(agent_name)?;
            crate::relay::assert_sender_current(self).map_err(fail)?;
            let record = self.load(agent_name)?;
            check_send_generation(&record, expected_token)?;
            let enqueued = self.enqueue_for(
                &record,
                text,
                message_id,
                urgent,
                deliver_now,
                not_after,
                false,
                supersede_key,
                kind,
            )?;
            // The enqueue refuses a duplicate in any phase, so its
            // success is a new prompt, and the lifecycle lock still
            // stands for the clearing.
            self.clear_finished_for_new_work(&record, kind);
            enqueued
        };
        let id = enqueued.id;
        receipt(&id);
        let blocked = self.wake(agent_name);
        let wait = if blocked.is_some() {
            Duration::ZERO
        } else {
            wait
        };
        Ok(queue_result(
            id.clone(),
            settle(&queue_root, &[id], wait),
            blocked,
            enqueued.superseded,
        ))
    }

    /// The headless form of a managed send by one of agentctl's own senders (watch-agents and
    /// restore notices, the chat bridge), which hold the agent's lifecycle lock: enqueue, wake,
    /// and wait briefly. `deliver_while_working` makes the input urgent, delivered
    /// mid-turn, as before #2590: internal senders (watch and restore notices, the
    /// chat bridge's owner requests) must never be downgraded by the flag.
    pub(super) fn send_headless_record(
        &self,
        record: &AgentRecord,
        text: &str,
        message_id: Option<&str>,
        options: &DrainOptions,
        supersede_key: Option<&str>,
    ) -> Result<QueueResult> {
        let (queue_root, enqueued) = self.enqueue_for(
            record,
            text,
            message_id,
            options.deliver_while_working,
            options.deliver_while_working,
            options.not_after,
            options.raw_prompt,
            supersede_key,
            options.send_kind,
        )?;
        self.clear_finished_for_new_work(record, options.send_kind);
        let id = enqueued.id;
        let blocked = self.wake(&record.name);
        // The caller holds the lifecycle lock that `stop` needs: never wait long under it.
        let wait = if blocked.is_some() {
            Duration::ZERO
        } else {
            options.ready_timeout.min(Duration::from_secs(10))
        };
        Ok(queue_result(
            id.clone(),
            settle(&queue_root, &[id], wait),
            blocked,
            enqueued.superseded,
        ))
    }

    /// The chat bridge's form of a headless send (#594 headless-slack-trial): enqueue under the
    /// agent's lifecycle `lock`, release it, wake the wrapper briefly, and look at the queue once,
    /// without waiting for the model. The wake is made outside the lock, which the wrapper takes
    /// when it records a new harness. It succeeds only once the model has started the input;
    /// until then it fails as `Pending`, so the bridge keeps the request pending, looks for the
    /// start every 250 milliseconds (#601 headless-second-reaction), and its stall alarm covers
    /// a wrapper that is down. Not waiting here keeps a busy model from holding up the bridge's
    /// other requests and replies. `Pending` covers only an input the queue still holds:
    /// one set aside or vanished fails as `Cancelled`, `PossiblySubmitted` or `Unknown`
    /// (#3091), and the bridge rereads the queue after any of them.
    pub(super) fn send_headless_for_chat(
        &self,
        lock: super::LifecycleLock,
        record: &AgentRecord,
        text: &str,
        message_id: &str,
        options: &DrainOptions,
    ) -> Result<QueueResult> {
        let (queue_root, enqueued) = self.enqueue_for(
            record,
            text,
            Some(message_id),
            options.deliver_while_working,
            options.deliver_while_working,
            options.not_after,
            options.raw_prompt,
            None,
            options.send_kind,
        )?;
        self.clear_finished_for_new_work(record, options.send_kind);
        let id = enqueued.id;
        drop(lock);
        let blocked = self.wake_within(&record.name, CHAT_WAKE_TIMEOUT);
        let result = queue_result(
            id.clone(),
            settle(&queue_root, std::slice::from_ref(&id), Duration::ZERO),
            blocked,
            enqueued.superseded,
        );
        chat_send_outcome(&record.name, &id, &queue_root, result)
    }

    /// The headless form of a drain by the chat bridge, called with the agent's lifecycle
    /// `lock`: the wrapper is the only drainer, so release the lock, wake the wrapper briefly, and
    /// report the inputs still waiting, without waiting for them.
    pub(super) fn wake_headless_record(
        &self,
        lock: super::LifecycleLock,
        record: &AgentRecord,
    ) -> Result<QueueResult> {
        if record.lifecycle != "running" {
            return Err(fail(format!(
                "agent {:?} is not a running headless agent",
                record.name
            )));
        }
        if record.paused {
            return Err(fail(format!("agent {:?} is paused", record.name)));
        }
        let queue_root = self.queue(&record.name)?;
        // In-flight inputs settle too (#3091 review). The chat
        // bridge reads one the harness holds as pending, so a
        // snapshot of the inbox alone could never note it: an input
        // the harness may already have taken vanished during the
        // wake and the request read pending. The CLI drain already
        // settles both lanes; a duplicate across them is one input
        // the settle judges unreadable, not two.
        let mut ids = agent_queue::queue::pending_identifiers(&queue_root)?;
        for id in agent_queue::queue::identifiers_if_directory(
            &queue_root.join(agent_queue::queue::INFLIGHT),
        )? {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        drop(lock);
        let blocked = self.wake_within(&record.name, CHAT_WAKE_TIMEOUT);
        Ok(queue_result(
            String::new(),
            settle(&queue_root, &ids, Duration::ZERO),
            blocked,
            Vec::new(),
        ))
    }

    /// The agent's registry directory, which holds its queue and control socket.
    #[cfg(test)]
    pub(crate) fn agent_directory(&self, agent_name: &str) -> std::path::PathBuf {
        self.directory(agent_name).expect("agent directory")
    }

    /// A headless queue entry's state as the chat bridge reads it: an input written to the
    /// harness that the model has still to start (`inflight`) is on its way, as one in the inbox
    /// is, not possibly lost as a pane prompt the queue began to type would be.
    pub(super) fn headless_message_state(
        &self,
        agent_name: &str,
        message_id: &str,
    ) -> Result<Option<agent::QueueMessageState>> {
        Ok(
            match agent::message_state(&self.queue(agent_name)?, message_id)? {
                Some(agent::QueueMessageState::Inflight) => Some(agent::QueueMessageState::Pending),
                state => state,
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn enqueue_for(
        &self,
        record: &AgentRecord,
        text: &str,
        message_id: Option<&str>,
        urgent: bool,
        deliver_now: bool,
        not_after: Option<u64>,
        raw: bool,
        supersede_key: Option<&str>,
        kind: SendKind,
    ) -> Result<(PathBuf, agent_queue::queue::Enqueued)> {
        if !record.is_headless() || record.lifecycle != "running" {
            return Err(fail(format!(
                "agent {:?} is not a running headless agent",
                record.name
            )));
        }
        if record.paused {
            return Err(fail(format!("agent {:?} is paused", record.name)));
        }
        let priority = if urgent { "urgent" } else { "normal" };
        let deliver = if deliver_now || urgent {
            "now"
        } else {
            "turn-boundary"
        };
        let queue_root = self.queue(&record.name)?;
        let enqueued = self.enqueue_headless(
            &queue_root,
            text,
            message_id,
            priority,
            deliver,
            not_after,
            raw,
            supersede_key,
            kind,
        )?;
        Ok((queue_root, enqueued))
    }

    /// Wake a headless agent's wrapper and wait for the inputs pending now to settle.
    pub fn drain_headless(&self, agent_name: &str, options: &DrainOptions) -> Result<QueueResult> {
        let record = self.load(agent_name)?;
        if !record.is_headless() {
            return Err(fail(format!("agent {agent_name:?} is not headless")));
        }
        let queue_root = self.queue(agent_name)?;
        let mut ids = agent_queue::queue::pending_identifiers(&queue_root)?;
        ids.extend(agent_queue::queue::identifiers_if_directory(
            &queue_root.join(agent_queue::queue::INFLIGHT),
        )?);
        if let Some(limit) = options.max_items {
            ids.truncate(limit);
        }
        let blocked = self.wake(agent_name);
        let wait = if blocked.is_some() {
            Duration::ZERO
        } else {
            options.deadline.unwrap_or(options.ready_timeout)
        };
        Ok(queue_result(
            String::new(),
            settle(&queue_root, &ids, wait),
            blocked,
            Vec::new(),
        ))
    }

    /// Queue `/compact` for a headless agent; it runs when the current turn ends.
    pub fn compact_headless(&self, agent_name: &str) -> Result<Value> {
        // Held while the queue path is found and written, so a registry migration cannot move
        // the agent in between (#593 registry-agents-subdir).
        let lock = self.lock(agent_name)?;
        let queue_root = self.queue(agent_name)?;
        let record = self.load(agent_name)?;
        if !record.is_headless() {
            return Err(fail(format!("agent {agent_name:?} is not headless")));
        }
        if record.harness == "agy" {
            return Err(fail(
                "Antigravity headless does not support agentctl compact",
            ));
        }
        let id = self
            .enqueue_headless(
                &queue_root,
                "/compact",
                None,
                "normal",
                "turn-boundary",
                None,
                false,
                None,
                SendKind::Raw,
            )?
            .id;
        drop(lock);
        let blocked = self.wake(agent_name);
        Ok(
            json!({"name": agent_name, "message_id": id, "blocked": blocked,
                  "next": format!("agentctl tail {agent_name} --types compact.")}),
        )
    }

    /// Doctor's diagnosis of one headless record (#3091), from the
    /// things that actually run it: its wrapper over the control
    /// socket, its queue, and its event log. A headless agent has no
    /// harness pane, so a lane with no viewer is not `pane-missing`
    /// and a console viewer is not a harness that exited; a recorded
    /// viewer that is gone is `viewer-missing`, which `repair` can
    /// recreate. Returns the findings and the evidence behind them.
    pub(super) fn headless_doctor_findings(
        &self,
        record: &AgentRecord,
        census: Option<&[crate::client::Pane]>,
    ) -> (Vec<&'static str>, Value) {
        let mut findings = Vec::new();
        let mut evidence_errors: Vec<String> = Vec::new();
        let session = record.headless_session().ok();
        if session.is_none() {
            findings.push("headless-session-missing");
        }
        // The viewer is a console tab, never `pane_id` (#3091
        // review): headless start leaves that field empty, so the
        // first version of this check could not fire on a record
        // production creates. `headless_viewer_proof` already knows
        // what a live console is; an unproven tab is named unproven,
        // never clean, and no census at all proves nothing either.
        let viewer = record.viewer_tab();
        let mut viewer_state = Value::Null;
        if let Some(tab) = &viewer {
            match census {
                None => {
                    findings.push("viewer-unproven");
                    viewer_state = json!({"state": "unproven",
                        "reason": format!("no Herdr census could prove viewer tab {tab}")});
                }
                Some(census) => match self.headless_viewer_proof_in(record, census, false) {
                    Ok((_, HeadlessViewerProof::Live)) => {
                        viewer_state = json!({"state": "live"});
                    }
                    Ok((_, HeadlessViewerProof::NoViewer)) => {}
                    Ok((_, HeadlessViewerProof::Dead(reason))) => {
                        findings.push("viewer-missing");
                        viewer_state = json!({"state": "dead", "reason": reason});
                    }
                    // Live, but not the paved console (#3091 review):
                    // calling it missing sent an operator looking for
                    // a tab that stands right there.
                    Ok((_, HeadlessViewerProof::StaleTail(reason))) => {
                        findings.push("viewer-stale-tail");
                        viewer_state = json!({"state": "stale-tail", "reason": reason});
                    }
                    Ok((_, HeadlessViewerProof::Unproven(reason))) => {
                        findings.push("viewer-unproven");
                        viewer_state = json!({"state": "unproven", "reason": reason});
                    }
                    Err(error) => {
                        findings.push("viewer-unproven");
                        viewer_state = json!({"state": "unproven", "reason": error.to_string()});
                    }
                },
            }
        }
        let mut detail = json!({
            "session": record.recorded_headless_session(),
            "session_pending": record.headless_session_pending(),
            "harness": record.harness,
            "lifecycle": record.lifecycle,
            "paused": record.paused,
            "viewer": viewer,
            "viewer_state": viewer_state,
            "wrapper": Value::Null,
        });
        let Ok(directory) = self.directory(&record.name) else {
            findings.push("wrapper-unreachable");
            return (findings, detail);
        };
        match hcontrol::stop_marker_present(&directory) {
            Ok(true) => {
                detail["stop_requested"] = json!(true);
                if record.lifecycle == "running" {
                    findings.push("stop-requested");
                }
            }
            Ok(false) => {}
            Err(error) => {
                detail["stop_requested_error"] = json!(error.to_string());
                findings.push("wrapper-unreachable");
            }
        }
        // Unreadable evidence is a finding, never a zero (#3091
        // review): a wrapper that answers status beside a sealed
        // event log and unsafe queue phases is not clean.
        match self.queue(&record.name) {
            Ok(queue_root) => {
                let mut count =
                    |name: &str, read: std::result::Result<Vec<String>, agent_queue::Error>| {
                        match read {
                            Ok(ids)
                                if ids.iter().any(|id| {
                                    agent_queue::queue::validate_message_id(id).is_err()
                                }) =>
                            {
                                evidence_errors.push(format!(
                                    "queue {name}: an item name is not a message ID"
                                ));
                                Value::Null
                            }
                            Ok(ids) => json!(ids.len()),
                            Err(error) => {
                                evidence_errors.push(format!("queue {name}: {error}"));
                                Value::Null
                            }
                        }
                    };
                let pending = count(
                    "pending",
                    agent_queue::queue::pending_identifiers(&queue_root),
                );
                let inflight = count(
                    "inflight",
                    agent_queue::queue::identifiers_if_directory(
                        &queue_root.join(agent_queue::queue::INFLIGHT),
                    ),
                );
                let failed = count(
                    "failed",
                    agent_queue::queue::identifiers_if_directory(
                        &queue_root.join(agent_queue::queue::FAILED),
                    ),
                );
                if record.lifecycle == "running" && failed.as_u64().is_some_and(|failed| failed > 0)
                {
                    findings.push("headless-input-quarantined");
                }
                detail["queue_state"] =
                    json!({"pending": pending, "inflight": inflight, "failed": failed});
            }
            Err(error) => evidence_errors.push(format!("queue: {error}")),
        }
        let events_dir = events::directory(&directory);
        match hl::watch::read(&events_dir) {
            Ok(view) => {
                detail["last_outcome"] = json!(view.last_outcome);
                detail["last_error"] = json!(view.last_error);
                detail["turn"] = json!(view.turn);
                // A stopped lane's last failure is history in the
                // evidence, not a finding it carries forever.
                if record.lifecycle == "running"
                    && view.last_error.is_some()
                    && view.busy_since.is_none()
                {
                    findings.push("headless-turn-failed");
                }
            }
            Err(error) => evidence_errors.push(format!("event log: {error}")),
        }
        if !evidence_errors.is_empty() {
            findings.push("headless-evidence-unreadable");
            detail["evidence_errors"] = json!(evidence_errors);
        }
        detail["last_harness_exit"] = last_harness_exit(&events_dir);
        if let Some(marker) = takeover_marker(record) {
            // No wrapper runs during a takeover or turnover, by
            // design; only one that is over wants a handback.
            detail["takeover"] = marker.clone();
            if takeover_needs_handback(marker) {
                findings.push("takeover-needs-handback");
            }
            return (findings, detail);
        }
        if record.lifecycle != "running" {
            return (findings, detail);
        }
        let socket = hcontrol::socket_path(&directory);
        match hcontrol::request(&socket, &json!({"op": "status"}), Duration::from_secs(2)) {
            Ok(mut answer) if answer["ok"] == true => {
                if session.is_some()
                    && answer["session"].as_str().is_some()
                    && !wrapper_serves_record(record, &directory, &answer)
                {
                    findings.push("wrapper-session-mismatch");
                }
                scrub_pending_wrapper_session(record, &mut answer);
                // Ordinary restart backoff and startup have no harness
                // yet, by design; the status and the last exit in the
                // evidence say so.
                if answer["harness_pid"].is_null()
                    && !matches!(answer["status"].as_str(), Some("starting" | "unreachable"))
                {
                    findings.push("headless-harness-not-running");
                }
                detail["wrapper"] = answer;
            }
            Ok(answer) => {
                detail["probe_error"] = json!(format!(
                    "the wrapper refused status: {}",
                    answer["error"].as_str().unwrap_or("no reason given")
                ));
                findings.push("wrapper-unreachable");
            }
            Err(hcontrol::ClientError::NotRunning(problem)) => {
                detail["probe_error"] =
                    json!(format!("the headless wrapper is not running ({problem})"));
                findings.push("wrapper-not-running");
            }
            Err(error) => {
                detail["probe_error"] = json!(error.to_string());
                findings.push("wrapper-unreachable");
            }
        }
        (findings, detail)
    }

    /// The status row of a headless agent: the record, the wrapper's answer, the queue, and
    /// the last event.
    pub(super) fn headless_status_record_showing(
        &self,
        record: &AgentRecord,
        show_argv: bool,
        measure: bool,
    ) -> Result<Value> {
        let mut result = self.record_row_showing(record, show_argv)?;
        result["launch_env_keys"] = json!(self.launch_env_keys(record));
        let directory = self.directory(&record.name)?;
        match hcontrol::stop_marker_present(&directory) {
            Ok(true) => result["stop_requested"] = json!(true),
            Ok(false) => {}
            // Damage or a sealed directory is named in the row, never read
            // as no recorded stop (#3045).
            Err(error) => result["stop_requested_error"] = json!(error.to_string()),
        }
        let socket = hcontrol::socket_path(&directory);
        let (agent_status, mut wrapper) = if record.lifecycle != "running" {
            ("stopped", Value::Null)
        } else if let Some(marker) = takeover_marker(record) {
            result["takeover"] = marker.clone();
            result["takeover_needs_handback"] = json!(takeover_needs_handback(marker));
            if marker["state"] == "turnover" {
                ("turning-over", Value::Null)
            } else {
                ("taken-over", Value::Null)
            }
        } else {
            match hcontrol::request(&socket, &json!({"op": "status"}), Duration::from_secs(10)) {
                Ok(answer) => {
                    let status = match answer["status"].as_str() {
                        Some("busy") => "working",
                        Some("idle") => "idle",
                        Some("starting") => "starting",
                        Some("stopped") => "stopped",
                        _ => "unknown",
                    };
                    (status, answer)
                }
                Err(hcontrol::ClientError::NotRunning(detail)) => {
                    result["probe_error"] =
                        json!(format!("the headless wrapper is not running ({detail})"));
                    ("dead", Value::Null)
                }
                Err(error) => {
                    result["probe_error"] = json!(error.to_string());
                    ("unreachable", Value::Null)
                }
            }
        };
        result["agent_status"] = json!(agent_status);
        scrub_pending_wrapper_session(record, &mut wrapper);
        result["wrapper"] = wrapper;
        let queue_root = self.queue(&record.name)?;
        // #1479: the oldest pending item's age, as interactive status reports.
        let oldest_pending_age_seconds =
            agent::pending_prompts(&queue_root)
                .ok()
                .and_then(|prompts| {
                    prompts
                        .iter()
                        .filter_map(|(_, at)| *at)
                        .min()
                        .map(|at| agent_queue::queue::now_millis().saturating_sub(at) / 1000)
                });
        result["queue_state"] = json!({
            "pending": agent_queue::queue::pending_identifiers(&queue_root).unwrap_or_default().len(),
            "inflight": agent_queue::queue::identifiers_if_directory(&queue_root.join(agent_queue::queue::INFLIGHT)).unwrap_or_default().len(),
            "failed": agent_queue::queue::identifiers_if_directory(&queue_root.join(agent_queue::queue::FAILED)).unwrap_or_default().len(),
            "oldest_pending_age_seconds": oldest_pending_age_seconds,
        });
        let events_dir = events::directory(&directory);
        result["event_log"] = json!(events_dir);
        result["last_event"] = events::read_index(&events_dir).map_or(
            Value::Null,
            |index| json!({"seq": index["last_seq"], "updated_at": index["updated_at"]}),
        );
        result["last_harness_exit"] = last_harness_exit(&events_dir);
        // #2990: exact turn.completed ends; idle only while the
        // wrapper itself answers idle.
        if measure {
            self.idle_measurement(
                record,
                agent_status,
                super::idle_rows::now_seconds(),
                true,
                None,
            )
            .apply_to(&mut result);
        }
        // A pending Codex session is a placeholder, not a thread
        // (#1233): status says so instead of naming one nobody has.
        result["session"] = json!(record.recorded_headless_session());
        if record.headless_session_pending() {
            result["session_pending"] = json!(true);
        }
        Ok(result)
    }

    /// Every refusal a headless stop can make before its first side
    /// effect, with the slot plan and whether a wrapper answered.
    ///
    /// Handover asks this before it designates (#3328 review), so the
    /// two can't drift: a takeover mark, a blocked or unusable slot
    /// plan, and a stop that would end the caller all refuse while the
    /// old coordinator is still designated and running. The stop then
    /// judges them again under its own lifecycle lock, which is the
    /// answer that counts.
    pub(super) fn headless_stop_guards(
        &self,
        record: &AgentRecord,
        options: &StopOptions,
    ) -> Result<(Option<SlotJudgement>, Option<KeptSlot>, bool)> {
        let name = record.name.clone();
        if options.retire_dead_adoption
            || options.retire_dead_native
            || options.recover_legacy_adoption
            || options.expected_record_sha256.is_some()
            || options.skip_cloud_halt
        {
            return Err(fail(
                "adoption recovery, dead-native retirement and --skip-cloud-halt do not apply to headless agents",
            ));
        }
        Self::check_stop_token(&name, record, options)?;
        if let Some(marker) = takeover_marker(record) {
            if marker["state"] == "turnover" {
                return Err(fail(format!(
                    "agent {name:?} is turning over to a fresh session; rerun agentctl turnover {name} to finish it first"
                )));
            }
            return Err(fail(format!(
                "agent {name:?} is taken over by an interactive session (tab {}); run agentctl handback {name} first, or exit that session",
                marker["tab"].as_str().unwrap_or("?")
            )));
        }
        let directory = self.directory(&name)?;
        let socket = hcontrol::socket_path(&directory);
        // The slot gate (#3328), placed between the cheap record guards
        // above and the first side effect below: a replaced token or a
        // takeover refuses at once rather than behind a judgement that
        // may take minutes, while a blocked slot — a live lane's own
        // boxed harness counts as live-processes, exactly as a pane
        // does, so --keep-slot is the ordinary teardown — or an
        // unusable stop.json refuses with the wrapper never asked to
        // stop and no stop marker written. The caller check stays
        // below, beside the ask it guards, so the judgement's minutes
        // can't stale the wrapper identity it proved.
        let (slot_judgement, kept_slot) = self.slot_stop_plan(&name, record, options.keep_slot)?;
        // The wrapper ends leftover writers of its session when it stops; never let that reach
        // the process running this command (#778 agentctl-stop-kills-caller).
        let mut wrapper_answered = false;
        if let Ok(status) = hcontrol::request(&socket, &json!({"op": "status"}), CONTROL_TIMEOUT) {
            wrapper_answered = true;
            let session = record.headless_session()?;
            let caller = wrapper::process_chain(std::process::id());
            if let Some(reason) = stop_would_end_caller(&status, &session, &caller) {
                return Err(fail(format!(
                    "refusing to stop {name:?}: {reason}. The record is unchanged"
                )));
            }
        }
        Ok((slot_judgement, kept_slot, wrapper_answered))
    }

    /// Refuse while a harness a previous wrapper started still runs.
    ///
    /// Archiving beside it would leave a live writer of the session
    /// with no record naming it, and a kept slot makes that worse:
    /// wrkslots isn't consulted there, so nothing else counts the
    /// orphan's processes, while the slot's next lane inherits a box
    /// somebody is still working in. Handover and emergency turnover
    /// both choose keep-slot on their own, so this can't be a check
    /// only the plain stop makes. Nothing is signalled here, as
    /// nowhere else in a stop.
    fn refuse_live_orphan_harness(name: &str, directory: &Path) -> Result<()> {
        match wrapper::live_previous_harness(directory) {
            Some(pid) => Err(fail(format!(
                "refusing to stop {name:?}: the harness a previous wrapper started                  (pid {pid}) is still running without its wrapper, so archiving the                  record would leave a live writer of the session that nothing names;                  the record is unchanged. Stop process {pid} first, then rerun the stop"
            ))),
            None => Ok(()),
        }
    }

    /// Whether a headless stop can run, for a handover that hasn't
    /// designated anything yet (#3328 review).
    ///
    /// The stop's own guards come first, then the archive it would
    /// only reach after the wrapper exited, then the wrapper's state.
    /// A blocked wrapper — a silent socket under a held lock, another
    /// session serving, an answer nothing can use — refuses here even
    /// though the stop would retry it, because a designation shouldn't
    /// move on the hope that a wrapper which won't speak will stop.
    /// The orphan is asked about only when no wrapper answers, since a
    /// live wrapper's own harness stands in `harness.json` too.
    pub(super) fn headless_stop_preflight(
        &self,
        record: &AgentRecord,
        options: &StopOptions,
        refuse_blocked_wrapper: bool,
    ) -> Result<()> {
        self.headless_stop_guards(record, options)?;
        self.check_archive_destination(record)?;
        let directory = self.directory(&record.name)?;
        match wrapper_state_at(record, &directory) {
            WrapperState::Alive(_) => Ok(()),
            WrapperState::Blocked(reason) if refuse_blocked_wrapper => Err(fail(format!(
                "refusing to stop {:?}: {reason}; the record is unchanged",
                record.name
            ))),
            // The departure wrapper's preflight: a real stop retries
            // this wrapper for its full ask window, so a silent or
            // busy socket isn't a deterministic refusal here.
            WrapperState::Blocked(_) => Ok(()),
            WrapperState::Dead => Self::refuse_live_orphan_harness(&record.name, &directory),
        }
    }

    /// Stop a headless agent's wrapper cleanly, wait for it to exit, and archive the record
    /// with its queue and event log. Nothing is signalled here: the wrapper ends its own harness
    /// and the leftover writers of its own Linux session, and a stop that would end the process
    /// running it is refused ([`stop_would_end_caller`]). A slotted lane retires under the
    /// interactive slot contract (#3328 headless-slot-box): wrkslots judges the slot before
    /// the wrapper is asked anything and removes it after archival, while `--keep-slot`
    /// consults nothing and records the slot awaiting a coordinator.
    pub(super) fn retire_headless(
        &self,
        record: AgentRecord,
        options: &StopOptions,
        outcome: &mut StopRouteOutcome,
    ) -> Result<Value> {
        let name = record.name.clone();
        let (mut slot_judgement, kept_slot, wrapper_answered) =
            self.headless_stop_guards(&record, options)?;
        let directory = self.directory(&name)?;
        let socket = hcontrol::socket_path(&directory);
        // #2695: an unanswered stop is retried, and with no wrapper listening the stop
        // is recorded so a wrapper started later (e.g. by its unit) cannot relaunch the
        // harness of an agent being retired.
        let (asked, recorded) =
            match ask_stop(&socket, STOP_ASK_ATTEMPT, Instant::now() + STOP_ASK_WAIT) {
                StopAsk::Answered(answer) => (answer["ok"] == true, false),
                StopAsk::NotRunning(_) => (
                    false,
                    hcontrol::write_stop_marker(&directory, "stop-request").is_ok(),
                ),
                StopAsk::Unreachable(_) => (false, false),
            };
        // An answered ask or a recorded stop marker is the point of no
        // return: the wrapper is ending its harness, or no wrapper
        // started later will relaunch one. An unreachable wrapper that
        // still holds its lock below is a clean refusal instead, since
        // nothing was asked of it that it can be proved to have heard.
        if asked || recorded {
            outcome.crossed();
        }
        let deadline = Instant::now() + STOP_WAIT;
        let lock = loop {
            if let Some(lock) = wrapper::try_lock(&directory)? {
                break lock;
            }
            if Instant::now() >= deadline {
                return Err(super::turn_runner::unavailable(format!(
                    "the headless wrapper of {name:?} still runs after {} s; the record is unchanged",
                    STOP_WAIT.as_secs()
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        // This stop holds the wrapper lock now, so no wrapper can be
        // the one running what `harness.json` names. Every headless
        // stop asks, kept slot or not, and it asks before the clean
        // slot is judged again: an orphan is the refusal a person
        // needs, not a blockers list it happens to appear in.
        if wrapper_answered {
            // A wrapper answered the guards and its lock is ours now,
            // so it stopped during this attempt however the ask read.
            outcome.crossed();
        }
        Self::refuse_live_orphan_harness(&name, &directory)?;
        if slot_judgement.is_some() && wrapper_answered {
            // A clean verdict beside a live wrapper means its harness
            // stood in restart backoff, and the backoff can end while
            // the stop is being asked (#3328 review): the respawned
            // harness binds as the slot's owner, moves the generation
            // the removal must match, and may leave work or processes
            // the first judgement never saw. Judge again now that this
            // stop holds the wrapper lock and nothing can respawn, so
            // the removal consumes a verdict about the slot as it
            // stands. A refusal here leaves the record unarchived.
            slot_judgement = self.assert_slot_retireable(&record).map_err(|error| {
                fail(format!(
                    "{error}; the wrapper of {name:?} has stopped and its record is                      unchanged, so rerun the stop once the slot is clear, or stop it                      with --keep-slot"
                ))
            })?;
        }
        let pinned = self.pinned_agent_directory(&name)?;
        let initial = self.managed_record_snapshot(&pinned, &record.token)?;
        let (_archive, destination) = self.archive_destination(&initial.record)?;
        let mut stopped = initial.record;
        // #2731: mirror the wrapper session under the identity lock,
        // with the same conflict and duplicate guards as any stop.
        let identity_lock = if stopped.native_session.is_none() {
            Some(self.identity_lock()?)
        } else {
            None
        };
        if identity_lock.is_some()
            && self
                .managed_record_snapshot(&pinned, &record.token)?
                .content
                != initial.content
        {
            return Err(fail(format!("agent {name:?} record changed before stop")));
        }
        let native_session_warning = self.last_chance_native_session(&mut stopped, None);
        stopped.lifecycle = "stopped".to_owned();
        let mut stopped_bytes = serde_json::to_vec_pretty(&stopped)
            .map_err(|error| fail(format!("cannot serialize agent record: {error}")))?;
        stopped_bytes.push(b'\n');
        if stopped_bytes.len() > MAX_AGENT_RECORD_BYTES {
            return Err(fail(format!(
                "refusing stopped agent record larger than {MAX_AGENT_RECORD_BYTES} bytes"
            )));
        }
        // The stop's own exact bytes, under its prepared departure.
        atomic_replace_bytes(&pinned, "agent.json", &stopped_bytes)
            .map_err(|error| *error.error)?;
        self.publish_pinned_directory_reporting(&pinned, &destination, &stopped_bytes, outcome)?;
        self.raise_archived_at(&destination);
        drop(lock);
        let unit = format!("agentctl-headless-{name}.service");
        let mut result = json!({
            "name": name,
            "archive": destination,
            "wrapper_asked_to_stop": asked,
            "stop_recorded": recorded,
            "session": stopped.recorded_headless_session(),
            "pane_closed": false,
            "tab_closed": false,
        });
        // Only a unit that's really installed earns the note (#3402).
        // A detached lane, which is every lane on a host with no
        // systemd, used to be told to disable a unit nobody wrote.
        if systemd_user_dir().is_ok_and(|dir| dir.join(&unit).exists()) {
            result["note"] = json!(format!(
                "a systemd unit ran the wrapper; disable it so it does not start a wrapper for a missing record: systemctl --user disable {unit}"
            ));
        }
        if let Some(warning) = native_session_warning {
            result["native_session_warning"] = json!(warning);
        }
        // Archival ends the session claim, so the identity lock goes
        // before the slot does, as the ordinary pane paths drop it: a
        // removal subprocess may run for an hour, and no other lane's
        // capture should wait behind it. The result already names the
        // archive a kept stop records slot_kept in (#3328).
        drop(identity_lock);
        self.remove_slot_after_retire(&name, slot_judgement, result, kept_slot)
    }
}

/// Bytes of the newest events `status` reads for the last harness exit: a crash loop's exits
/// are all recent, and `status` never reads the whole log.
const LAST_EXIT_WINDOW_BYTES: u64 = 64 * 1024;

/// The newest `lifecycle.harness_exited` in the recent event window, with what the harness said
/// on stderr (#2248), or null when the window holds none.
fn last_harness_exit(events_dir: &Path) -> Value {
    events::read_recent(events_dir, LAST_EXIT_WINDOW_BYTES)
        .ok()
        .and_then(|recent| {
            recent
                .into_iter()
                .rev()
                .find(|event| event.kind == "lifecycle.harness_exited")
        })
        .map_or(Value::Null, |event| {
            json!({
                "seq": event.seq,
                "ts": event.ts,
                "code": event.data["code"],
                "next": event.data["next"],
                "stderr_tail": event.data.get("stderr_tail").cloned().unwrap_or(Value::Null),
            })
        })
}

/// Why stopping the wrapper that answered `status` would end a process of `caller` (the
/// stopping command and its ancestors), when it would.
///
/// A caller inside the wrapper's own Linux session is its harness or something the harness
/// started, and the wrapper ends those. A wrapper that does not report
/// [`wrapper::WRITER_SWEEP`] ends every process on the host that runs its session, so there a
/// caller that runs the session itself (a Claude Code resumed on it) would end too.
pub(super) fn stop_would_end_caller(
    status: &Value,
    session: &str,
    caller: &[u32],
) -> Option<String> {
    let pid_of = |field: &str| {
        status[field]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok())
    };
    let wrapper_pid = pid_of("wrapper_pid");
    let harness_pid = pid_of("harness_pid");
    let wrapper_session = wrapper_pid.and_then(wrapper::linux_session);
    for pid in caller {
        if Some(*pid) == wrapper_pid || Some(*pid) == harness_pid {
            return Some(format!(
                "process {pid}, which runs this command, is the agent's own wrapper or harness"
            ));
        }
        if wrapper_session.is_some() && wrapper::linux_session(*pid) == wrapper_session {
            return Some(format!(
                "process {pid}, which runs this command, is in the wrapper's own session, whose writers the wrapper ends when it stops; run stop from outside it"
            ));
        }
    }
    if status["writer_sweep"] == wrapper::WRITER_SWEEP {
        return None;
    }
    let wrapper = wrapper_pid.map_or_else(|| "?".to_owned(), |pid| pid.to_string());
    caller
        .iter()
        .find(|pid| wrapper::process_runs_session(**pid, session))
        .map(|pid| {
            format!(
                "the running wrapper (pid {wrapper}) is an older build that, when it stops, ends every process on this host that runs session {session}, and process {pid}, which runs this command, runs it. End that process first, or end the wrapper without its cleanup (kill -KILL {wrapper}; its harness exits when its input closes) and run stop again"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slash_brief_that_couldnt_queue_withdraws_its_orientation() {
        // The failure a fixture can't cause between two writes,
        // handed to the helper that owns it: the orientation is set
        // aside untyped, and the error names the whole state rather
        // than leaving a running record with teaching alone.
        let dir = std::env::temp_dir().join(format!(
            "agentctl-headless-pair-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        agent_queue::queue::prepare(&dir).unwrap();
        agent_queue::queue::enqueue(
            &dir,
            Some("orientation-1"),
            true,
            &agent_queue::fsio::Blocking,
            |identifier| {
                json!({"id": identifier, "text": "teaching", "queued_at": 1,
                       "delivery_attempts": 0,
                       "delivery_order": {"kind": "after", "id": "brief-1"}})
            },
        )
        .unwrap();
        let error = finish_slash_pair(
            &dir,
            "worker",
            "orientation-1",
            Err(fail("the queue directory refused the write")),
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("no wrapper launched"), "{error}");
        assert!(error.contains("nothing queued"), "{error}");
        assert!(error.contains("withdrawn untyped"), "{error}");
        assert!(
            error.contains("Stop it, or send work deliberately"),
            "{error}"
        );
        assert_eq!(
            agent_queue::queue::message_state(&dir, "orientation-1").unwrap(),
            Some(agent_queue::queue::MessageState::Cancelled)
        );
        // And a brief that queued passes straight through.
        let brief = agent_queue::queue::Enqueued {
            id: "brief-1".to_owned(),
            superseded: Vec::new(),
        };
        assert_eq!(
            finish_slash_pair(&dir, "worker", "orientation-1", Ok(brief.clone())).unwrap(),
            brief
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_vanished_or_cancelled_input_is_never_delivered() {
        // #3091: `settle` dropped an absent item and `queue_result`
        // called everything left delivered.
        let dir = std::env::temp_dir().join(format!(
            "agentctl-headless-receipts-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        for state in ["processed", "cancelled", "failed", "inbox.v2"] {
            std::fs::create_dir_all(dir.join(state)).unwrap();
            std::fs::set_permissions(dir.join(state), std::fs::Permissions::from_mode(0o700))
                .unwrap();
        }
        let plant = |state: &str, id: &str| {
            agent::atomic_json(
                &dir.join(state).join(format!("{id}.json")),
                &json!({"id": id, "text": "x"}),
            )
            .unwrap();
        };
        plant("processed", "done-1");
        plant("cancelled", "gone-1");
        plant("failed", "bad-1");
        plant("inbox.v2", "wait-1");
        let result = |ids: &[&str]| {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            queue_result(
                ids[0].clone(),
                settle(&dir, &ids, Duration::ZERO),
                None,
                Vec::new(),
            )
        };
        let vanished = result(&["never-1"]);
        assert_eq!(vanished.outcome, agent::QueueOutcome::Unknown);
        assert_eq!(vanished.unknown, ["never-1"]);
        assert!(vanished.delivered.is_empty());
        assert!(vanished.blocked.unwrap().contains("no artifact"));
        assert_eq!(result(&["gone-1"]).outcome, agent::QueueOutcome::Cancelled);
        assert_eq!(
            result(&["bad-1"]).outcome,
            agent::QueueOutcome::PossiblySubmitted
        );
        assert_eq!(result(&["wait-1"]).outcome, agent::QueueOutcome::Pending);
        assert_eq!(result(&["done-1"]).outcome, agent::QueueOutcome::Delivered);
        // Precedence: unknown beats a wait, and a drain that delivered
        // something beside a cancellation still lists the cancellation.
        assert_eq!(
            result(&["wait-1", "never-1"]).outcome,
            agent::QueueOutcome::Unknown
        );
        let mixed = result(&["done-1", "gone-1"]);
        assert_eq!(mixed.outcome, agent::QueueOutcome::Delivered);
        assert_eq!(mixed.cancelled, ["gone-1"]);

        // #3091 review: the chat form fell through to Pending with
        // still_queued for a vanished input, so a reminder counted
        // it typed. Only a held input is pending now.
        let chat = |id: &str| chat_send_outcome("lead", id, &dir, result(&[id]));
        let unknown = chat("never-1").unwrap_err();
        assert!(matches!(unknown, AgentError::Unknown(_)), "{unknown:?}");
        assert_eq!(unknown.outcome(), Some(agent::QueueOutcome::Unknown));
        assert!(!unknown.still_queued());
        assert!(!unknown.safe_to_retry(), "vanished is not safely retryable");
        assert_eq!(unknown.exit_code(), 1);
        assert!(
            unknown.to_string().contains("no readable artifact"),
            "{unknown}"
        );
        let cancelled = chat("gone-1").unwrap_err();
        assert!(
            matches!(cancelled, AgentError::Cancelled(_)),
            "{cancelled:?}"
        );
        assert!(!cancelled.still_queued() && !cancelled.safe_to_retry());
        assert_eq!(cancelled.exit_code(), 65);
        let pending = chat("wait-1").unwrap_err();
        assert!(matches!(pending, AgentError::Pending(_)), "{pending:?}");
        assert!(pending.still_queued());
        assert!(matches!(
            chat("bad-1").unwrap_err(),
            AgentError::PossiblySubmitted(_)
        ));
        assert_eq!(chat("done-1").unwrap().delivered, ["done-1"]);
        // #3091 review: a queue that cannot be read is unknown, not
        // pending. The same ID in two phases past the settled looks,
        // and an artifact naming another ID, both keep their error.
        plant("processed", "twice-1");
        plant("inbox.v2", "twice-1");
        agent::atomic_json(
            &dir.join("inbox.v2/torn-1.json"),
            &json!({"id": "someone-else", "text": "x"}),
        )
        .unwrap();
        for id in ["twice-1", "torn-1"] {
            let damaged = result(&[id]);
            assert_eq!(damaged.outcome, agent::QueueOutcome::Unknown, "{id}");
            assert!(damaged.pending.is_empty(), "{id}");
            assert!(
                damaged
                    .blocked
                    .as_deref()
                    .is_some_and(|why| why.contains("could not be read")),
                "{id}: {:?}",
                damaged.blocked
            );
            let unknown = chat(id).unwrap_err();
            assert!(
                matches!(unknown, AgentError::Unknown(_)),
                "{id}: {unknown:?}"
            );
            assert!(!unknown.still_queued(), "{id} is not still queued");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_socket_wait_returns_when_a_late_socket_opens() {
        // #2742: the fake wrapper opens its socket only when this test
        // releases it, so the wait is driven by that event, never by a
        // sleep budget; a short wall-clock deadline would fail it first.
        let dir =
            std::env::temp_dir().join(format!("agentctl-ctlsocket-late-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let socket = hcontrol::socket_path(&dir);
        let (release, released) = std::sync::mpsc::channel::<()>();
        let server_dir = dir.clone();
        let server = std::thread::spawn(move || {
            released.recv().unwrap();
            let (sender, receiver) = hcontrol::channel();
            hcontrol::serve(&hcontrol::socket_path(&server_dir), sender, |request| {
                request
            })
            .unwrap();
            let request = receiver.recv().unwrap();
            request.reply.send(json!({"ok": true})).unwrap();
        });
        let wait_socket = socket.clone();
        let waiter = std::thread::spawn(move || {
            wait_for_control_socket(
                &wait_socket,
                "the fake wrapper",
                "stop it",
                || None,
                Duration::from_secs(60),
                None,
                || None,
            )
        });
        std::thread::sleep(Duration::from_millis(400));
        assert!(
            !waiter.is_finished(),
            "the wait gave up before the socket opened"
        );
        release.send(()).unwrap();
        waiter.join().unwrap().unwrap();
        server.join().unwrap();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_socket_wait_names_a_wrapper_that_exits_first() {
        // #2742: a wrapper that exits before opening its socket is refused
        // at once, by name, with its exit status and the tail of its log.
        let dir =
            std::env::temp_dir().join(format!("agentctl-ctlsocket-exits-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("headless.log");
        fs::write(&log_path, "wrapper starting\nboom: cannot start\n").unwrap();
        let socket = hcontrol::socket_path(&dir);
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 3"])
            .spawn()
            .unwrap();
        let pid = child.id();
        let error = wait_for_control_socket(
            &socket,
            "the fake wrapper",
            "stop it",
            move || Some(pid),
            Duration::from_secs(60),
            None,
            || wrapper_exit(&mut child, pid, &log_path),
        )
        .unwrap_err();
        let named = error.to_string();
        assert!(named.contains(&format!("pid {pid}")), "{named}");
        assert!(named.contains("exit status: 3"), "{named}");
        assert!(named.contains("boom: cannot start"), "{named}");
        let _ = fs::remove_dir_all(&dir);
    }

    /// A fake wrapper answering status as pid 222: bound synchronously, so a
    /// probe can never see an absent socket. Counts its answers.
    fn serve_as_pid(
        dir: &Path,
    ) -> (
        std::thread::JoinHandle<()>,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let (sender, receiver) = hcontrol::channel();
        hcontrol::serve(&hcontrol::socket_path(dir), sender, |request| request).unwrap();
        let answered = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = std::sync::Arc::clone(&answered);
        let server = std::thread::spawn(move || {
            while let Ok(request) = receiver.recv() {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = request.reply.send(json!({"ok": true, "wrapper_pid": 222}));
            }
        });
        (server, answered)
    }

    #[test]
    fn control_socket_wait_accepts_a_restarted_wrappers_new_pid() {
        // #2742 MUST-1: a unit's first wrapper exits and systemd restarts it;
        // the healthy second wrapper answers from its new main pid, which
        // the wait must accept instead of holding the stale first pid.
        let dir =
            std::env::temp_dir().join(format!("agentctl-ctlsocket-restart-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (server, _answered) = serve_as_pid(&dir);
        let socket = hcontrol::socket_path(&dir);
        let reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&reads);
        let answer = wait_for_control_socket(
            &socket,
            "the fake unit",
            "stop it",
            move || {
                if counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0 {
                    Some(111)
                } else {
                    Some(222)
                }
            },
            Duration::from_secs(60),
            None,
            || None,
        )
        .unwrap();
        assert_eq!(answer["wrapper_pid"], 222);
        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_socket_wait_refuses_a_foreign_pid() {
        let dir =
            std::env::temp_dir().join(format!("agentctl-ctlsocket-foreign-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let (server, answered) = serve_as_pid(&dir);
        let socket = hcontrol::socket_path(&dir);
        // The exit check fires only once the foreign answer was really seen,
        // so this passes only if that answer was refused as a pid mismatch.
        // Expected pid 0 accepts nothing, as in a systemd restart window.
        let error = wait_for_control_socket(
            &socket,
            "the fake unit",
            "stop it",
            || Some(0),
            Duration::from_secs(60),
            None,
            || {
                (answered.load(std::sync::atomic::Ordering::SeqCst) > 0)
                    .then(|| "the wrapper is gone".to_owned())
            },
        )
        .unwrap_err();
        assert!(error.to_string().contains("the wrapper is gone"), "{error}");
        assert!(answered.load(std::sync::atomic::Ordering::SeqCst) > 0);
        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_launch_barrier_holds_lifecycle_until_the_wrapper_holds_its_own_lock() {
        // #3328 review: two launches that both judged a lane dead used
        // to meet nowhere, because the lifecycle lock went down before
        // the unit was written and restarted. The wait now holds it
        // while the socket stays silent, and gives it back as soon as
        // `headless.lock` stands held — before the socket answers, so
        // the spawn hook isn't starved either.
        let dir =
            std::env::temp_dir().join(format!("agentctl-ctlsocket-barrier-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let lifecycle_path = dir.join("lead.lock");
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lifecycle_path)
            .unwrap();
        file.try_lock_exclusive().unwrap();
        let mut files = HeldLocks::default();
        files.push(file);
        let lock = LifecycleLock { _files: files };
        let lock_file = dir.join(wrapper::LOCK_FILE);
        let probes = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = std::sync::Arc::clone(&probes);
        let socket = hcontrol::socket_path(&dir);
        let waiter = std::thread::spawn(move || {
            wait_for_control_socket(
                &socket,
                "the fake wrapper",
                "stop it",
                || None,
                Duration::from_secs(120),
                Some((lock, lock_file)),
                move || {
                    counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    None
                },
            )
        });
        // Every step waits on the condition itself, with a generous
        // backstop, because a loaded host is exactly when these probes
        // take longest. Nothing here sleeps a window into being.
        let until = |what: &str, condition: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(60);
            while !condition() {
                assert!(Instant::now() < deadline, "{what} never happened");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        until("a silent probe", &|| {
            probes.load(std::sync::atomic::Ordering::SeqCst) > 0
        });
        assert!(
            crate::lock_wait::holder_of(&lifecycle_path).is_some(),
            "the wait gave the lifecycle lock back beside a silent socket"
        );

        // The wrapper claims its lock, well before it serves anything,
        // as `wrapper::run` does after the slot proof.
        let held = wrapper::try_lock(&dir).unwrap().expect("headless lock");
        until("the barrier to open", &|| {
            crate::lock_wait::holder_of(&lifecycle_path).is_none()
        });
        assert!(
            !waiter.is_finished(),
            "the wait ended before the socket answered"
        );

        let (sender, receiver) = hcontrol::channel();
        hcontrol::serve(&hcontrol::socket_path(&dir), sender, |request| request).unwrap();
        std::thread::spawn(move || {
            while let Ok(request) = receiver.recv() {
                let _ = request.reply.send(json!({"ok": true}));
            }
        });
        waiter.join().unwrap().unwrap();
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_hang_backstop_is_minutes_not_a_startup_deadline() {
        assert!(CONTROL_SOCKET_BACKSTOP >= Duration::from_secs(60));
    }

    #[test]
    fn an_inactive_systemd_unit_counts_as_exited_with_its_status() {
        // #2742 MUST: a wrapper that exits 0 honoring a recorded stop leaves
        // its Restart=on-failure unit inactive; that is terminal, not a hang.
        // The decision itself reads no journal; the caller appends the tail.
        let named = systemd_exit("agentctl-headless-x.service", "inactive", "success", "0")
            .expect("inactive is terminal");
        assert!(named.contains("inactive"), "{named}");
        assert!(named.contains("ExecMainStatus=0"), "{named}");
        let named = systemd_exit("agentctl-headless-x.service", "failed", "exit-code", "3")
            .expect("failed is terminal");
        assert!(named.contains("ExecMainStatus=3"), "{named}");
        assert!(systemd_exit("agentctl-headless-x.service", "active", "success", "0").is_none());
        assert!(
            systemd_exit("agentctl-headless-x.service", "activating", "success", "0").is_none()
        );
    }

    #[test]
    fn the_log_tail_is_bounded_masked_and_lossy() {
        let dir =
            std::env::temp_dir().join(format!("agentctl-ctlsocket-tail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let log_path = dir.join("headless.log");
        let mut bytes = b"token=abc123secret\n".to_vec();
        bytes.extend_from_slice(&[0xff, 0xfe]);
        bytes.extend_from_slice(b" after bad bytes\nlast line\n");
        fs::write(&log_path, bytes).unwrap();
        let tail = log_tail(&log_path);
        assert!(!tail.contains("abc123secret"), "{tail}");
        assert!(tail.contains("last line"), "{tail}");
        // The 8 KiB window boundary falls inside `token=`: the partial first
        // line of the window is dropped, so its unmasked fragment (the
        // keyword is cut, the value is not whole enough to mask) never shows.
        // Window lines: the partial, one long filler line, the last line.
        let mut big = vec![b'x'; 99];
        big.push(b'\n');
        big.extend_from_slice(b"token=s3cr3tvalue\n");
        big.extend(std::iter::repeat_n(b'y', 8170));
        big.push(b'\n');
        big.extend_from_slice(b"last line\n");
        assert_eq!(big.len(), 8299);
        fs::write(&log_path, big).unwrap();
        let tail = log_tail(&log_path);
        assert!(!tail.contains("cr3tvalue"), "{tail}");
        assert!(tail.contains("last line"), "{tail}");
        assert_eq!(text_tail("", "(no journal lines)"), "(no journal lines)");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_journal_keeps_its_stderr_and_the_recorded_refusal() {
        // #3194 headless-session-writers: journalctl answered "No journal
        // files were opened due to insufficient permissions" on stderr,
        // the tail kept stdout alone, and the operator saw "(no journal
        // lines)" for a unit that had refused five times.
        let dir =
            std::env::temp_dir().join(format!("agentctl-journal-refusal-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let denied = "No journal files were opened due to insufficient permissions.\n";
        // Nothing recorded yet: the permission error still reaches the
        // operator instead of an empty journal.
        let tail = journal_tail_text("", denied, &dir);
        assert!(tail.contains("(no journal lines)"), "{tail}");
        assert!(tail.contains("insufficient permissions"), "{tail}");
        fs::write(
            dir.join(wrapper::REFUSAL_FILE),
            json!({
                "schema": "agentctl-headless-refusal/v1",
                "reason": "process(es) 4073365 (claude) already run Claude Code on session \
                           87014219-4d69-4ba0-9eff-4890f8947392 of lead; refusing a second writer",
                "writers": [{"pid": 4073365, "program": "claude"}],
            })
            .to_string(),
        )
        .unwrap();
        let tail = journal_tail_text("", denied, &dir);
        assert!(tail.contains("insufficient permissions"), "{tail}");
        assert!(
            tail.contains("4073365 (claude)")
                && tail.contains("refusing a second writer")
                && tail.contains(wrapper::REFUSAL_FILE),
            "{tail}"
        );
        // A readable journal is the fuller record and stands on its own,
        // with journalctl's stderr still beside it.
        let tail = journal_tail_text("wrapper starting\nboom\n", "a warning\n", &dir);
        assert!(tail.contains("boom"), "{tail}");
        assert!(tail.contains("journalctl said: a warning"), "{tail}");
        assert!(!tail.contains("second writer"), "{tail}");
        // Damage at the refusal's path is no refusal, never a reason
        // invented from its bytes.
        fs::write(dir.join(wrapper::REFUSAL_FILE), "{not json").unwrap();
        let tail = journal_tail_text("", denied, &dir);
        assert!(tail.contains("insufficient permissions"), "{tail}");
        assert!(!tail.contains("not json"), "{tail}");
        let _ = fs::remove_dir_all(&dir);
    }
    #[test]
    fn a_control_refusal_keeps_its_class_turn_and_harness_code() {
        // #3091 review: the socket preserved all of it and the CLI
        // kept the prose alone.
        let answer = json!({"ok": false, "class": "interrupt_refused",
            "turn_id": "t-9", "error": "interrupt refused by the host",
            "harness_error": {"code": -32000, "message": "refused",
                              "data": {"kind": "interrupted"}}});
        let shown = control_error("lead", "interrupt", &answer);
        for kept in [
            "class=interrupt_refused",
            "turn=t-9",
            "harness_code=-32000",
            "harness_kind=interrupted",
        ] {
            assert!(shown.contains(kept), "{shown}");
        }
        let bare = control_error("lead", "status", &json!({"ok": false, "error": "nope"}));
        assert_eq!(bare, "lead: the wrapper refused status: nope");
    }

    #[test]
    fn no_systemctl_launches_detached_and_a_silent_manager_still_refuses() {
        // #3402. The absent tool and the transient manager are the
        // whole distinction, so both directions are pinned here
        // rather than only the one a clean environment can show.
        assert_eq!(resolve_detached(false, false, true, false), Ok(true));
        assert_eq!(resolve_detached(false, false, false, true), Ok(false));
        assert_eq!(resolve_detached(true, false, false, true), Ok(true));
        let silent = resolve_detached(false, false, false, false).unwrap_err();
        assert!(
            silent.contains("no systemd user manager answers"),
            "{silent}"
        );
        let agy = resolve_detached(false, true, true, false).unwrap_err();
        assert!(agy.contains("requires systemd supervision"), "{agy}");
    }

    #[test]
    fn a_unit_relaunch_restarts_and_names_a_refusal() {
        // #3328 review: start (and enable --now) no-ops beside a main
        // process still joining a slot-owner bind, so every relaunch
        // path goes through this one restart.
        use std::os::unix::fs::PermissionsExt as _;
        let dir = std::env::temp_dir().join(format!(
            "agentctl-unit-restart-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let log = dir.join("calls");
        let fake = dir.join("systemctl");
        fs::write(
            &fake,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {:?}\nif [ -e {:?} ]; then echo 'unit is masked' >&2; exit 5; fi\n",
                log.display().to_string(),
                dir.join("refuse").display().to_string()
            ),
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let program = fake.display().to_string();
        restart_unit_with(
            &program,
            "agentctl-headless-lead.service",
            Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&log).unwrap(),
            "--user restart agentctl-headless-lead.service\n"
        );
        fs::write(dir.join("refuse"), "").unwrap();
        let error = restart_unit_with(
            &program,
            "agentctl-headless-lead.service",
            Duration::from_secs(5),
        )
        .unwrap_err();
        assert_eq!(error, "unit is masked");
        // The bound spends the unit's whole stop timeout and more.
        assert!(UNIT_RESTART_TIMEOUT > Duration::from_secs(120));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slotted_lane_refuses_a_mount_view_by_name() {
        // #3328 review: setsid keeps the caller's namespace and so
        // does standing there yourself, so only the unit launches a
        // slotted lane from inside a box. Each form names its own
        // remedy, since dropping --detached means nothing to a
        // wrapper somebody ran by hand.
        for caller in [
            crate::relay::BoxKind::Coordinator,
            crate::relay::BoxKind::Slot,
        ] {
            for (form, remedy) in [
                (SlotLaunchForm::Detached, "drop --detached"),
                (SlotLaunchForm::Direct, "systemd user unit"),
                (SlotLaunchForm::Takeover, "handback lead"),
            ] {
                let refusal = mount_view_slot_refusal("lead", Some("lane1"), Some(caller), form)
                    .expect("refused");
                assert!(refusal.contains("lane1"), "{refusal}");
                assert!(refusal.contains(remedy), "{refusal}");
                assert!(refusal.contains("mount view"), "{refusal}");
            }
            let detached = mount_view_slot_refusal(
                "lead",
                Some("lane1"),
                Some(caller),
                SlotLaunchForm::Detached,
            )
            .expect("refused");
            assert!(
                detached.contains("install-units --headless lead"),
                "{detached}"
            );
            let direct = mount_view_slot_refusal(
                "lead",
                Some("lane1"),
                Some(caller),
                SlotLaunchForm::Direct,
            )
            .expect("refused");
            assert!(
                direct.contains("install-units --headless lead") && !direct.contains("setsid"),
                "{direct}"
            );
        }
        // The host and a cgroup caller built no view; a slotless lane
        // keeps the launch it always had.
        assert!(
            mount_view_slot_refusal("lead", Some("lane1"), None, SlotLaunchForm::Direct).is_none()
        );
        assert!(mount_view_slot_refusal(
            "lead",
            None,
            Some(crate::relay::BoxKind::Coordinator),
            SlotLaunchForm::Direct
        )
        .is_none());
        assert!(mount_view_slot_refusal(
            "lead",
            Some(""),
            Some(crate::relay::BoxKind::Coordinator),
            SlotLaunchForm::Direct
        )
        .is_none());
    }

    #[test]
    fn a_harness_override_belonging_to_another_harness_refuses() {
        // #3328 review: the flag keeps its name, so belonging is the
        // check. A renamed copy proves nothing and stays allowed.
        let muse = Path::new("/opt/bin/muse");
        assert!(harness_binary_refusal("muse", muse, muse).is_none());
        assert!(harness_binary_refusal("muse", muse, Path::new("/opt/muse/muse.real")).is_none());
        let refusal = harness_binary_refusal(
            "muse",
            Path::new("/opt/bin/claude"),
            Path::new("/opt/bin/claude"),
        )
        .expect("refused");
        assert!(refusal.contains("claude binary"), "{refusal}");
        assert!(refusal.contains("records the muse"), "{refusal}");
        // A symlink named for one harness that lands on another's
        // binary refuses on the canonical spelling.
        assert!(harness_binary_refusal(
            "pi",
            Path::new("/opt/bin/pi"),
            Path::new("/opt/bin/claude")
        )
        .is_some());
        assert!(harness_binary_refusal(
            "claude",
            Path::new("/opt/bin/pi"),
            Path::new("/opt/bin/pi")
        )
        .is_some());
        assert!(harness_binary_refusal(
            "muse",
            Path::new("/opt/bin/my-harness"),
            Path::new("/opt/bin/my-harness")
        )
        .is_none());
    }

    #[test]
    fn masked_paths_refuse_a_claude_slot_and_nothing_else() {
        let masked = vec!["/off/limits".to_owned()];
        let refusal = masked_slot_refusal("claude", true, &masked).expect("refused");
        assert!(refusal.contains("user namespace"), "{refusal}");
        assert!(masked_slot_refusal("claude", true, &[]).is_none());
        assert!(masked_slot_refusal("claude", false, &masked).is_none());
        assert!(masked_slot_refusal("muse", true, &masked).is_none());
        // Codex refuses outright, slotted or not (#1233).
        assert!(masked_slot_refusal("codex", true, &masked).is_some());
        assert!(masked_slot_refusal("codex", false, &masked).is_some());
        assert!(masked_slot_refusal("codex", false, &[]).is_none());
        // Approvals-on is a nonzero timeout, and the refusal names it.
        assert!(codex_approvals_refusal(0, "the profile").is_none());
        let refusal = codex_approvals_refusal(600, "the registry default").unwrap();
        assert!(refusal.contains("approval_timeout_s=600"), "{refusal}");
        assert!(refusal.contains("registry default"), "{refusal}");
    }

    #[test]
    fn the_wrapper_keeps_a_pinned_update_owed_instead_of_writing_it() {
        use wrapper::Hooks as _;
        let fixture = crate::subagents::tests::Fixture::new();
        let manager = fixture.manager();
        manager
            .start_headless(
                "cx",
                &fixture.root,
                HeadlessStart {
                    harness: "codex".to_owned(),
                    arguments: vec!["--dangerously-bypass-approvals-and-sandbox".to_owned()],
                    reasoning_effort: Some("high".to_owned()),
                    launch: false,
                    ..HeadlessStart::default()
                },
            )
            .unwrap();
        let token = manager.read_record("cx").unwrap().token;
        crate::subagents::coordination::write_departure(
            &fixture.root.join("registry"),
            "cx",
            &token,
        )
        .unwrap();
        let path = fixture.root.join("registry/agents/cx/agent.json");
        let before = fs::read(&path).unwrap();
        let hooks = RecordIdentity {
            manager: &manager,
            name: "cx".to_owned(),
            token,
            slot_binds: None,
            slot_bind_sent: Mutex::new(None),
        };
        let session = "0b7c9a2e-1f3d-4c5b-8a69-2d4e6f8a0b1c";
        // Transient, not a mismatch and not success: the wrapper
        // logs it and keeps the retry.
        let Err(wrapper::SessionPersistError::Transient(message)) =
            hooks.session_discovered(session)
        else {
            panic!("a pinned record took the discovered session");
        };
        assert!(
            message.contains("the record update was skipped") && message.contains("departing"),
            "{message}"
        );
        let error = hooks.harness_spawned(1).unwrap_err();
        assert!(error.contains("the record update was skipped"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        fs::remove_dir_all(fixture.root.join("registry/departures")).unwrap();
        hooks.session_discovered(session).unwrap();
        let record = manager.read_record("cx").unwrap();
        assert_eq!(record.headless_session().unwrap(), session);
        assert!(!record.headless_session_pending());
    }
}
