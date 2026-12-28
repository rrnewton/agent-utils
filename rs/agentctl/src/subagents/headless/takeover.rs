//! `agentctl takeover NAME` and `agentctl handback NAME` (`#591 headless-takeover`): moving a
//! headless agent's session to an interactive Claude Code in a Herdr tab and back.
//!
//! One session must never have two writers. A writer is any process whose command line runs
//! Claude Code on the session (`--resume SESSION` or `--session-id SESSION`); that is checked
//! directly ([`wrapper::session_processes`]), because a launcher can exit while the real harness
//! it started keeps the session open. The guards:
//!
//! - **The takeover mark** in the record (`headless.takeover`) is written before the wrapper is
//!   asked to stop and removed only by `handback`. A wrapper exits 0 at once while it is set
//!   (so a supervisor does not loop), and `stop` refuses.
//! - **The wrapper holds deliveries** while `takeover` waits for the running turn to end, so no
//!   new turn starts between that check and the stop.
//! - **`takeover-hold`**, the tab's command, holds `headless.lock` while the interactive harness
//!   runs, refuses to start one while any writer of the session lives, and when it exits ends
//!   everything left of it (its process group, then any writer of the session) before it
//!   records `lifecycle.released` and releases the lock. The holder itself stays outside a
//!   recorded slot (`#3328 headless-slot-box`) and boxes only the interactive child, through
//!   the same `wrkslots run` argv the wrapper uses; a slot it cannot re-prove refuses the
//!   session rather than running a human-driven harness unboxed.
//! - **The wrapper** refuses to start beside a writer of the session, and when its own harness
//!   exits it ends the rest of that harness's process group and any writer left in its own
//!   Linux session ([`wrapper::own_session_writers`]); a writer in another session, or one
//!   another live record pins, is never signalled (`#778 agentctl-stop-kills-caller`).
//! - **`handback`** refuses while a takeover is still stopping the wrapper or a wrapper answers,
//!   ends the interactive session's writers (SIGTERM, then SIGKILL after half its wait), and
//!   starts the wrapper only once no writer is left and the lock is free.

use serde_json::Map;

use super::*;

/// Schema of the takeover mark.
pub(super) const TAKEOVER_SCHEMA: &str = "agentctl-headless-takeover/v1";
/// How long `takeover` waits for the tab's holder to start the interactive harness.
const HOLD_START: Duration = Duration::from_secs(30);
/// The same wait for a slotted lane (#3328): the holder re-proves the slot first, and the slot
/// manager's answer alone is bounded at 60 seconds, so the ordinary wait could give up on a
/// holder that then starts the session anyway.
const HOLD_START_SLOTTED: Duration = Duration::from_secs(90);

/// Options of `agentctl takeover`.
#[derive(Clone, Debug)]
pub struct TakeoverOptions {
    /// Herdr workspace for the new tab; the caller's own (`HERDR_WORKSPACE_ID`) otherwise.
    pub workspace: Option<String>,
    /// Interrupt a running turn instead of waiting for it to end.
    pub interrupt: bool,
    /// Longest wait for the running turn to end.
    pub wait: Duration,
    /// Claude Code executable for the interactive session; by default the one the wrapper ran,
    /// else `claude` on the pane's PATH.
    pub claude_bin: Option<PathBuf>,
}

/// The takeover mark of a record, when it has one.
pub(super) fn takeover_marker(record: &AgentRecord) -> Option<&Value> {
    record
        .extra
        .get("headless")
        .and_then(|spec| spec.get("takeover"))
        .filter(|marker| marker["schema"] == TAKEOVER_SCHEMA)
}

/// Whether a takeover is over and only waits for `handback`: its holder recorded the end or a
/// failure, or the holder is gone without recording either.
pub(super) fn takeover_needs_handback(marker: &Value) -> bool {
    match marker["state"].as_str() {
        Some("ended" | "failed") => true,
        Some("starting" | "interactive") => marker
            .get("holder_identity")
            .and_then(|identity| {
                serde_json::from_value::<agent_queue::identity::ProcessIdentity>(identity.clone())
                    .ok()
            })
            .is_some_and(|identity| {
                agent_queue::identity::liveness(&identity)
                    == agent_queue::identity::ProcessLiveness::Dead
            }),
        _ => false,
    }
}

pub(super) fn set_marker(record: &mut AgentRecord, marker: Option<Value>) {
    if let Some(spec) = record
        .extra
        .get_mut("headless")
        .and_then(Value::as_object_mut)
    {
        match marker {
            Some(marker) => {
                spec.insert("takeover".to_owned(), marker);
            }
            None => {
                spec.remove("takeover");
            }
        }
    }
}

/// The systemd user unit a process runs in, from its cgroup, when it is a headless unit.
pub(super) fn systemd_unit(pid: u64) -> Option<String> {
    let cgroup = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    cgroup
        .lines()
        .flat_map(|line| line.rsplit('/'))
        .find(|part| part.starts_with("agentctl-headless-") && part.ends_with(".service"))
        .map(str::to_owned)
}

/// One variable of a process's environment.
fn environment_of(pid: u64, name: &str) -> Option<String> {
    let environ = fs::read(format!("/proc/{pid}/environ")).ok()?;
    let prefix = format!("{name}=");
    environ
        .split(|byte| *byte == 0)
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .find_map(|entry| entry.strip_prefix(&prefix).map(str::to_owned))
}

/// The Claude Code executable a wrapper-spawned harness command line names, when it names
/// one by absolute path.
///
/// A boxed harness keeps its pid through every exec (#3328), so once it stands in the box
/// `argv[0]` is Claude Code again. While the box is still being entered it isn't: the same
/// pid is `env`, `bash` running the engine resolver, the slot manager, its userns
/// helper, or — when the user manager's D-Bus API was unavailable and `wrkslots run` fell
/// back to `systemd-run --scope` — a monitor that never execs the harness at all. Every one
/// of those spells the command it is about to run after a `--`, so the harness is the word
/// after the last `--` before the session flag, and the caller's own arguments (which follow
/// the session, and may hold a `--` of their own) can't be mistaken for it.
///
/// What stands there still has to look like the wrapper's launch — the protocol's `-p`
/// first, then this session — or nothing is inferred and the pane's `claude` is used. That
/// check is what refuses a mask namespace's `unshare … sh -c …`, a launcher script an
/// interpreter hasn't execed past yet, and any box prefix a later wrkslots spells in a way
/// this reading doesn't know, without enumerating anybody's program names.
fn inferred_claude_bin(argv: &[String], session: &str) -> Option<PathBuf> {
    let session_at = argv.iter().enumerate().position(|(at, argument)| {
        (matches!(argument.as_str(), "--resume" | "--session-id")
            && argv.get(at + 1).is_some_and(|value| value == session))
            || ["--resume=", "--session-id="]
                .iter()
                .any(|flag| argument.strip_prefix(flag) == Some(session))
    })?;
    let start = argv[..session_at]
        .iter()
        .rposition(|argument| argument == "--")
        .map_or(0, |separator| separator + 1);
    if argv.get(start + 1).map(String::as_str) != Some("-p") || start >= session_at {
        return None;
    }
    let program = PathBuf::from(argv.get(start)?);
    program.is_absolute().then_some(program)
}

/// The record's harness arguments for an interactive session: the wrapper's
/// `--permission-prompts` choice is dropped, since a human is there to answer.
fn interactive_arguments(arguments: &[String]) -> Vec<String> {
    let mut kept = Vec::new();
    let mut skip = false;
    for argument in arguments {
        if skip {
            skip = false;
            continue;
        }
        if argument == "--permission-prompts" {
            skip = true;
            continue;
        }
        if argument.starts_with("--permission-prompts=") {
            continue;
        }
        kept.push(argument.clone());
    }
    kept
}

pub(super) fn now_seconds() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |elapsed| elapsed.as_secs_f64())
}

/// A line on standard error that never panics, even when the tab's terminal is gone.
fn note(message: &str) {
    let _ = std::io::Write::write_all(
        &mut std::io::stderr(),
        format!("agentctl: {message}\n").as_bytes(),
    );
}

/// Why stopping the wrapper failed, and whether it had already been asked to stop.
pub(super) struct StopFailure {
    pub(super) stop_requested: bool,
    pub(super) error: AgentError,
}

fn stop_failure(stop_requested: bool, message: impl Into<String>) -> StopFailure {
    StopFailure {
        stop_requested,
        error: fail(message.into()),
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Change the takeover mark `marker_token` of the record `record_token` under the record
    /// lock (`None` clears it). Refuses when the record or the mark was replaced or cleared, so
    /// no step of one takeover can touch another's.
    pub(super) fn change_marker(
        &self,
        agent_name: &str,
        record_token: &str,
        marker_token: &str,
        change: impl FnOnce(&mut Map<String, Value>) -> bool,
    ) -> Result<()> {
        let lock = self.change_marker_locked(agent_name, record_token, marker_token, change)?;
        // The marker change is finished, and only handback needs
        // the lock held past it.
        drop(lock);
        Ok(())
    }

    /// [`Self::change_marker`], handing the lifecycle lock to the caller.
    ///
    /// Handback needs this form (#3328 review). It can't take the lock
    /// before the marker change, since that change takes it and flock
    /// isn't reentrant, and taking it again afterwards would leave a
    /// window with the mark gone and `headless.lock` still in hand: a
    /// stop that won that window would hold the lifecycle lock while it
    /// waited minutes for the headless one. One acquisition covers the
    /// clearing and the launch instead.
    fn change_marker_locked(
        &self,
        agent_name: &str,
        record_token: &str,
        marker_token: &str,
        change: impl FnOnce(&mut Map<String, Value>) -> bool,
    ) -> Result<LifecycleLock> {
        let lock = self.lock_with_runtime(
            agent_name,
            &agent::GraceRuntime::new(Duration::from_secs(10)),
        )?;
        let mut record = self.load(agent_name)?;
        if record.token != record_token {
            return Err(fail(format!("agent {agent_name:?} was replaced")));
        }
        let Some(mut marker) = takeover_marker(&record)
            .filter(|marker| marker["token"] == marker_token)
            .and_then(Value::as_object)
            .cloned()
        else {
            return Err(fail(format!(
                "the takeover mark of {agent_name:?} was cleared or replaced"
            )));
        };
        let keep = change(&mut marker);
        set_marker(&mut record, keep.then_some(Value::Object(marker)));
        self.save(&record)?;
        Ok(lock)
    }

    /// Record that the takeover `marker_token` failed, with why; `handback` recovers from it.
    fn mark_failed(&self, agent_name: &str, record_token: &str, marker_token: &str, cause: &str) {
        let _ = self.change_marker(agent_name, record_token, marker_token, |marker| {
            marker.insert("state".to_owned(), json!("failed"));
            marker.insert("cause".to_owned(), json!(cause));
            marker.insert("ended_at".to_owned(), json!(now_seconds()));
            true
        });
    }

    /// Stop a headless agent's wrapper at a turn boundary and open its session in an
    /// interactive Claude Code in a new Herdr tab.
    pub fn takeover_headless(&self, agent_name: &str, options: &TakeoverOptions) -> Result<Value> {
        let record = self.load(agent_name)?;
        self.refuse_beside_solo(&record.name, "takeover")?;
        if !record.is_headless() || record.lifecycle != "running" {
            return Err(fail(format!(
                "agent {agent_name:?} is not a running headless agent"
            )));
        }
        if record.harness != "claude" {
            // The holder runs Claude Code on the session, so another
            // harness has no takeover until it gets a holder of its
            // own. Say that, rather than reporting a missing Muse
            // Code transcript for a Pi or Muse session.
            return Err(fail(format!(
                "takeover opens a Claude Code session, and {agent_name:?} runs {:?};                  there is no interactive takeover for that harness yet",
                record.harness
            )));
        }
        if let Some(marker) = takeover_marker(&record) {
            return Err(fail(format!(
                "agent {agent_name:?} is already taken over (tab {}); use agentctl handback {agent_name}",
                marker["tab"].as_str().unwrap_or("?")
            )));
        }
        let session = record.headless_session()?;
        let workspace = options
            .workspace
            .clone()
            .or_else(|| self.inherited_workspace.clone())
            .ok_or_else(|| {
                fail("takeover needs a Herdr workspace for the tab: pass --workspace ID or run it inside Herdr")
            })?;
        // #3328: prove the recorded slot before the mark and the stop, so a slot that's
        // gone or unmounted refuses here with the wrapper still serving the lane. The
        // holder re-proves it in the tab, which is the answer that counts; this one only
        // keeps a takeover from dismantling a working lane on its way to that refusal.
        let slot = self.recorded_headless_slot(&record)?;
        if let Some(refusal) = masked_slot_refusal(
            &record.harness,
            slot.is_some(),
            &self.effective_masked_paths(&record),
        ) {
            return Err(fail(refusal));
        }
        let directory = self.directory(agent_name)?;
        let socket = hcontrol::socket_path(&directory);
        let status = hcontrol::request(&socket, &json!({"op": "status"}), CONTROL_TIMEOUT).ok();
        let wrapper_pid = status
            .as_ref()
            .and_then(|status| status["wrapper_pid"].as_u64());
        let harness_pid = status
            .as_ref()
            .and_then(|status| status["harness_pid"].as_u64());
        // The interactive session must find the same transcript: same working directory and the
        // wrapper's Claude Code configuration directory.
        let config_directory = wrapper_pid
            .and_then(|pid| environment_of(pid, "CLAUDE_CONFIG_DIR"))
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        let effective_config = config_directory
            .clone()
            .or_else(claude::config_directory)
            .ok_or_else(|| fail("cannot tell Claude Code's configuration directory"))?;
        let transcript =
            claude::transcript_path(Path::new(&record.cwd), &session, &effective_config);
        if !transcript.is_file() {
            return Err(fail(format!(
                "no Claude Code transcript for session {session} at {}; nothing to resume",
                transcript.display()
            )));
        }
        // The executable the wrapper started, when it named one by absolute path
        // ([`inferred_claude_bin`]; `/proc/PID/exe` could be an interpreter, and a boxed
        // harness is the slot manager until the box execs it); otherwise `claude`, which
        // the pane's PATH finds outside a box and the box's own environment finds inside.
        let claude_bin = options.claude_bin.clone().or_else(|| {
            harness_pid
                .and_then(|pid| fs::read(format!("/proc/{pid}/cmdline")).ok())
                .and_then(|cmdline| {
                    let argv: Option<Vec<String>> = cmdline
                        .split(|byte| *byte == 0)
                        .filter(|word| !word.is_empty())
                        .map(|word| std::str::from_utf8(word).ok().map(str::to_owned))
                        .collect();
                    inferred_claude_bin(&argv?, &session)
                })
        });
        let unit = wrapper_pid.and_then(systemd_unit);
        let token = claude::random_uuid().map_err(|error| fail(error.to_string()))?;
        let marker = json!({
            "schema": TAKEOVER_SCHEMA,
            "token": token,
            "state": "stopping",
            "since": now_seconds(),
            "systemd_unit": unit,
            "claude_config_dir": config_directory,
            "claude_bin": claude_bin,
            "workspace": workspace,
        });
        // The mark goes in first: from here no supervisor can start a wrapper.
        {
            let _lock = self.lock(agent_name)?;
            let mut current = self.load(agent_name)?;
            if current.token != record.token || takeover_marker(&current).is_some() {
                return Err(fail(format!(
                    "agent {agent_name:?} changed or was taken over meanwhile"
                )));
            }
            set_marker(&mut current, Some(marker));
            self.save(&current)?;
        }
        let stopped = match self.stop_wrapper_for_takeover(&directory, options) {
            Ok(stopped) => stopped,
            Err(failure) if !failure.stop_requested => {
                // The wrapper still serves the agent: undo the mark.
                let _ = self.change_marker(agent_name, &record.token, &token, |_| false);
                return Err(failure.error);
            }
            Err(failure) => {
                let cause = failure.error.to_string();
                self.mark_failed(agent_name, &record.token, &token, &cause);
                return Err(fail(format!(
                    "{cause}; {agent_name} stays marked taken over: run agentctl handback {agent_name} once its wrapper has exited"
                )));
            }
        };
        let writers = wrapper::session_processes(&session);
        if !writers.is_empty() {
            let cause = format!(
                "process(es) {writers:?} still run Claude Code on session {session} after the wrapper stopped"
            );
            self.mark_failed(agent_name, &record.token, &token, &cause);
            return Err(fail(format!(
                "{cause}; refusing a second writer. agentctl handback {agent_name} ends them and resumes headless"
            )));
        }
        let mut environment = vec![format!("AGENTCTL_AGENT={agent_name}")];
        if let Some(config) = &config_directory {
            environment.push(format!("CLAUDE_CONFIG_DIR={}", config.display()));
        }
        if let Some(slot) = &slot {
            // The manager that just proved the slot, whenever the lane
            // holds one (#3328 review). The holder re-proves it in a
            // Herdr pane that shares neither this shell's variable nor
            // necessarily its working directory, and a holder that had
            // to resolve the manager again could refuse, or ask a
            // different copy, after the wrapper was already stopped.
            // A configured manager travels too: the proof's answer is
            // the one the holder should check, not a fresh guess.
            environment.push(format!("{WRKSLOTS_BIN_ENV}={}", slot.wrkslots.display()));
        }
        let label = format!("{agent_name}-tui");
        let (tab, pane) = match self.client.create_tab_with_pane(
            &workspace,
            &label,
            &record.cwd,
            &environment,
        ) {
            Ok(created) => created,
            Err(error) => {
                let cause = format!("the takeover tab could not be created: {error}");
                self.mark_failed(agent_name, &record.token, &token, &cause);
                return Err(fail(format!(
                    "{cause}; the wrapper is stopped: run agentctl handback {agent_name} to resume headless"
                )));
            }
        };
        self.change_marker(agent_name, &record.token, &token, |marker| {
            marker.insert("tab".to_owned(), json!(tab));
            marker.insert("pane".to_owned(), json!(pane));
            marker.insert("state".to_owned(), json!("starting"));
            true
        })?;
        let executable = std::env::current_exe()
            .map_err(|error| fail(format!("locate this agentctl: {error}")))?;
        let mut arguments = vec![
            "--registry".to_owned(),
            self.registry.display().to_string(),
            "takeover-hold".to_owned(),
            agent_name.to_owned(),
            "--token".to_owned(),
            token.clone(),
        ];
        if let Some(bin) = &claude_bin {
            arguments.extend(["--claude-bin".to_owned(), bin.display().to_string()]);
        }
        let hold = self
            .client
            .start_pane_command(&pane, &executable, &arguments, HOLD_START)
            .map_err(|error| {
                fail(format!(
                    "the takeover tab {tab} did not start its holder: {error}; read the pane, then agentctl handback {agent_name}"
                ))
            })?;
        let wait = if slot.is_some() {
            HOLD_START_SLOTTED
        } else {
            HOLD_START
        };
        let deadline = Instant::now() + wait;
        let interactive = loop {
            let current = self.load(agent_name)?;
            let marker = takeover_marker(&current)
                .filter(|marker| marker["token"] == token)
                .cloned()
                .unwrap_or_default();
            match marker["state"].as_str() {
                Some("interactive") => break marker,
                Some("ended" | "failed") | None => {
                    return Err(fail(format!(
                        "the interactive session in tab {tab} did not run: {}; read the pane, then agentctl handback {agent_name}",
                        marker["cause"].as_str().unwrap_or("it exited at once")
                    )))
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                return Err(fail(format!(
                    "the interactive session in tab {tab} did not start within {} s; read the pane, then agentctl handback {agent_name}",
                    wait.as_secs()
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        Ok(json!({
            "name": agent_name,
            "session": session,
            "taken_over": true,
            "wrapper_stopped": stopped,
            "systemd_unit": unit,
            "tab": tab,
            "pane": pane,
            "holder_pid": hold.pid,
            "interactive_pid": interactive["interactive_identity"]["pid"],
            "slot": record.slot,
            "slot_isolation": record.slot_isolation,
            "transcript": transcript,
            "next": format!("agentctl handback {agent_name}"),
        }))
    }

    /// Hold the wrapper's deliveries, wait for the running turn to end (interrupting it when
    /// asked), then stop the wrapper and wait for it to release the headless lock. `false` when
    /// no wrapper was running.
    pub(super) fn stop_wrapper_for_takeover(
        &self,
        directory: &Path,
        options: &TakeoverOptions,
    ) -> std::result::Result<bool, StopFailure> {
        let socket = hcontrol::socket_path(directory);
        let ask = |op: &str| hcontrol::request(&socket, &json!({"op": op}), CONTROL_TIMEOUT);
        // A wrapper answers status and stop `ok`; a refusal is another
        // program on the socket, or a wrapper this build cannot prove,
        // and is named rather than held, watched for idleness or stopped
        // (#3041 headless-turnover-state-failures).
        let refused = |op: &str, answer: &Value| {
            stop_failure(
                false,
                format!(
                    "the wrapper refused {op}: {}",
                    answer["error"].as_str().unwrap_or("no reason given")
                ),
            )
        };
        match ask("status") {
            Err(hcontrol::ClientError::NotRunning(_)) => {
                // No wrapper: the lock must be free, or something else holds the session.
                return match wrapper::try_lock(directory) {
                    Ok(Some(_)) => Ok(false),
                    Ok(None) => Err(stop_failure(
                        false,
                        "the headless lock is held but no wrapper answers; refusing",
                    )),
                    Err(error) => Err(stop_failure(false, error.to_string())),
                };
            }
            Err(error) => {
                return Err(stop_failure(
                    false,
                    format!("the wrapper does not answer: {error}"),
                ))
            }
            Ok(answer) if answer["ok"] != true => return Err(refused("status", &answer)),
            Ok(_) => {}
        }
        // A release the wrapper did not take up is asked again, bounded:
        // it was certainly not run, and deliveries must not stay held
        // with nobody to release them (#3045). A claimed or answered one
        // stands as it is.
        let release_hold = |held: bool| {
            if held {
                for _ in 0..3 {
                    match ask("release") {
                        Ok(answer) if answer["retryable"] == true => {}
                        _ => break,
                    }
                }
            }
        };
        // A wrapper older than holds answers "unknown op"; it is then only
        // watched for idleness. Every other unheld answer refuses the
        // takeover instead of proceeding beside deliveries that may start:
        // a hold not run can be retried by the caller, and one taken up
        // without an answer is released first, since it may stand.
        let held = match ask("hold") {
            Ok(answer) if answer["ok"] == true => true,
            Ok(answer)
                if answer["error"]
                    .as_str()
                    .is_some_and(|error| error.starts_with("unknown op")) =>
            {
                false
            }
            Ok(answer) => {
                if hcontrol::may_have_applied(&answer) {
                    release_hold(true);
                }
                return Err(stop_failure(
                    false,
                    format!(
                        "the wrapper did not hold deliveries: {}",
                        answer["error"].as_str().unwrap_or("no reason given")
                    ),
                ));
            }
            Err(error) => {
                if matches!(error, hcontrol::ClientError::Unreachable(_)) {
                    release_hold(true);
                }
                return Err(stop_failure(
                    false,
                    format!("the wrapper did not hold deliveries: {error}"),
                ));
            }
        };
        let release = || release_hold(held);
        // An interrupt refusal is not the end of it (#3091 review):
        // Muse serve needs a started turn, so a written input the
        // harness holds can't be interrupted yet, and ignoring the
        // answer waited for that queued turn to run in full. The
        // loop below asks again, bounded, once a turn is running.
        let mut interrupt_done = !options.interrupt;
        let mut interrupt_refusal: Option<String> = None;
        let mut last_interrupt: Option<Instant> = None;
        let try_interrupt = |done: &mut bool, refusal: &mut Option<String>| {
            match ask("interrupt") {
                Ok(answer) if answer["ok"] == true => *done = true,
                Ok(answer) => {
                    *refusal = Some(
                        answer["error"]
                            .as_str()
                            .unwrap_or("no reason given")
                            .to_owned(),
                    );
                    // An outcome the harness may have applied is not
                    // asked again; the wait judges what it did.
                    if hcontrol::may_have_applied(&answer) {
                        *done = true;
                    }
                }
                Err(error) => *refusal = Some(error.to_string()),
            }
        };
        if options.interrupt {
            try_interrupt(&mut interrupt_done, &mut interrupt_refusal);
            last_interrupt = Some(Instant::now());
        }
        let deadline = Instant::now() + options.wait;
        loop {
            let status = match ask("status") {
                Ok(status) => status,
                Err(error) => {
                    release();
                    return Err(stop_failure(false, error.to_string()));
                }
            };
            if status["ok"] != true {
                release();
                return Err(refused("status", &status));
            }
            if status["busy"] != true && status["current"].is_null() {
                break;
            }
            if !interrupt_done
                && status["busy"] == true
                && last_interrupt.is_none_or(|at| at.elapsed() >= Duration::from_millis(500))
            {
                try_interrupt(&mut interrupt_done, &mut interrupt_refusal);
                last_interrupt = Some(Instant::now());
            }
            if Instant::now() >= deadline {
                release();
                return Err(stop_failure(
                    false,
                    format!(
                        "a turn is still running after {} s{}; {}",
                        options.wait.as_secs(),
                        interrupt_refusal
                            .as_ref()
                            .map_or_else(String::new, |refusal| {
                                format!(" (the interrupt was refused: {refusal})")
                            }),
                        if options.interrupt {
                            "pass a longer --wait"
                        } else {
                            "pass --interrupt, or a longer --wait"
                        }
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        match ask("stop") {
            Ok(answer) if answer["ok"] != true => {
                release();
                return Err(refused("stop", &answer));
            }
            Ok(_) => {}
            Err(error) => {
                release();
                return Err(stop_failure(
                    false,
                    format!("ask the wrapper to stop: {error}"),
                ));
            }
        }
        let deadline = Instant::now() + STOP_WAIT;
        loop {
            match wrapper::try_lock(directory) {
                Ok(Some(_)) => return Ok(true),
                Ok(None) => {}
                Err(error) => return Err(stop_failure(true, error.to_string())),
            }
            if Instant::now() >= deadline {
                return Err(stop_failure(
                    true,
                    format!(
                        "the wrapper still runs {} s after it was asked to stop",
                        STOP_WAIT.as_secs()
                    ),
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The tab's command during a takeover: hold the headless lock, run the interactive Claude
    /// Code on the agent's session in its own process group with the terminal, and when it
    /// exits end whatever is left of it, record the end, and release the lock. Returns the
    /// interactive harness's exit code.
    pub fn run_takeover_hold(
        &self,
        agent_name: &str,
        token: &str,
        claude_bin: Option<&Path>,
    ) -> Result<i32> {
        self.run_takeover_hold_from_box(agent_name, token, claude_bin, crate::relay::box_kind())
    }

    /// [`Self::run_takeover_hold`] with the caller's box named, as
    /// `run_headless_from_box` names its own (#3328 review).
    pub(crate) fn run_takeover_hold_from_box(
        &self,
        agent_name: &str,
        token: &str,
        claude_bin: Option<&Path>,
        caller_box: Option<crate::relay::BoxKind>,
    ) -> Result<i32> {
        let record = self.load(agent_name)?;
        if takeover_marker(&record).is_none_or(|marker| marker["token"] != token) {
            return Err(fail(format!(
                "agent {agent_name:?} has no takeover with this token"
            )));
        }
        let failed = |cause: String| -> AgentError {
            self.mark_failed(agent_name, &record.token, token, &cause);
            fail(cause)
        };
        // The setting may have come after `takeover` asked; the mark then says why.
        if let Some(reason) = crate::solo::refusal(&self.registry, &record.name, "takeover") {
            return Err(failed(reason));
        }
        let session = record.headless_session()?;
        let directory = self.directory(agent_name)?;
        let Some(lock) = wrapper::try_lock(&directory)? else {
            return Err(failed(
                "the headless lock is held: a wrapper or another takeover runs".to_owned(),
            ));
        };
        // This holder stands where a hand-run wrapper stands (#3328
        // review), so it meets the same mount-view guard, after the
        // lock and before the slot manager is asked anything. Herdr
        // starts the tab outside a box in the ordinary case; a holder
        // run by hand from inside one would keep that view, and a
        // cgroup lane's human-driven session would then see every slot
        // writable. Failing through `failed` leaves the mark saying
        // why, as an unprovable slot does.
        if let Some(refusal) = mount_view_slot_refusal(
            agent_name,
            record.slot.as_deref(),
            caller_box,
            SlotLaunchForm::Takeover,
        ) {
            return Err(failed(refusal));
        }
        // #3328 headless-slot-box: the holder stays out here, with the lock, the event log
        // and the record, and only the interactive child enters the slot. Running that
        // child directly would put a human-driven session on the host filesystem in
        // Herdr's cgroup, which is exactly what the slot was taken to prevent, so a slot
        // that can't be re-proved refuses the session outright — there's no unboxed form
        // of it to fall back to. The slot manager is the one the takeover
        // proved the slot with and put in this pane's environment
        // (`recorded_headless_slot` reads it first, then the record's pin
        // and the configuration), never this pane's PATH or login shell,
        // and the proof
        // runs before the writer scan below, since it can take a minute and the scan has
        // to be the last thing said before the child stands.
        let unboxed = |error: AgentError| {
            failed(format!(
                "{error}; refusing to run the interactive session of {agent_name:?} unboxed"
            ))
        };
        let slot = self.recorded_headless_slot(&record).map_err(unboxed)?;
        if let Some(refusal) = masked_slot_refusal(
            &record.harness,
            slot.is_some(),
            &self.effective_masked_paths(&record),
        ) {
            return Err(failed(refusal));
        }
        let program = claude_bin.map_or_else(|| PathBuf::from("claude"), Path::to_path_buf);
        let mut arguments = vec!["--resume".to_owned(), session.clone()];
        arguments.extend(interactive_arguments(&record.arguments));
        // The wrapper's own run argv, extra writable handoffs and all, so the holder can't
        // drift from what a wrapper launch would have been given. Claude Code's headless
        // slots are cgroup-only by policy, but nothing here assumes it: a namespace launch
        // would take the harness's runtime form, as `run-headless` takes it.
        let boxed = match &slot {
            Some(slot) => {
                let named = program.display().to_string();
                let named = if slot.isolation == "userns" {
                    self.namespace_harness_binary(&record.harness, &named)
                        .map_err(unboxed)?
                } else {
                    named
                };
                let mut inner = vec![named];
                inner.extend(arguments.iter().cloned());
                Some(
                    self.boxed_headless_command(&record, slot, inner)
                        .map_err(unboxed)?,
                )
            }
            None => None,
        };
        if let Some(pid) = wrapper::live_previous_harness(&directory) {
            return Err(failed(format!(
                "a harness of this session (pid {pid}) is still running; refusing a second writer"
            )));
        }
        let writers = wrapper::session_processes(&session);
        if !writers.is_empty() {
            return Err(failed(format!(
                "process(es) {writers:?} already run Claude Code on session {session}; refusing a second writer"
            )));
        }
        let mut writer = events::EventWriter::open(&events::directory(&directory), agent_name)
            .map_err(|error| failed(format!("open the event log: {error}")))?;
        writer.set_session(Some(session.clone()));
        let pane = record
            .extra
            .get("headless")
            .and_then(|spec| spec.get("takeover"))
            .cloned()
            .unwrap_or_default();
        writer
            .append(
                "lifecycle.takeover",
                None,
                json!({"tab": pane["tab"], "pane": pane["pane"], "holder_pid": std::process::id(),
                       "slot": slot.as_ref().map(|slot| slot.launch.slot.clone()),
                       "slot_isolation": slot.as_ref().map(|slot| slot.isolation.clone())}),
            )
            .map_err(|error| failed(error.to_string()))?;
        const JOB_SIGNALS: [libc::c_int; 7] = [
            libc::SIGINT,
            libc::SIGQUIT,
            libc::SIGTSTP,
            libc::SIGTTIN,
            libc::SIGTTOU,
            libc::SIGTERM,
            libc::SIGHUP,
        ];
        // An unslotted lane spawns the harness path as given; a slotted one spawns the slot
        // manager, which execs its way to the same harness in the box (#3328).
        let started = boxed
            .as_ref()
            .map_or_else(|| program.display().to_string(), |argv| argv[0].clone());
        let mut command = match &boxed {
            Some(argv) => {
                let mut command = std::process::Command::new(&argv[0]);
                command.args(&argv[1..]);
                command
            }
            None => {
                let mut command = std::process::Command::new(&program);
                command.args(&arguments);
                command
            }
        };
        command
            .env("AGENTCTL_AGENT", agent_name)
            .current_dir(&record.cwd);
        if boxed.is_some() {
            // As the wrapper's spawn does (#3328 review): a holder run
            // from a cgroup box carries that box's identity, and it
            // isn't this lane's. Claude's slots are cgroup-only, so no
            // userns refusal waits here today, but the box restamps its
            // own identity either way and none of the caller's should
            // reach the manager standing outside it.
            scrub_box_identity(&mut command);
        }
        // SAFETY: setpgid and signal are async-signal-safe and touch no memory of this process.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(&mut command, move || {
                // Its own process group, so that everything it starts can be ended with it.
                if libc::setpgid(0, 0) == -1 {
                    return Err(std::io::Error::last_os_error());
                }
                for signal in JOB_SIGNALS {
                    libc::signal(signal, libc::SIG_DFL);
                }
                Ok(())
            });
        }
        // The holder only waits: it survives the tab closing (SIGHUP) and a SIGTERM to the
        // session, so that it always ends what is left and records the end.
        // SAFETY: ignoring signals in this process changes no memory.
        unsafe {
            for signal in JOB_SIGNALS {
                libc::signal(signal, libc::SIG_IGN);
            }
        }
        let child = match command.spawn() {
            Ok(child) => child,
            Err(error) => {
                let cause = format!("could not start {started}: {error}");
                let _ = writer.append("lifecycle.released", None, json!({"cause": cause}));
                return Err(failed(cause));
            }
        };
        let pid = child.id();
        let group = pid as libc::pid_t;
        // Job control needs nothing new for a box (#3328). `wrkslots run` places this same
        // pid in the slot's scope and execs at every step from there, and neither moving a
        // cgroup nor execing changes a session, a process group or a controlling terminal,
        // so the group made in `pre_exec` above is the harness's group however long the box
        // takes to enter. Giving it the terminal now therefore covers the entry too, the
        // holder's ignored SIGTTOU still lets a background holder do it, and the wait below
        // resumes a child suspended mid-entry exactly as it resumes a suspended harness.
        // SAFETY: setpgid, isatty and tcsetpgrp change only kernel state of our own child, its
        // group and our terminal.
        let terminal = unsafe {
            libc::setpgid(group, group);
            libc::isatty(libc::STDIN_FILENO) == 1
        };
        if terminal {
            // SAFETY: as above; SIGTTOU is ignored, so a background holder may do this.
            unsafe {
                libc::tcsetpgrp(libc::STDIN_FILENO, group);
            }
        }
        wrapper::record_harness_file(&directory, pid);
        let holder_identity = agent_queue::identity::observe(u64::from(std::process::id()))
            .ok()
            .and_then(|live| serde_json::to_value(live.identity).ok());
        let interactive_identity = agent_queue::identity::observe(u64::from(pid))
            .ok()
            .and_then(|live| serde_json::to_value(live.identity).ok());
        // A record that cannot be updated now must not end the session: keep waiting.
        if let Err(error) = self.change_marker(agent_name, &record.token, token, |marker| {
            marker.insert("state".to_owned(), json!("interactive"));
            marker.insert("holder_identity".to_owned(), json!(holder_identity));
            marker.insert(
                "interactive_identity".to_owned(),
                json!(interactive_identity),
            );
            marker.insert("interactive_group".to_owned(), json!(pid));
            true
        }) {
            note(&format!(
                "could not record the interactive session: {error}"
            ));
        }
        // #3328: the interactive child owns the slot while it runs, so ownership doesn't
        // sit with the dead headless harness until handback and a cleanup can't read the
        // slot as free while a human works in it. The bind waits for the child to show the
        // slot's slice and then asks the slot manager, which can mean minutes under a busy
        // registry lock, so it runs beside the wait rather than in front of the terminal.
        // It starts after the mark above, because its outcome note re-reads the record and
        // must not write back a copy from before the session stood. The end is recorded
        // and the lock dropped inside the scope, before the join (#3328 review): a
        // transfer already asked of a busy slot manager can take minutes, and holding
        // the lock through it made handback time out on a session that had already
        // ended cleanly. `bind_stop` still ends a bind waiting for its slice within a
        // poll of the child's exit.
        let bind_stop = AtomicBool::new(false);
        let mut lock = Some(lock);
        let code = std::thread::scope(|scope| {
            if let Some(slot) = &slot {
                scope.spawn(|| {
                    self.bind_headless_slot_owner(agent_name, &record.token, slot, pid, &bind_stop);
                });
            }
            let mut code = None;
            loop {
                let mut status: libc::c_int = 0;
                // SAFETY: waitpid writes only into `status`.
                let waited = unsafe { libc::waitpid(group, &mut status, libc::WUNTRACED) };
                if waited == -1 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    break;
                }
                if libc::WIFSTOPPED(status) {
                    // A suspended harness would freeze the tab: the holder's shell never sees it.
                    // SAFETY: as above.
                    unsafe {
                        if terminal {
                            libc::tcsetpgrp(libc::STDIN_FILENO, group);
                        }
                        libc::kill(-group, libc::SIGCONT);
                    }
                    continue;
                }
                if libc::WIFEXITED(status) {
                    code = Some(libc::WEXITSTATUS(status));
                }
                break;
            }
            bind_stop.store(true, Ordering::Relaxed);
            if terminal {
                // SAFETY: taking our terminal back for our own process group.
                unsafe {
                    libc::tcsetpgrp(libc::STDIN_FILENO, libc::getpgrp());
                }
            }
            // A launcher can exit while the real harness it started keeps the session open: end
            // the rest of its group, then any writer of the session, before recording the end.
            // What the session daemonized into its own session isn't reached by either, so a
            // boxed lane can leave orphans holding its scope in the slot's slice, sharing the
            // slice's limits with whatever handback starts there (#3328; nothing reaps them).
            let lingering = wrapper::session_processes(&session);
            wrapper::end_process_group(pid, Duration::from_secs(10));
            let writers = wrapper::session_processes(&session);
            if !writers.is_empty() {
                wrapper::end_processes(&writers, Duration::from_secs(5));
            }
            wrapper::clear_harness_file(&directory);
            let _ = writer.append(
                "lifecycle.released",
                None,
                json!({"cause": "interactive session ended", "code": code, "ended_leftovers": lingering}),
            );
            let _ = self.change_marker(agent_name, &record.token, token, |marker| {
                marker.insert("state".to_owned(), json!("ended"));
                marker.insert("ended_at".to_owned(), json!(now_seconds()));
                marker.insert("code".to_owned(), json!(code));
                true
            });
            // Handback may proceed from here, however long the bind
            // join below takes; restoring the job signals lets the tab
            // close handback asks for end this lingering holder rather
            // than leave it beside the resumed lane.
            drop(lock.take());
            restore_default_signals(&JOB_SIGNALS);
            code
        });
        drop(child);
        drop(writer);
        note(&format!(
            "the interactive session of {agent_name} ended; run `agentctl handback {agent_name}` to resume it headless"
        ));
        Ok(code.unwrap_or(1))
    }

    /// End a takeover: end the interactive session, close its tab, and start the wrapper again
    /// on the same session (through its systemd unit when it ran under one).
    ///
    /// A recorded slot is re-proved before anything ends (#3328 review), so a slot that's
    /// gone or unmounted refuses with the interactive session still running rather than
    /// after handback killed it. The mark is still the only thing handback takes out of
    /// the record, and the wrapper it restarts re-proves the slot fields that stay and
    /// rebinds the slot to the harness it spawns, exactly as any other relaunch does.
    pub fn handback_headless(&self, agent_name: &str, wait: Duration) -> Result<Value> {
        let record = self.load(agent_name)?;
        self.refuse_beside_solo(&record.name, "handback")?;
        // Writers are signalled and a tab closes before the marker
        // clears, so a pin refuses before either. The marker change
        // itself rechecks under the lifecycle lock through the
        // guarded save, since this read holds no lock.
        self.refuse_pinned_record("handback", &record)?;
        let marker = takeover_marker(&record)
            .cloned()
            .ok_or_else(|| fail(format!("agent {agent_name:?} is not taken over")))?;
        let token = marker["token"].as_str().unwrap_or_default().to_owned();
        if marker["state"] == "stopping" {
            return Err(fail(format!(
                "a takeover of {agent_name:?} is still stopping its wrapper; wait for it to finish"
            )));
        }
        let directory = self.directory(agent_name)?;
        let socket = hcontrol::socket_path(&directory);
        if hcontrol::request(&socket, &json!({"op": "status"}), CONTROL_TIMEOUT).is_ok() {
            return Err(fail(format!(
                "a wrapper answers for {agent_name:?} while it is marked taken over; stop it (agentctl stop refuses: signal its process) before handback"
            )));
        }
        let session = record.headless_session()?;
        self.prove_recorded_headless_slot(&record)?;
        let started = Instant::now();
        let mut terminated = false;
        let mut killed = false;
        let lock = loop {
            let writers = wrapper::session_processes(&session);
            if writers.is_empty() {
                // The holder keeps the lock until it has recorded the end.
                if let Some(lock) = wrapper::try_lock(&directory)? {
                    break lock;
                }
            } else if !terminated {
                for pid in &writers {
                    // SAFETY: kill only sends a signal to a writer of this session.
                    unsafe {
                        libc::kill(*pid as libc::pid_t, libc::SIGTERM);
                    }
                }
                terminated = true;
            } else if !killed && started.elapsed() >= wait / 2 {
                for pid in &writers {
                    // SAFETY: kill only sends a signal to a writer of this session.
                    unsafe {
                        libc::kill(*pid as libc::pid_t, libc::SIGKILL);
                    }
                }
                killed = true;
            }
            if started.elapsed() >= wait {
                return Err(fail(format!(
                    "the interactive session of {agent_name:?} is still running after {} s (writers {writers:?}; the lock is {}); exit it, then run handback again",
                    wait.as_secs(),
                    if wrapper::try_lock(&directory)?.is_some() { "free" } else { "held by its holder" }
                )));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let tab_closed = marker["tab"]
            .as_str()
            .is_some_and(|tab| self.client.close_tab(tab).is_ok());
        // The lifecycle lock comes out of the marker change, before
        // `headless.lock` goes back (#3328 review): from here no
        // revive, stop or second handback can judge the lane until the
        // wrapper this handback starts holds its own lock, and the
        // socket wait is what gives the lifecycle lock up.
        let lifecycle = self.change_marker_locked(agent_name, &record.token, &token, |_| false)?;
        drop(lock);
        // A handback is an explicit relaunch: clear any recorded stop first, or the
        // unit-started wrapper would honor it and exit at once (#2695).
        hcontrol::clear_stop_marker(&directory)
            .map_err(|error| fail(format!("{agent_name}: clear the recorded stop: {error}")))?;
        let unit = marker["systemd_unit"].as_str().map(str::to_owned);
        let mut unit_error = None;
        if let Some(unit) = &unit {
            // Restart, not start (#3328 review): the pre-takeover
            // wrapper can still be the unit's active main process,
            // joining a slot-owner bind long after it dropped the lock.
            match restart_headless_unit(unit) {
                Ok(()) => {
                    self.wait_for_unit_wrapper(agent_name, unit, lifecycle)?;
                    return Ok(json!({
                        "name": agent_name,
                        "handed_back": true,
                        "writers_ended": terminated,
                        "tab_closed": tab_closed,
                        "wrapper": {"systemd_unit": unit},
                        "next": format!("agentctl console {agent_name}"),
                    }));
                }
                Err(error) => unit_error = Some(error),
            }
        }
        // No unit, or it would not restart: run the wrapper the way a
        // relaunch does instead.
        let pid = self.launch_wrapper(agent_name, lifecycle)?;
        Ok(json!({
            "name": agent_name,
            "handed_back": true,
            "writers_ended": terminated,
            "tab_closed": tab_closed,
            "wrapper": {"pid": pid, "systemd_unit_failed": unit.map(|unit| json!({"unit": unit, "error": unit_error}))},
            "next": format!("agentctl console {agent_name}"),
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interactive_arguments_drop_the_permission_prompt_choice() {
        let given: Vec<String> = [
            "--model",
            "m",
            "--permission-prompts",
            "none",
            "--settings=f",
            "--permission-prompts=none",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(
            interactive_arguments(&given),
            vec!["--model", "m", "--settings=f"]
        );
    }

    #[test]
    fn the_inferred_claude_bin_is_never_the_box_that_runs_it() {
        // #3328: a boxed harness keeps its pid, so takeover can read its command line at
        // any point in the entry. Only the last of these is Claude Code standing there.
        let session = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
        let words =
            |argv: &[&str]| -> Vec<String> { argv.iter().map(|word| (*word).to_owned()).collect() };
        let launch = [
            "/opt/claude/bin/claude",
            "-p",
            "--input-format",
            "stream-json",
            "--resume",
            session,
            "--permission-mode=bypassPermissions",
        ];
        let boxed = |prefix: &[&str]| {
            let mut argv = words(prefix);
            argv.extend(words(&launch));
            argv
        };
        // Standing in the box, and the ordinary unslotted launch: argv[0] as before.
        assert_eq!(
            inferred_claude_bin(&words(&launch), session),
            Some(PathBuf::from("/opt/claude/bin/claude"))
        );
        for prefix in [
            // The spawn itself, before any exec.
            vec![
                "/proj/bin/wrkslots",
                "--project-root",
                "/proj",
                "run",
                "lane1",
                "--slot-type",
                "agent",
                "--cwd",
                "/proj/slots/lane1",
                "--isolation",
                "cgroup",
                "--",
            ],
            // Its shebang, then bash running the engine resolver.
            vec![
                "/usr/bin/env",
                "-S",
                "-u",
                "BASH_ENV",
                "bash",
                "/proj/bin/wrkslots",
                "--project-root",
                "/proj",
                "run",
                "lane1",
                "--",
            ],
            vec!["bash", "/proj/bin/wrkslots", "run", "lane1", "--"],
            // The Python slot manager, and its userns helper if the policy ever allows one.
            vec![
                "/usr/bin/python3",
                "/proj/py/wrkslots.py",
                "run",
                "lane1",
                "--",
            ],
            vec![
                "/usr/bin/python3",
                "-I",
                "-B",
                "-S",
                "/proj/py/wrkslots/sandbox.py",
                "enter",
                "{\"slot\": \"lane1\"}",
                "--",
            ],
            // No user manager: systemd-run stays the wrapper's child for good.
            vec![
                "systemd-run",
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--unit=wrkslots-run-lane1-9.scope",
                "--",
                "/usr/bin/python3",
                "-S",
                "/proj/py/wrkslots/sandbox.py",
                "enter",
                "{}",
                "--",
            ],
        ] {
            assert_eq!(
                inferred_claude_bin(&boxed(&prefix), session),
                Some(PathBuf::from("/opt/claude/bin/claude")),
                "{prefix:?}"
            );
        }
        // The caller's own `--` follows the session, so it isn't the box's.
        let mut own = words(&launch);
        own.extend(words(&["--", "/usr/bin/tee"]));
        assert_eq!(
            inferred_claude_bin(&own, session),
            Some(PathBuf::from("/opt/claude/bin/claude"))
        );
        // Nothing absolute to name, or nothing this reading can prove: the pane's claude.
        let mut bare = words(&launch);
        bare[0] = "claude".to_owned();
        assert_eq!(inferred_claude_bin(&bare, session), None);
        for argv in [
            // A mask namespace, which spells no separator at all.
            vec![
                "unshare",
                "-r",
                "-m",
                "sh",
                "-c",
                "mount --bind /x /x && exec unshare \"$@\"",
                "sh",
            ],
            // A launcher script its interpreter hasn't execed past.
            vec!["/bin/sh", "/opt/claude/launcher"],
            // A box around the mask: the word after `--` is unshare.
            vec![
                "/proj/bin/wrkslots",
                "run",
                "lane1",
                "--",
                "unshare",
                "-r",
                "-m",
                "sh",
            ],
        ] {
            let mut argv = words(&argv);
            argv.extend(words(&launch));
            assert_eq!(inferred_claude_bin(&argv, session), None, "{argv:?}");
        }
        // Another session's harness, and a command line with no session in it.
        assert_eq!(inferred_claude_bin(&words(&launch), "other"), None);
        assert_eq!(
            inferred_claude_bin(&words(&["/opt/claude/bin/claude", "-p"]), session),
            None
        );
        assert_eq!(inferred_claude_bin(&[], session), None);
    }

    #[test]
    fn a_takeover_needs_handback_once_it_ended_or_its_holder_is_gone() {
        assert!(takeover_needs_handback(&json!({"state": "ended"})));
        assert!(takeover_needs_handback(&json!({"state": "failed"})));
        assert!(!takeover_needs_handback(&json!({"state": "stopping"})));
        let own = agent_queue::identity::observe(u64::from(std::process::id())).unwrap();
        let live = json!({"state": "interactive", "holder_identity": own.identity});
        assert!(!takeover_needs_handback(&live));
    }
    #[test]
    fn a_hold_that_did_not_land_refuses_the_takeover() {
        // #3045: only an older wrapper's unknown op is watched unheld. A
        // hold not run refuses, and one taken up without an answer is
        // released — again, where the release itself was not run — before
        // the refusal, so deliveries never stand held or start beside it.
        let fixture = crate::subagents::tests::Fixture::new();
        let manager = fixture.manager();
        let options = TakeoverOptions {
            workspace: None,
            interrupt: false,
            wait: Duration::from_secs(5),
            claude_bin: None,
        };
        let serve = |label: &str, hold: Value| {
            let directory = fixture.root.join(label);
            fs::create_dir_all(&directory).unwrap();
            let (sender, receiver) = hcontrol::channel();
            hcontrol::serve(&hcontrol::socket_path(&directory), sender, |request| {
                request
            })
            .unwrap();
            let ops = Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = Arc::clone(&ops);
            std::thread::spawn(move || {
                let mut releases = 0;
                for request in receiver {
                    let op = request.body["op"].as_str().unwrap_or("").to_owned();
                    recorded.lock().unwrap().push(op.clone());
                    let answer = match op.as_str() {
                        "hold" => hold.clone(),
                        "release" => {
                            releases += 1;
                            if releases == 1 {
                                json!({"ok": false, "class": "not_run", "retryable": true,
                                       "error": "not taken up"})
                            } else {
                                json!({"ok": true, "held": false})
                            }
                        }
                        "stop" => json!({"ok": true, "stopping": true}),
                        _ => json!({"ok": true, "busy": false, "current": null}),
                    };
                    let _ = request.reply.send(answer);
                }
            });
            (directory, ops)
        };
        let (directory, ops) = serve(
            "not-run",
            json!({"ok": false, "class": "not_run", "retryable": true,
                   "error": "the wrapper did not take up the request in time; it was not run"}),
        );
        let failure = manager
            .stop_wrapper_for_takeover(&directory, &options)
            .unwrap_err();
        assert!(
            failure
                .error
                .to_string()
                .contains("did not hold deliveries"),
            "{}",
            failure.error
        );
        assert_eq!(*ops.lock().unwrap(), ["status", "hold"]);
        let (directory, ops) = serve(
            "unknown",
            json!({"ok": false, "class": "outcome_unknown", "retryable": false,
                   "error": "it may have applied"}),
        );
        let failure = manager
            .stop_wrapper_for_takeover(&directory, &options)
            .unwrap_err();
        assert!(
            failure.error.to_string().contains("may have applied"),
            "{}",
            failure.error
        );
        assert_eq!(
            *ops.lock().unwrap(),
            ["status", "hold", "release", "release"],
            "a release not run is asked again"
        );
        let (directory, ops) = serve(
            "older",
            json!({"ok": false, "error": "unknown op \"hold\""}),
        );
        assert!(matches!(
            manager.stop_wrapper_for_takeover(&directory, &options),
            Ok(true)
        ));
        assert_eq!(*ops.lock().unwrap(), ["status", "hold", "status", "stop"]);
    }
    #[test]
    fn a_takeover_interrupts_the_queued_input_once_it_starts() {
        // #3091 review: Muse serve can't name a written-but-unstarted
        // input, and ignoring that refusal waited for its turn in full.
        let fixture = crate::subagents::tests::Fixture::new();
        let manager = fixture.manager();
        let directory = fixture.root.join("queued");
        fs::create_dir_all(&directory).unwrap();
        let (sender, receiver) = hcontrol::channel();
        hcontrol::serve(&hcontrol::socket_path(&directory), sender, |request| {
            request
        })
        .unwrap();
        let ops = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded = Arc::clone(&ops);
        std::thread::spawn(move || {
            let (mut interrupts, mut statuses) = (0, 0);
            for request in receiver {
                let op = request.body["op"].as_str().unwrap_or("").to_owned();
                recorded.lock().unwrap().push(op.clone());
                let answer = match op.as_str() {
                    "interrupt" => {
                        interrupts += 1;
                        if interrupts == 1 {
                            json!({"ok": false, "class": "no_running_turn",
                                   "error": "no turn is running yet"})
                        } else {
                            json!({"ok": true, "turn_id": "t1"})
                        }
                    }
                    "status" => {
                        statuses += 1;
                        if interrupts >= 2 {
                            json!({"ok": true, "busy": false, "current": null})
                        } else if statuses <= 2 {
                            json!({"ok": true, "busy": false, "current": "queued-1"})
                        } else {
                            json!({"ok": true, "busy": true, "current": null,
                                   "running_turn": "t1"})
                        }
                    }
                    "stop" => json!({"ok": true, "stopping": true}),
                    _ => json!({"ok": true}),
                };
                let _ = request.reply.send(answer);
            }
        });
        let options = TakeoverOptions {
            workspace: None,
            interrupt: true,
            wait: Duration::from_secs(10),
            claude_bin: None,
        };
        assert!(matches!(
            manager.stop_wrapper_for_takeover(&directory, &options),
            Ok(true)
        ));
        let ops = ops.lock().unwrap();
        assert_eq!(
            ops.iter().filter(|op| *op == "interrupt").count(),
            2,
            "{ops:?}"
        );
        assert_eq!(ops.last().map(String::as_str), Some("stop"));
    }
}
