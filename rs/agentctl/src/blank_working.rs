//! Blank-working health check: an agent Herdr still reports `working` from
//! its OSC title while its terminal grid stays empty.
//!
//! A hung harness TUI can leave exactly that shape for an hour: the title
//! keeps claiming work, the grid shows nothing, and no other watcher fires
//! because the screen never changes in a way its rules read as stalled.
//! This check turns the shape into one coordinator alert per episode.
//!
//! An agent counts only when both facts hold on the same pass:
//!
//! * `title_working`: Herdr's `agent explain` verdict is `working` under a
//!   rule whose region is the OSC title. Screen-derived states (Herdr's
//!   screen rules, agentctl's screen overrides for Muse, misdetected or
//!   relayed panes) never count: a blank grid cannot corroborate them, and
//!   the title is the one signal a hung TUI still emits.
//! * `blank`: the visible grid, once rendered, is whitespace in every cell
//!   ([`crate::submission::is_ansi_blank`], the same test the
//!   `composer_unreadable` classification uses).
//!
//! Episode state lives in `REGISTRY/.blank-working/NAME.json` (schema
//! `agentctl-blank-working/v1`), beside the records and outside every
//! agent's own directory, like `REGISTRY/.progress/NAME.json`. The first
//! blank pass records `since`; later passes update `last_blank_at`, so the
//! duration accumulates across separate check invocations (a tick or cron
//! caller runs one pass and exits). One successful alert sets `alerted`;
//! the episode alerts again only after a pass sees the agent recovered
//! (grid no longer blank, or title no longer working), which removes the
//! file and ends the episode. A pass that cannot probe an agent leaves its
//! episode untouched: no evidence is not recovery.
//!
//! A pass is not `ok` on state it could not trust (#3024
//! blank-working-state-failures). An episode that cannot be read, recorded
//! or ended, or whose recorded sighting is after the pass, is named in the
//! report and makes the pass red, because a green tick whose duration never
//! accumulates would blind the check for ever. A recorded episode already
//! at or past the threshold is red unprobed too, although no alert is sent
//! on no evidence. The episode itself is one bounded private regular file,
//! so a pipe or a link where it belongs is refused rather than waited on or
//! followed. Recovery still clears without loading, so an unreadable
//! episode self-heals when the agent is seen recovered.
//!
//! The alert goes to the registry's coordinator through the same durable
//! queue as `agentctl send` (the caller supplies that send as a
//! [`CoordinatorAlert`], so tests substitute a fake). A failed alert is
//! logged and reported, never fatal, and `alerted` stays unset so the next
//! pass retries; the queue message ID is derived from the agent and
//! `since`, so a retry after a crash queues nothing twice.

use std::fs;
use std::io::Read;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::agent::AgentError;

/// Schema of one episode file and of the check report.
pub const SCHEMA: &str = "agentctl-blank-working/v1";
/// Default minutes an agent may stay blank while title-working before the
/// coordinator is told (`--blank-working-minutes` overrides it).
pub const DEFAULT_MINUTES: u64 = 5;
/// Most bytes one episode may hold. A written episode is about 150 bytes,
/// so this is headroom for unknown v1 fields, not a new size policy.
const MAX_EPISODE_BYTES: u64 = 64 * 1024;

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// One agent's persisted blank-working episode.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
struct Episode {
    /// Always [`SCHEMA`].
    schema: String,
    /// Unix seconds the current blank stretch was first seen.
    since: f64,
    /// Unix seconds of the latest pass that still saw it blank and working.
    last_blank_at: f64,
    /// The coordinator was told about this episode.
    #[serde(default)]
    alerted: bool,
}

/// Where `name`'s episode lives in `registry`.
#[must_use]
pub fn path(registry: &Path, name: &str) -> PathBuf {
    registry.join(".blank-working").join(format!("{name}.json"))
}

/// `name`'s episode as one bounded private regular file, or `None` when
/// the file or its directory is missing. A dangling link is not missing:
/// `O_NOFOLLOW` refuses it, as it refuses a link to a valid episode.
/// `O_NONBLOCK` means a pipe where an episode belongs is rejected by the
/// type check instead of blocking a health pass, `agentctl status` or the
/// chat who-probe for ever. Unknown fields stay ignored, so a newer v1
/// writer still reads.
fn load(registry: &Path, name: &str) -> Result<Option<Episode>> {
    let path = path(registry, name);
    let mut file = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(fail(format!("cannot read {}: {error}", path.display()))),
    };
    let metadata = file
        .metadata()
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    // No links left means a writer renamed a replacement over the file, or
    // removed it, after it was opened. Episodes are written whole and
    // renamed into place, so what was opened is a complete earlier copy.
    // More than one link is a hard link to the episode, and is refused.
    // SAFETY: geteuid takes no arguments and cannot fail.
    if !metadata.file_type().is_file()
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.nlink() > 1
        || metadata.permissions().mode() & 0o077 != 0
    {
        return Err(fail(format!(
            "{} is not a private owner-only regular file",
            path.display()
        )));
    }
    if metadata.len() > MAX_EPISODE_BYTES {
        return Err(fail(format!(
            "{} is {} bytes, over the {MAX_EPISODE_BYTES}-byte episode limit",
            path.display(),
            metadata.len()
        )));
    }
    let mut bytes = Vec::new();
    Read::by_ref(&mut file)
        .take(MAX_EPISODE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| fail(format!("cannot read {}: {error}", path.display())))?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) != metadata.len() {
        return Err(fail(format!(
            "{} changed while it was read",
            path.display()
        )));
    }
    let episode: Episode = serde_json::from_slice(&bytes).map_err(|error| {
        fail(format!(
            "{} is not a blank-working episode: {error}",
            path.display()
        ))
    })?;
    if episode.schema != SCHEMA {
        return Err(fail(format!(
            "{} has schema {:?}, expected {SCHEMA}",
            path.display(),
            episode.schema
        )));
    }
    if !episode.since.is_finite()
        || episode.since < 0.0
        || !episode.last_blank_at.is_finite()
        || episode.last_blank_at < episode.since
    {
        return Err(fail(format!(
            "{} records times no pass can trust: since {}, last blank at {}",
            path.display(),
            episode.since,
            episode.last_blank_at
        )));
    }
    Ok(Some(episode))
}

/// [`load`] for a pass at `now`: an episode whose latest sighting is after
/// the pass is a state failure, left alone with no advance and no alert. A
/// small clock step back makes one pass red and named until time catches
/// up, instead of a forward jump making the check green and blind, or
/// alerting on times no pass saw. Only a pass has a `now`, so [`current`]
/// still shows the recorded span.
fn load_at(registry: &Path, name: &str, now: f64) -> Result<Option<Episode>> {
    let Some(episode) = load(registry, name)? else {
        return Ok(None);
    };
    if episode.last_blank_at > now {
        return Err(fail(format!(
            "{} records a blank sighting at {}, after this pass at {now}",
            path(registry, name).display(),
            episode.last_blank_at
        )));
    }
    Ok(Some(episode))
}

fn save(registry: &Path, name: &str, episode: &Episode) -> Result<()> {
    let path = path(registry, name);
    let directory = path.parent().expect("episode path has a directory");
    crate::agent::create_private_directory(directory, "blank-working episodes", false, false)?;
    let value = serde_json::to_value(episode).map_err(|error| fail(error.to_string()))?;
    crate::agent::atomic_json(&path, &value)
}

fn clear(registry: &Path, name: &str) -> Result<bool> {
    let path = path(registry, name);
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(fail(format!("cannot remove {}: {error}", path.display()))),
    }
}

/// The recorded episode of `name`, for `agentctl status`: when the blank
/// stretch was first seen, how many minutes the passes so far have seen it
/// span (`last_blank_at - since`, never wall-clock since the last pass),
/// and whether the coordinator was told. `None` when no episode is open or
/// the episode cannot be read, so status stays best-effort but cannot hang.
#[must_use]
pub fn current(registry: &Path, name: &str) -> Option<Value> {
    let episode = load(registry, name).ok()??;
    Some(json!({
        "since": episode.since,
        "minutes": (episode.last_blank_at - episode.since) / 60.0,
        "alerted": episode.alerted,
    }))
}

/// What one pass observed about one agent. The episode logic reads only
/// this, so tests drive it with fixtures instead of a terminal server.
#[derive(Clone, Debug)]
pub struct Observation {
    /// Registered agent name.
    pub name: String,
    /// Herdr's `agent explain` says `working` under an OSC-title rule.
    pub title_working: bool,
    /// The rendered visible grid is whitespace in every cell.
    pub blank: bool,
    /// Why the agent could not be probed this pass. Such an agent starts no
    /// episode and ends none.
    pub probe_error: Option<String>,
}

impl Observation {
    /// A probed agent with its two facts.
    #[must_use]
    pub fn probed(name: &str, title_working: bool, blank: bool) -> Self {
        Self {
            name: name.to_owned(),
            title_working,
            blank,
            probe_error: None,
        }
    }

    /// An agent this pass could not probe.
    #[must_use]
    pub fn unprobed(name: &str, error: String) -> Self {
        Self {
            name: name.to_owned(),
            title_working: false,
            blank: false,
            probe_error: Some(error),
        }
    }

    fn affected(&self) -> bool {
        self.probe_error.is_none() && self.title_working && self.blank
    }
}

/// The coordinator alert for one episode, supplied by the caller: the
/// production send queues durably for the coordinator exactly as
/// `agentctl send` does; tests record or fail it. `Ok` carries the queue
/// outcome wording for the report.
pub trait CoordinatorAlert {
    /// Tell `coordinator` that `agent` has been blank while title-working
    /// for `minutes` minutes, since Unix seconds `since`.
    fn alert(
        &mut self,
        coordinator: &str,
        agent: &str,
        since: f64,
        minutes: f64,
    ) -> std::result::Result<String, String>;
}

/// One agent's outcome in one pass.
#[derive(Clone, Debug, Serialize)]
pub struct AgentReport {
    /// Registered agent name.
    pub name: String,
    /// The rendered visible grid was whitespace in every cell.
    pub blank: bool,
    /// Herdr's `agent explain` said `working` under an OSC-title rule.
    pub title_working: bool,
    /// Both facts held and its episode could be read: an episode is open
    /// (or was already open). A state failure on the read leaves this
    /// false, because no episode is known open.
    pub affected: bool,
    /// Unix seconds the open episode was first seen, when one is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub since: Option<f64>,
    /// Minutes the episode has spanned at this pass, when one is open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub minutes: Option<f64>,
    /// The coordinator was told about this episode (this pass or earlier).
    pub alerted: bool,
    /// This pass sent the episode's one alert.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub alert_sent: bool,
    /// This pass is past the threshold and would alert, but `--check-only`
    /// held the alert back.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub would_alert: bool,
    /// Why this pass's alert did not queue, when it tried and failed. The
    /// episode stays unalerted, so the next pass retries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alert_error: Option<String>,
    /// This pass saw the agent recovered and ended its episode.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub recovered: bool,
    /// Why the agent could not be probed this pass, or why its episode
    /// state could not be read, recorded or ended. An unprobed agent whose
    /// episode also failed names both, so neither hides the other.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probe_error: Option<String>,
}

/// One pass over every observed agent.
#[derive(Clone, Debug, Serialize)]
pub struct Report {
    /// Always [`SCHEMA`].
    pub schema: String,
    /// Unix seconds of this pass.
    pub checked_at: f64,
    /// The coordinator alerts name.
    pub coordinator: String,
    /// Minutes an agent may stay blank while title-working before an alert.
    pub threshold_minutes: f64,
    /// Report only: no alert was sent this pass.
    pub check_only: bool,
    /// No agent is at or past its threshold, probed or as recorded, no
    /// alert failed, and no episode state failed. A probe failure by
    /// itself, with no or an under-threshold episode, stays ok.
    pub ok: bool,
    /// Per-agent outcomes, in observation order.
    pub agents: Vec<AgentReport>,
    /// Alerts this pass queued for the coordinator.
    pub alerts_sent: usize,
}

/// How one blank-working pass was asked to run.
#[derive(Clone, Debug)]
pub struct Options {
    /// The coordinator alerts name.
    pub coordinator: String,
    /// Minutes an agent may stay blank while title-working before an alert.
    pub threshold: Duration,
    /// Report only: send no alert (episode state still advances).
    pub check_only: bool,
}

/// Record one episode-state failure: log it, name it on the row in the
/// existing error field (appended to a probe's own error, so neither
/// failure hides the other), and make the pass not ok. State a pass could
/// not read or write is never a green tick, because the duration the
/// check exists to accumulate is exactly what was lost.
fn state_failure(
    report: &mut AgentReport,
    ok: &mut bool,
    log: &mut dyn FnMut(&str),
    action: &str,
    error: &AgentError,
) {
    log(&format!(
        "blank-working: {action} {}'s episode: {error}",
        report.name
    ));
    report.probe_error = Some(match report.probe_error.take() {
        Some(probe) => format!("{probe}; {error}"),
        None => error.to_string(),
    });
    *ok = false;
}

/// Run one blank-working pass: update every observed agent's episode from
/// this pass's facts at `now` (Unix seconds), alerting the coordinator
/// once per episode that has spanned the threshold. `log` receives the
/// lines the caller prints (alert failures, state failures); nothing here
/// prints or exits, and one agent's failure never stops the others.
pub fn check(
    registry: &Path,
    observations: &[Observation],
    now: f64,
    options: &Options,
    alerts: &mut dyn CoordinatorAlert,
    log: &mut dyn FnMut(&str),
) -> Report {
    let coordinator = options.coordinator.as_str();
    let check_only = options.check_only;
    let threshold_minutes = options.threshold.as_secs_f64() / 60.0;
    let mut agents = Vec::with_capacity(observations.len());
    let mut alerts_sent = 0usize;
    let mut ok = true;
    for observation in observations {
        let mut report = AgentReport {
            name: observation.name.clone(),
            blank: observation.blank,
            title_working: observation.title_working,
            affected: observation.affected(),
            since: None,
            minutes: None,
            alerted: false,
            alert_sent: false,
            would_alert: false,
            alert_error: None,
            recovered: false,
            probe_error: observation.probe_error.clone(),
        };
        if observation.probe_error.is_some() {
            // No evidence: an open episode neither advances nor ends, and
            // no alert is sent. Say what is still recorded, so the report
            // never hides it, and judge it: a recorded duration at or past
            // the threshold is not ok alerted or not, exactly as a probed
            // one is. Under the threshold, or with no episode, a probe
            // failure by itself stays ok.
            match load_at(registry, &observation.name, now) {
                Ok(Some(episode)) => {
                    let minutes = (episode.last_blank_at - episode.since) / 60.0;
                    report.since = Some(episode.since);
                    report.minutes = Some(minutes);
                    report.alerted = episode.alerted;
                    if minutes >= threshold_minutes {
                        ok = false;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    state_failure(&mut report, &mut ok, log, "cannot read", &error);
                }
            }
            agents.push(report);
            continue;
        }
        if !observation.affected() {
            // Clear without loading, so a corrupt or unreadable episode
            // self-heals on recovery. An episode that cannot be ended is
            // in the report, not only the log: the old span would otherwise
            // be inherited by the next blank stretch in silence.
            match clear(registry, &observation.name) {
                Ok(true) => report.recovered = true,
                Ok(false) => {}
                Err(error) => {
                    state_failure(&mut report, &mut ok, log, "cannot end", &error);
                }
            }
            agents.push(report);
            continue;
        }
        let mut episode = match load_at(registry, &observation.name, now) {
            Ok(Some(episode)) => episode,
            Ok(None) => Episode {
                schema: SCHEMA.to_owned(),
                since: now,
                last_blank_at: now,
                alerted: false,
            },
            Err(error) => {
                // A state file this build cannot read or trust must not
                // hide the agent, and must not read green either: report
                // it unprobed, leave the file alone for the operator, and
                // make the pass not ok. Recovery still clears it.
                state_failure(&mut report, &mut ok, log, "cannot read", &error);
                report.affected = false;
                agents.push(report);
                continue;
            }
        };
        // `load_at` refused a sighting after this pass, so this sighting
        // is the latest one.
        episode.last_blank_at = now;
        let minutes = (episode.last_blank_at - episode.since) / 60.0;
        report.since = Some(episode.since);
        report.minutes = Some(minutes);
        report.alerted = episode.alerted;
        if minutes >= threshold_minutes {
            ok = false;
            if !episode.alerted {
                if check_only {
                    report.would_alert = true;
                } else {
                    match alerts.alert(coordinator, &observation.name, episode.since, minutes) {
                        Ok(_) => {
                            episode.alerted = true;
                            report.alerted = true;
                            report.alert_sent = true;
                            alerts_sent += 1;
                        }
                        Err(error) => {
                            // Logged, never fatal; `alerted` stays unset,
                            // so the next pass retries the one alert.
                            log(&format!(
                                "blank-working: cannot alert {coordinator} about {}: {error}",
                                observation.name
                            ));
                            report.alert_error = Some(error);
                        }
                    }
                }
            }
        }
        if let Err(error) = save(registry, &observation.name, &episode) {
            // Under the threshold this is the whole failure: an episode
            // that cannot be recorded never ages, so a green pass here
            // would be green for ever and no alert would ever be queued.
            state_failure(&mut report, &mut ok, log, "cannot record", &error);
        }
        agents.push(report);
    }
    Report {
        schema: SCHEMA.to_owned(),
        checked_at: now,
        coordinator: coordinator.to_owned(),
        threshold_minutes,
        check_only,
        ok,
        agents,
        alerts_sent,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::FileTypeExt;

    /// Records every alert; `fail` makes each one fail the way a send can.
    #[derive(Default)]
    struct FakeAlert {
        sent: Vec<(String, String, f64)>,
        fail: bool,
    }

    impl CoordinatorAlert for FakeAlert {
        fn alert(
            &mut self,
            coordinator: &str,
            agent: &str,
            _since: f64,
            minutes: f64,
        ) -> std::result::Result<String, String> {
            if self.fail {
                return Err("queue unavailable (fixture)".to_owned());
            }
            self.sent
                .push((coordinator.to_owned(), agent.to_owned(), minutes));
            Ok("delivered".to_owned())
        }
    }

    fn registry(test: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "agentctl-blank-working-{test}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).expect("fixture registry");
        directory
    }

    fn pass(
        registry: &Path,
        observations: &[Observation],
        now: f64,
        alert: &mut FakeAlert,
        logs: &RefCell<Vec<String>>,
    ) -> Report {
        check(
            registry,
            observations,
            now,
            &Options {
                coordinator: "coordinator".to_owned(),
                threshold: Duration::from_secs(DEFAULT_MINUTES * 60),
                check_only: false,
            },
            alert,
            &mut |line| logs.borrow_mut().push(line.to_owned()),
        )
    }

    fn episode_text(since: f64, last_blank_at: f64, alerted: bool) -> String {
        json!({
            "schema": SCHEMA,
            "since": since,
            "last_blank_at": last_blank_at,
            "alerted": alerted,
        })
        .to_string()
    }

    /// An episode exactly as the tool writes it: a private directory and a
    /// private file, so a shape a test then breaks breaks only that shape.
    fn write_episode(registry: &Path, name: &str, text: &str) -> PathBuf {
        let path = path(registry, name);
        let directory = path.parent().expect("episode directory");
        fs::create_dir_all(directory).expect("fixture episodes");
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .expect("private episodes");
        fs::write(&path, text).expect("fixture episode");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private episode");
        path
    }

    /// A valid episode of exactly `bytes`, padded in an unknown v1 field.
    fn padded_episode(bytes: u64) -> String {
        let render = |note: &str| {
            format!(
                r#"{{"schema":"{SCHEMA}","since":1000.0,"last_blank_at":1000.0,"alerted":false,"note":"{note}"}}"#
            )
        };
        let empty = render("");
        let note = "x".repeat(usize::try_from(bytes).expect("cap") - empty.len());
        let text = render(&note);
        assert_eq!(u64::try_from(text.len()).expect("length"), bytes);
        text
    }

    fn make_fifo(path: &Path) {
        let name = std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).expect("path");
        // SAFETY: `name` is a valid NUL-terminated path; mkfifo only
        // creates the node.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0, "mkfifo");
    }

    /// One agent, not ok, no episode known open, nothing sent, and the row
    /// names `path`.
    fn assert_state_failure(report: &Report, path: &Path) {
        assert!(!report.ok, "a state failure is not ok: {report:?}");
        assert_eq!(report.alerts_sent, 0, "{report:?}");
        assert!(!report.agents[0].affected, "{report:?}");
        assert_eq!(report.agents[0].since, None, "{report:?}");
        assert_eq!(report.agents[0].minutes, None, "{report:?}");
        let error = report.agents[0]
            .probe_error
            .as_deref()
            .expect("the row names the failure");
        assert!(
            error.contains(&path.display().to_string()),
            "{error} does not name {}",
            path.display()
        );
    }

    #[test]
    fn blank_and_working_under_the_threshold_records_but_never_alerts() {
        let registry = registry("under");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let blank = [Observation::probed("worker-a", true, true)];
        let first = pass(&registry, &blank, 1_000.0, &mut alert, &logs);
        assert!(first.ok);
        assert_eq!(first.agents[0].since, Some(1_000.0));
        assert_eq!(first.agents[0].minutes, Some(0.0));
        // Four more minutes across separate invocations: still under five.
        let later = pass(&registry, &blank, 1_240.0, &mut alert, &logs);
        assert!(later.ok);
        assert_eq!(later.agents[0].minutes, Some(4.0));
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
        let recorded = current(&registry, "worker-a").expect("episode recorded");
        assert_eq!(recorded["since"], json!(1_000.0));
        assert_eq!(recorded["alerted"], json!(false));
    }

    #[test]
    fn over_the_threshold_alerts_once_and_continued_blank_never_repeats_it() {
        let registry = registry("over");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let blank = [Observation::probed("worker-a", true, true)];
        pass(&registry, &blank, 1_000.0, &mut alert, &logs);
        let due = pass(&registry, &blank, 1_300.0, &mut alert, &logs);
        assert!(!due.ok, "past the threshold is not ok: {due:?}");
        assert!(due.agents[0].alert_sent);
        assert_eq!(due.alerts_sent, 1);
        assert_eq!(
            alert.sent,
            vec![("coordinator".to_owned(), "worker-a".to_owned(), 5.0)]
        );
        // Still blank ten minutes on: the same episode, no second alert.
        let continued = pass(&registry, &blank, 1_900.0, &mut alert, &logs);
        assert!(!continued.agents[0].alert_sent);
        assert!(continued.agents[0].alerted);
        assert_eq!(alert.sent.len(), 1);
    }

    #[test]
    fn recovery_clears_the_episode_and_a_new_blank_stretch_may_alert_again() {
        let registry = registry("recovery");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let blank = [Observation::probed("worker-a", true, true)];
        pass(&registry, &blank, 1_000.0, &mut alert, &logs);
        pass(&registry, &blank, 1_300.0, &mut alert, &logs);
        assert_eq!(alert.sent.len(), 1);
        // The grid shows content again: the episode ends.
        let visible = [Observation::probed("worker-a", true, false)];
        let recovered = pass(&registry, &visible, 1_400.0, &mut alert, &logs);
        assert!(recovered.ok);
        assert!(recovered.agents[0].recovered);
        assert!(current(&registry, "worker-a").is_none());
        // A fresh blank stretch is a new episode with its own one alert.
        pass(&registry, &blank, 2_000.0, &mut alert, &logs);
        let again = pass(&registry, &blank, 2_300.0, &mut alert, &logs);
        assert!(again.agents[0].alert_sent);
        assert_eq!(alert.sent.len(), 2);
    }

    #[test]
    fn non_blank_or_not_title_working_never_alerts() {
        let registry = registry("facts");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        // Blank, but the working verdict came from a screen rule (or any
        // non-title source): excluded, however long it holds.
        let screen_working = [Observation::probed("worker-a", false, true)];
        pass(&registry, &screen_working, 1_000.0, &mut alert, &logs);
        let late = pass(&registry, &screen_working, 9_000.0, &mut alert, &logs);
        assert!(late.ok);
        assert!(!late.agents[0].affected);
        assert!(current(&registry, "worker-a").is_none());
        // Title-working, but the grid shows a composer: no episode either.
        let visible = [Observation::probed("worker-b", true, false)];
        pass(&registry, &visible, 1_000.0, &mut alert, &logs);
        let late = pass(&registry, &visible, 9_000.0, &mut alert, &logs);
        assert!(late.ok);
        assert!(current(&registry, "worker-b").is_none());
        // Not working at all, blank grid: an idle empty pane is not a hang.
        let idle_blank = [Observation::probed("worker-c", false, true)];
        pass(&registry, &idle_blank, 9_000.0, &mut alert, &logs);
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
    }

    #[test]
    fn a_failed_alert_is_logged_never_fatal_and_retried_next_pass() {
        let registry = registry("send-failure");
        let mut alert = FakeAlert {
            fail: true,
            ..FakeAlert::default()
        };
        let logs = RefCell::new(Vec::new());
        let blank = [Observation::probed("worker-a", true, true)];
        pass(&registry, &blank, 1_000.0, &mut alert, &logs);
        let failed = pass(&registry, &blank, 1_300.0, &mut alert, &logs);
        assert!(!failed.ok);
        assert!(
            !failed.agents[0].alerted,
            "a failed alert is not recorded sent"
        );
        assert!(
            failed.agents[0]
                .alert_error
                .as_deref()
                .is_some_and(|error| error.contains("queue unavailable")),
            "{failed:?}"
        );
        assert!(
            logs.borrow()
                .iter()
                .any(|line| line.contains("cannot alert coordinator about worker-a")),
            "{:?}",
            logs.borrow()
        );
        // The send recovers: the same episode's one alert goes out.
        alert.fail = false;
        let retried = pass(&registry, &blank, 1_360.0, &mut alert, &logs);
        assert!(retried.agents[0].alert_sent);
        assert_eq!(alert.sent.len(), 1);
    }

    #[test]
    fn check_only_reports_the_due_alert_without_sending_or_spending_it() {
        let registry = registry("check-only");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let blank = [Observation::probed("worker-a", true, true)];
        pass(&registry, &blank, 1_000.0, &mut alert, &logs);
        let report = check(
            &registry,
            &blank,
            1_300.0,
            &Options {
                coordinator: "coordinator".to_owned(),
                threshold: Duration::from_secs(DEFAULT_MINUTES * 60),
                check_only: true,
            },
            &mut alert,
            &mut |line| logs.borrow_mut().push(line.to_owned()),
        );
        assert!(!report.ok);
        assert!(report.agents[0].would_alert);
        assert!(!report.agents[0].alerted);
        assert!(alert.sent.is_empty());
        // A real pass afterwards still sends the episode's one alert.
        let sent = pass(&registry, &blank, 1_360.0, &mut alert, &logs);
        assert!(sent.agents[0].alert_sent);
    }

    #[test]
    fn an_unprobed_pass_neither_advances_nor_ends_an_episode() {
        let registry = registry("unprobed");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let blank = [Observation::probed("worker-a", true, true)];
        pass(&registry, &blank, 1_000.0, &mut alert, &logs);
        let unknown = [Observation::unprobed(
            "worker-a",
            "pane read failed (fixture)".to_owned(),
        )];
        let report = pass(&registry, &unknown, 9_000.0, &mut alert, &logs);
        assert!(report.ok, "no evidence is not an alert: {report:?}");
        assert_eq!(report.agents[0].minutes, Some(0.0), "not advanced");
        // The next blank pass resumes the same episode from its first sight.
        let resumed = pass(&registry, &blank, 9_060.0, &mut alert, &logs);
        assert_eq!(resumed.agents[0].since, Some(1_000.0));
        assert!(resumed.agents[0].alert_sent);
    }

    #[test]
    fn an_episode_that_cannot_be_read_is_not_ok_and_is_left_alone() {
        let registry = registry("unreadable");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let valid = episode_text(1_000.0, 1_000.0, false);
        let blank = |name: &str| [Observation::probed(name, true, true)];

        let corrupt = write_episode(&registry, "worker-corrupt", "not json");
        let report = pass(
            &registry,
            &blank("worker-corrupt"),
            1_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &corrupt);
        assert_eq!(
            fs::read_to_string(&corrupt).expect("left alone"),
            "not json"
        );

        let newer = valid.replace(SCHEMA, "agentctl-blank-working/v2");
        let wrong = write_episode(&registry, "worker-wrong", &newer);
        let report = pass(
            &registry,
            &blank("worker-wrong"),
            1_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &wrong);
        assert_eq!(fs::read_to_string(&wrong).expect("left alone"), newer);

        // A pipe is refused, never waited on, by the pass and by status.
        let fifo = path(&registry, "worker-fifo");
        make_fifo(&fifo);
        assert!(current(&registry, "worker-fifo").is_none());
        let report = pass(&registry, &blank("worker-fifo"), 1_000.0, &mut alert, &logs);
        assert_state_failure(&report, &fifo);
        assert!(fs::symlink_metadata(&fifo)
            .expect("left alone")
            .file_type()
            .is_fifo());

        let elsewhere = registry.join("elsewhere.json");
        fs::write(&elsewhere, &valid).expect("fixture target");
        fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o600)).expect("private");
        let linked = path(&registry, "worker-linked");
        std::os::unix::fs::symlink(&elsewhere, &linked).expect("fixture link");
        let report = pass(
            &registry,
            &blank("worker-linked"),
            1_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &linked);
        assert!(fs::symlink_metadata(&linked)
            .expect("left alone")
            .file_type()
            .is_symlink());
        assert_eq!(fs::read_to_string(&elsewhere).expect("target"), valid);

        // A dangling link is a link, not a missing episode.
        let dangling = path(&registry, "worker-dangling");
        std::os::unix::fs::symlink(registry.join("gone.json"), &dangling).expect("fixture link");
        let report = pass(
            &registry,
            &blank("worker-dangling"),
            1_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &dangling);

        let directory = path(&registry, "worker-directory");
        fs::create_dir(&directory).expect("fixture directory");
        let report = pass(
            &registry,
            &blank("worker-directory"),
            1_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &directory);
        assert!(directory.is_dir(), "left alone");

        let public = write_episode(&registry, "worker-public", &valid);
        fs::set_permissions(&public, fs::Permissions::from_mode(0o644)).expect("public");
        let report = pass(
            &registry,
            &blank("worker-public"),
            1_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &public);
        assert_eq!(
            fs::metadata(&public)
                .expect("left alone")
                .permissions()
                .mode()
                & 0o777,
            0o644
        );

        let hard = write_episode(&registry, "worker-hard", &valid);
        fs::hard_link(&hard, registry.join("copy.json")).expect("fixture hard link");
        let report = pass(&registry, &blank("worker-hard"), 1_000.0, &mut alert, &logs);
        assert_state_failure(&report, &hard);
        assert_eq!(fs::metadata(&hard).expect("left alone").nlink(), 2);

        let over = write_episode(
            &registry,
            "worker-over",
            &padded_episode(MAX_EPISODE_BYTES + 1),
        );
        let report = pass(&registry, &blank("worker-over"), 1_000.0, &mut alert, &logs);
        assert_state_failure(&report, &over);
        assert!(
            report.agents[0]
                .probe_error
                .as_deref()
                .is_some_and(|error| error.contains(&format!("{MAX_EPISODE_BYTES}-byte"))),
            "refused by the cap, before reading: {report:?}"
        );
        assert_eq!(
            fs::metadata(&over).expect("left alone").len(),
            MAX_EPISODE_BYTES + 1
        );
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
        assert!(
            logs.borrow()
                .iter()
                .all(|line| line.contains("cannot read worker-")),
            "{:?}",
            logs.borrow()
        );

        // Recovery still clears without loading: a corrupt episode and a
        // pipe self-heal, as before.
        for (name, episode) in [("worker-corrupt", &corrupt), ("worker-fifo", &fifo)] {
            let visible = [Observation::probed(name, true, false)];
            let recovered = pass(&registry, &visible, 1_100.0, &mut alert, &logs);
            assert!(recovered.ok, "{recovered:?}");
            assert!(recovered.agents[0].recovered, "{recovered:?}");
            assert!(fs::symlink_metadata(episode).is_err(), "cleared");
        }
    }

    #[test]
    fn a_first_blank_pass_that_cannot_be_recorded_is_not_ok() {
        let registry = registry("unrecorded");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let directory = registry.join(".blank-working");
        fs::create_dir_all(&directory).expect("fixture episodes");
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o500))
            .expect("unwritable episodes");
        if fs::write(directory.join("probe"), "x").is_ok() {
            // This account writes anyway, as root does: there is no failed
            // record to judge.
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
                .expect("restore episodes");
            return;
        }
        let observations = [
            Observation::probed("worker-a", true, true),
            Observation::probed("worker-b", true, false),
        ];
        let report = pass(&registry, &observations, 1_000.0, &mut alert, &logs);
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700))
            .expect("restore episodes");
        // Under the threshold, and red: a green pass here would be the
        // first sight at 0 minutes for ever, with no alert ever queued.
        assert!(!report.ok, "{report:?}");
        assert!(report.agents[0].affected, "{report:?}");
        assert_eq!(report.agents[0].minutes, Some(0.0));
        assert!(
            report.agents[0]
                .probe_error
                .as_deref()
                .is_some_and(|error| error.contains(".blank-working")),
            "the row names the failure: {report:?}"
        );
        assert!(
            logs.borrow()
                .iter()
                .any(|line| line.contains("cannot record worker-a's episode")),
            "{:?}",
            logs.borrow()
        );
        assert!(current(&registry, "worker-a").is_none(), "nothing recorded");
        // One agent's failure never stops the others.
        assert_eq!(report.agents[1].name, "worker-b");
        assert!(!report.agents[1].affected);
        assert_eq!(report.agents[1].probe_error, None);
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
        // The directory writable again, the next pass records ordinarily.
        let blank = [Observation::probed("worker-a", true, true)];
        let recorded = pass(&registry, &blank, 1_060.0, &mut alert, &logs);
        assert!(recorded.ok, "{recorded:?}");
        assert_eq!(recorded.agents[0].since, Some(1_060.0));
    }

    #[test]
    fn an_episode_that_cannot_be_ended_is_not_ok_and_in_the_report() {
        let registry = registry("unended");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        // A directory no account removes with `remove_file`, root included.
        let episodes = registry.join(".blank-working");
        fs::create_dir_all(&episodes).expect("fixture episodes");
        fs::set_permissions(&episodes, fs::Permissions::from_mode(0o700)).expect("private");
        let directory = path(&registry, "worker-a");
        fs::create_dir(&directory).expect("fixture directory");
        let visible = [Observation::probed("worker-a", true, false)];
        let report = pass(&registry, &visible, 1_100.0, &mut alert, &logs);
        assert_state_failure(&report, &directory);
        assert!(!report.agents[0].recovered, "{report:?}");
        assert!(directory.is_dir(), "left alone");
        assert!(
            logs.borrow()
                .iter()
                .any(|line| line.contains("cannot end worker-a's episode")),
            "{:?}",
            logs.borrow()
        );
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
    }

    #[test]
    fn a_recorded_episode_at_the_threshold_is_not_ok_unprobed() {
        let registry = registry("unprobed-due");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let unknown = |name: &str| {
            [Observation::unprobed(
                name,
                "pane read failed (fixture)".to_owned(),
            )]
        };

        // Exactly the threshold, never alerted: red, unchanged, and no
        // alert on no evidence.
        let due_text = episode_text(1_000.0, 1_300.0, false);
        let due = write_episode(&registry, "worker-due", &due_text);
        let report = pass(
            &registry,
            &unknown("worker-due"),
            9_000.0,
            &mut alert,
            &logs,
        );
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.agents[0].since, Some(1_000.0));
        assert_eq!(report.agents[0].minutes, Some(5.0), "not advanced");
        assert!(!report.agents[0].alerted);
        assert!(!report.agents[0].alert_sent);
        assert!(!report.agents[0].would_alert);
        assert_eq!(
            report.agents[0].probe_error.as_deref(),
            Some("pane read failed (fixture)")
        );
        assert_eq!(fs::read_to_string(&due).expect("untouched"), due_text);

        // Past it and already alerted is red too, as a probed pass is.
        write_episode(
            &registry,
            "worker-alerted",
            &episode_text(1_000.0, 1_600.0, true),
        );
        let report = pass(
            &registry,
            &unknown("worker-alerted"),
            9_000.0,
            &mut alert,
            &logs,
        );
        assert!(!report.ok, "{report:?}");
        assert_eq!(report.agents[0].minutes, Some(10.0));
        assert!(report.agents[0].alerted);

        // A probe failure by itself stays ok: under the threshold, and
        // with no episode at all.
        write_episode(
            &registry,
            "worker-under",
            &episode_text(1_000.0, 1_240.0, false),
        );
        let report = pass(
            &registry,
            &unknown("worker-under"),
            9_000.0,
            &mut alert,
            &logs,
        );
        assert!(report.ok, "{report:?}");
        assert_eq!(report.agents[0].minutes, Some(4.0));
        let report = pass(
            &registry,
            &unknown("worker-none"),
            9_000.0,
            &mut alert,
            &logs,
        );
        assert!(report.ok, "{report:?}");
        assert_eq!(report.agents[0].minutes, None);

        // Beside a corrupt episode the row names both failures.
        let corrupt = write_episode(&registry, "worker-corrupt", "not json");
        let report = pass(
            &registry,
            &unknown("worker-corrupt"),
            9_000.0,
            &mut alert,
            &logs,
        );
        assert_state_failure(&report, &corrupt);
        assert!(
            report.agents[0]
                .probe_error
                .as_deref()
                .is_some_and(|error| error.starts_with("pane read failed (fixture); ")),
            "neither failure hides the other: {report:?}"
        );
        assert_eq!(
            fs::read_to_string(&corrupt).expect("left alone"),
            "not json"
        );
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
    }

    #[test]
    fn episode_times_a_pass_cannot_trust_are_state_failures() {
        let registry = registry("times");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        let blank = |name: &str| [Observation::probed(name, true, true)];
        let unknown = |name: &str| {
            [Observation::unprobed(
                name,
                "pane read failed (fixture)".to_owned(),
            )]
        };

        for (name, text) in [
            ("worker-negative", episode_text(-60.0, 0.0, false)),
            ("worker-reversed", episode_text(1_000.0, 999.0, false)),
            (
                "worker-endless",
                format!(
                    r#"{{"schema":"{SCHEMA}","since":1000.0,"last_blank_at":1e999,"alerted":false}}"#
                ),
            ),
        ] {
            let episode = write_episode(&registry, name, &text);
            assert!(current(&registry, name).is_none(), "{name}");
            let report = pass(&registry, &blank(name), 1_000.0, &mut alert, &logs);
            assert_state_failure(&report, &episode);
            assert_eq!(fs::read_to_string(&episode).expect("left alone"), text);
        }

        // A future episode, under and over the threshold, blank and
        // unprobed: never green and blind, never an alert on times no
        // pass saw, and the file is left alone.
        for (name, text) in [
            ("worker-future", episode_text(2_000.0, 2_000.0, false)),
            ("worker-future-due", episode_text(2_000.0, 2_600.0, false)),
        ] {
            let episode = write_episode(&registry, name, &text);
            let report = pass(&registry, &blank(name), 1_000.0, &mut alert, &logs);
            assert_state_failure(&report, &episode);
            let report = pass(&registry, &unknown(name), 1_000.0, &mut alert, &logs);
            assert_state_failure(&report, &episode);
            assert!(
                report.agents[0]
                    .probe_error
                    .as_deref()
                    .is_some_and(|error| error.starts_with("pane read failed (fixture); ")),
                "both failures named: {report:?}"
            );
            assert_eq!(fs::read_to_string(&episode).expect("left alone"), text);
        }
        // Status has no `now`, so it still shows the recorded span.
        let recorded = current(&registry, "worker-future-due").expect("recorded span");
        assert_eq!(recorded["minutes"], json!(10.0));

        // A clock one second behind the episode is red for that pass and
        // ordinary once it catches up.
        let text = episode_text(1_000.0, 1_000.0, false);
        let episode = write_episode(&registry, "worker-step", &text);
        let report = pass(&registry, &blank("worker-step"), 999.0, &mut alert, &logs);
        assert_state_failure(&report, &episode);
        assert_eq!(fs::read_to_string(&episode).expect("left alone"), text);
        let report = pass(&registry, &blank("worker-step"), 1_000.0, &mut alert, &logs);
        assert!(report.ok, "{report:?}");
        assert_eq!(report.agents[0].minutes, Some(0.0));
        let report = pass(&registry, &blank("worker-step"), 1_060.0, &mut alert, &logs);
        assert!(report.ok, "{report:?}");
        assert_eq!(report.agents[0].minutes, Some(1.0));
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
    }

    #[test]
    fn an_episode_at_the_cap_with_an_unknown_field_still_reads() {
        let registry = registry("at-cap");
        let mut alert = FakeAlert::default();
        let logs = RefCell::new(Vec::new());
        write_episode(&registry, "worker-a", &padded_episode(MAX_EPISODE_BYTES));
        let blank = [Observation::probed("worker-a", true, true)];
        let report = pass(&registry, &blank, 1_060.0, &mut alert, &logs);
        assert!(report.ok, "a newer v1 writer still reads: {report:?}");
        assert_eq!(report.agents[0].since, Some(1_000.0));
        assert_eq!(report.agents[0].minutes, Some(1.0));
        assert!(alert.sent.is_empty(), "{:?}", alert.sent);
    }
}
