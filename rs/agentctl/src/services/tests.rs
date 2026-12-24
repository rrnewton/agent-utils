//! `agentctl services` against a fake user manager: transient units made and remade through a
//! `systemd-run` emulation, unit files with drop-ins on disk, processes, and health answers.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use super::discover::{discover, discover_all, Kind, OptionTables};
use super::host::{Host, UnitState};
use super::pinned::{team_dir, team_pin, TeamPinMode, TeamPinOptions};
use super::prune::{prune, PruneOptions};
use super::refresh::{definition, refresh, RefreshOptions, DROP_IN};
use super::snapshot::{self, Snapshot};
use super::turnover::{
    move_global_binary, notify_env_problem, notify_message, notify_recipient, scheduled_outcome,
    turnover, warn_agent_behind_bridge, ExclusionWindow, ScheduledOutcome, TurnoverOptions,
    NOTIFY_UNIT_MAX_BYTES, NOTIFY_VERDICT_MAX_BYTES, TIMER_NOTIFY_AGENT,
};
use super::unit::{quote_word, shell_words, split_words, ExecCommand, UnitText};

const OLD: &str = "1111111111111111111111111111111111111111";
const NEW: &str = "2222222222222222222222222222222222222222";

/// The real content hash, so a same-size replacement fails a
/// snapshot proof in the fake exactly as it would on a host
/// (#3109); a length alone cannot tell two helpers apart.
fn content_sha256(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Whether a unit definition's `--bridge-state` names the same
/// directory a health check asks about, however either side spells
/// it. The real check reads the directory itself, so a unit keeping
/// the link `chat migrate-state` left behind (#3158) answers for
/// the real directory discovery resolved it to; comparing the two
/// spellings as text would make the fake lose a bridge the product
/// finds.
fn bridge_state_matches(loaded: &str, state_dir: &str) -> bool {
    let mut words = loaded.split_whitespace();
    while let Some(word) = words.next() {
        if word == "--bridge-state" {
            let Some(named) = words.next() else {
                return false;
            };
            return match (fs::canonicalize(named), fs::canonicalize(state_dir)) {
                (Ok(named), Ok(asked)) => named == asked,
                _ => named == state_dir,
            };
        }
    }
    false
}

struct Tables;

impl OptionTables for Tables {
    fn value_options(&self, path: &[&str]) -> HashSet<String> {
        let mut names: HashSet<String> = ["registry", "herdr-bin", "chdir"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let extra: &[&str] = match path {
            ["chat", "run"] | ["chat"] => &["bridge-state"],
            ["watch-agents"] => &["state-dir", "stall-minutes"],
            ["watch"] => &["state-dir", "interval"],
            ["run-headless"] => &["approval-timeout"],
            ["restore-teams"] => &["config", "startup-timeout", "cert-wait-seconds"],
            _ => &[],
        };
        names.extend(extra.iter().map(|name| (*name).to_owned()));
        names
    }
}

#[derive(Clone, Debug)]
struct FakeUnit {
    transient: bool,
    /// The transient file, or the unit file's own text.
    text: String,
    /// The unit file path (transient: under /run).
    fragment: PathBuf,
    /// The text systemd loaded: unit text plus drop-ins at the last reload.
    loaded: String,
    active: String,
    pid: Option<u32>,
}

/// One recorded turnover notify invocation.
type NotifyCall = (PathBuf, Vec<(String, String)>);

/// Send, so a fixture built on the test thread can hand its fake
/// manager to the one operation a hang budget wraps (#3437 review).
type Hook = Box<dyn FnOnce() + Send>;

struct Fake {
    units: RefCell<BTreeMap<String, FakeUnit>>,
    exes: RefCell<BTreeMap<u32, PathBuf>>,
    environs: RefCell<BTreeMap<u32, Vec<(String, String)>>>,
    /// A stopped transient unit stays loaded, as when another unit refers to it.
    sticky: Cell<bool>,
    /// `chat health` says DOWN.
    bridge_down: Cell<bool>,
    /// A binary too old to know `chat health` (#766).
    health_unsupported: RefCell<Option<PathBuf>>,
    commits: RefCell<BTreeMap<PathBuf, String>>,
    versions: RefCell<BTreeMap<PathBuf, String>>,
    discovery_calls: Cell<usize>,
    next_pid: Cell<u32>,
    clock: Cell<SystemTime>,
    drop_in_dir: PathBuf,
    /// A process started from this binary fails at once.
    crashing: RefCell<Option<PathBuf>>,
    /// systemd-run refuses a property containing this text.
    refuse_property: RefCell<Option<String>>,
    /// systemd-run reads a property back with this text replaced (#3010).
    rewrite_property: RefCell<Option<(String, String)>>,
    /// How long a restart's stop of the old process takes (clock time).
    restart_delay: Cell<Duration>,
    /// When each process started (clock time), by pid.
    starts: RefCell<BTreeMap<u32, SystemTime>>,
    /// How long after a bridge process starts its first stream event lands.
    event_delay: Cell<Duration>,
    /// How long `stop` takes (clock time).
    stop_delay: Cell<Duration>,
    /// How long a watch pass takes after its process starts, on the fake clock: the completed
    /// pass file is not readable until then (#1900).
    watch_pass_delay: Cell<Duration>,
    /// Whether the watch daemon writes `pass-progress.json` with an advancing heartbeat.
    watch_progress: Cell<bool>,
    /// Whether that heartbeat is frozen at the daemon start.
    watch_progress_frozen: Cell<bool>,
    /// How long after its process starts the daemon's first pass begins, on the fake
    /// clock: a lock wait or startup block before the first pass (#1914). Until then
    /// the progress file stays in its `starting` phase.
    watch_pass_begin_delay: Cell<Duration>,
    /// Agents the completed watch pass reports.
    watch_agent_count: Cell<usize>,
    /// Chat-health runs so far, and the run after which the bridge dies.
    health_runs: Cell<usize>,
    /// Every `chat health` argument list, so a test can prove the
    /// probe gets the unit's own `--herdr-bin` (#3094).
    health_args: RefCell<Vec<Vec<String>>>,
    die_after_health_runs: Cell<usize>,
    died: Cell<bool>,
    /// Every systemd-run and systemctl call, for assertions.
    calls: RefCell<Vec<String>>,
    /// Turnover notify invocations: (program, TURNOVER_* environment).
    notify_calls: RefCell<Vec<NotifyCall>>,
    /// #2120 test hook: a pin file written on the first unit stop, as a
    /// consumer would write it while the turnover waits on a unit.
    pin_to_write: RefCell<Option<(PathBuf, String)>>,
    /// Children by parent pid, for a script without `exec` whose shell
    /// stays the main process (#2227).
    children: RefCell<BTreeMap<u32, Vec<u32>>>,
    /// `process_children` cannot determine children at all (#2227).
    children_unknown: Cell<bool>,
    /// What `transient_units` reports (#2441).
    transient_fields: RefCell<Vec<BTreeMap<String, String>>>,
    /// A headless wrapper in a turn (#3109).
    headless_busy: Cell<bool>,
    /// Work another run does after this many `binary_commit`
    /// calls: a marker declared, a snapshot pruned, a pin moved.
    binary_commit_hook: RefCell<Option<(usize, Hook)>>,
    /// Work that lands on the first unit stop, mid-refresh.
    stop_hook: RefCell<Option<Hook>>,
    /// A unit installed on the first stop: (name, text, active).
    unit_on_stop: RefCell<Option<(String, String, bool)>>,
    /// Discovery fails from the first unit stop on, as a bus that
    /// goes away mid-refresh (#3109).
    fail_discovery_after_stop: Cell<bool>,
    discovery_failed: Cell<bool>,
}

/// `path` with any symbolic link among its directories replaced by its target, leaving the
/// rest of the path as written.
fn resolve_links(path: &Path) -> PathBuf {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        resolved.push(component);
        if fs::symlink_metadata(&resolved).is_ok_and(|meta| meta.file_type().is_symlink()) {
            if let Ok(target) = fs::read_link(&resolved) {
                resolved = target;
            }
        }
    }
    resolved
}

const UNIT_KEYS: [&str; 6] = [
    "Description",
    "After",
    "Wants",
    "Requires",
    "Before",
    "BindsTo",
];

impl Fake {
    fn new(drop_in_dir: PathBuf) -> Self {
        Self {
            units: RefCell::default(),
            exes: RefCell::default(),
            environs: RefCell::default(),
            sticky: Cell::new(false),
            bridge_down: Cell::new(false),
            health_unsupported: RefCell::new(None),
            commits: RefCell::default(),
            versions: RefCell::default(),
            discovery_calls: Cell::new(0),
            next_pid: Cell::new(100),
            clock: Cell::new(UNIX_EPOCH + Duration::from_secs(1_800_000_000)),
            drop_in_dir,
            crashing: RefCell::new(None),
            refuse_property: RefCell::new(None),
            rewrite_property: RefCell::new(None),
            restart_delay: Cell::new(Duration::ZERO),
            starts: RefCell::default(),
            watch_pass_delay: Cell::new(Duration::ZERO),
            watch_progress: Cell::new(true),
            watch_progress_frozen: Cell::new(false),
            watch_pass_begin_delay: Cell::new(Duration::ZERO),
            watch_agent_count: Cell::new(3),
            event_delay: Cell::new(Duration::ZERO),
            stop_delay: Cell::new(Duration::ZERO),
            health_runs: Cell::new(0),
            health_args: RefCell::default(),
            die_after_health_runs: Cell::new(usize::MAX),
            died: Cell::new(false),
            calls: RefCell::default(),
            notify_calls: RefCell::default(),
            pin_to_write: RefCell::new(None),
            children: RefCell::default(),
            children_unknown: Cell::new(false),
            transient_fields: RefCell::default(),
            headless_busy: Cell::new(false),
            binary_commit_hook: RefCell::new(None),
            stop_hook: RefCell::new(None),
            unit_on_stop: RefCell::new(None),
            fail_discovery_after_stop: Cell::new(false),
            discovery_failed: Cell::new(false),
        }
    }

    fn calls(&self) -> Vec<String> {
        self.calls.borrow().clone()
    }

    /// The program a command really runs: argv[0], or the command of `sh -c "exec X ..."`,
    /// with a symbolic link on its way resolved, as the kernel names `/proc/PID/exe` (#2441:
    /// a link-form unit runs through its services link).
    fn program(argv: &[String]) -> PathBuf {
        if argv[0].ends_with("/sh") && argv.len() > 2 {
            let words = shell_words(&argv[2]).unwrap();
            let command = words.iter().find(|word| word.text != "exec").unwrap();
            return resolve_links(Path::new(&command.text));
        }
        resolve_links(Path::new(&argv[0]))
    }

    fn start(&self, name: &str) {
        let mut units = self.units.borrow_mut();
        let unit = units.get_mut(name).expect("unit");
        let parsed = UnitText::parse(&unit.loaded);
        let exec = ExecCommand::parse(parsed.last("Service", "ExecStart").unwrap()).unwrap();
        let mut argv = exec.argv;
        if unit.transient {
            for word in &mut argv {
                *word = word.replace("%%", "%");
            }
        }
        let program = Self::program(&argv);
        if self.crashing.borrow().as_deref() == Some(program.as_path()) {
            unit.active = "failed".into();
            unit.pid = None;
            return;
        }
        let pid = self.next_pid.get();
        self.next_pid.set(pid + 1);
        self.starts.borrow_mut().insert(pid, self.clock.get());
        let environment: Vec<(String, String)> = parsed
            .environment()
            .unwrap()
            .into_iter()
            .map(|(name, value)| (name, value.replace("%%", "%")))
            .collect();
        // A script without `exec` keeps the shell as the main process,
        // with the service binary its child (#2227).
        let no_exec = argv[0].ends_with("/sh")
            && argv.len() > 2
            && shell_words(&argv[2]).is_ok_and(|words| {
                words
                    .iter()
                    .find(|word| !word.operator)
                    .is_some_and(|first| first.text != "exec")
            });
        if no_exec {
            let child = self.next_pid.get();
            self.next_pid.set(child + 1);
            self.starts.borrow_mut().insert(child, self.clock.get());
            self.exes.borrow_mut().insert(pid, PathBuf::from(&argv[0]));
            self.exes.borrow_mut().insert(child, program);
            self.children.borrow_mut().insert(pid, vec![child]);
            self.environs
                .borrow_mut()
                .insert(child, environment.clone());
        } else {
            self.exes.borrow_mut().insert(pid, program);
        }
        self.environs.borrow_mut().insert(pid, environment);
        unit.active = "active".into();
        unit.pid = Some(pid);
    }

    fn loaded_text(&self, name: &str, unit: &FakeUnit) -> String {
        let mut text = format!("# {}\n{}", unit.fragment.display(), unit.text);
        let directory = self.drop_in_dir.join(format!("{name}.d"));
        let mut files: Vec<PathBuf> = fs::read_dir(&directory)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        files.sort();
        for file in files {
            if file
                .extension()
                .is_some_and(|extension| extension == "conf")
            {
                text.push_str(&format!(
                    "\n# {}\n{}",
                    file.display(),
                    fs::read_to_string(&file).unwrap()
                ));
            }
        }
        text
    }

    fn add_unit_file(&self, name: &str, text: &str) {
        let mut unit = FakeUnit {
            transient: false,
            text: text.to_owned(),
            fragment: PathBuf::from(format!("/home/u/.config/systemd/user/{name}")),
            loaded: String::new(),
            active: "inactive".into(),
            pid: None,
        };
        unit.loaded = self.loaded_text(name, &unit);
        self.units.borrow_mut().insert(name.to_owned(), unit);
        Fake::start(self, name);
    }

    fn service_text(&self, name: &str) -> String {
        self.units.borrow()[name].loaded.clone()
    }

    fn pid(&self, name: &str) -> Option<u32> {
        self.units.borrow().get(name).and_then(|unit| unit.pid)
    }

    /// When the running watch daemon that owns `path` started, on the fake clock: the unit
    /// whose definition names the file's directory, else the unit of the file's kind.
    fn watch_started(&self, path: &Path) -> Option<SystemTime> {
        let units = self.units.borrow();
        let parent = path
            .parent()
            .map(|parent| parent.to_string_lossy().into_owned());
        let by_dir = parent.as_ref().and_then(|parent| {
            units.values().find(|unit| {
                unit.active == "active"
                    && !parent.is_empty()
                    && unit.loaded.contains(parent.as_str())
            })
        });
        let unit = by_dir.or_else(|| {
            units.values().find(|unit| {
                unit.active == "active"
                    && if path.ends_with("agent-watch.json") {
                        unit.loaded.contains("watch-agents")
                    } else {
                        unit.loaded.contains(" watch ")
                    }
            })
        })?;
        self.starts.borrow().get(&unit.pid?).copied()
    }
}

impl Host for Fake {
    fn service_units(&self) -> Result<Vec<String>, String> {
        if self.discovery_failed.get() {
            return Err("systemctl list-units failed: bus gone".into());
        }
        self.discovery_calls.set(self.discovery_calls.get() + 1);
        Ok(self.units.borrow().keys().cloned().collect())
    }

    fn show(&self, units: &[String]) -> Result<Vec<UnitState>, String> {
        let known = self.units.borrow();
        Ok(units
            .iter()
            .map(|name| match known.get(name) {
                Some(unit) => {
                    let parsed = UnitText::parse(&unit.loaded);
                    // #2441: a unit file whose text or drop-ins on disk differ from what was
                    // loaded at the last reload needs one, as systemd reports it.
                    let need_daemon_reload =
                        !unit.transient && self.loaded_text(name, unit) != unit.loaded;
                    UnitState {
                        id: name.clone(),
                        load_state: "loaded".into(),
                        active_state: unit.active.clone(),
                        main_pid: unit.pid,
                        fragment_path: Some(unit.fragment.clone()),
                        drop_in_paths: Vec::new(),
                        transient: unit.transient,
                        exec_start: parsed.effective("Service", "ExecStart").join(" "),
                        need_daemon_reload,
                    }
                }
                None => UnitState {
                    id: name.clone(),
                    load_state: "not-found".into(),
                    active_state: "inactive".into(),
                    ..UnitState::default()
                },
            })
            .collect())
    }

    fn cat(&self, unit: &str) -> Result<String, String> {
        self.units
            .borrow()
            .get(unit)
            .map(|unit| unit.loaded.clone())
            .ok_or_else(|| format!("No files found for {unit}."))
    }

    fn stop(&self, unit: &str) -> Result<(), String> {
        if self.fail_discovery_after_stop.get() {
            self.discovery_failed.set(true);
        }
        if let Some((path, reason)) = self.pin_to_write.borrow_mut().take() {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, format!("{reason}\n")).unwrap();
        }
        if let Some(hook) = self.stop_hook.borrow_mut().take() {
            hook();
        }
        if let Some((name, text, active)) = self.unit_on_stop.borrow_mut().take() {
            self.add_unit_file(&name, &text);
            if !active {
                let mut units = self.units.borrow_mut();
                let unit = units.get_mut(&name).unwrap();
                unit.active = "inactive".into();
                unit.pid = None;
            }
        }
        self.calls.borrow_mut().push(format!("stop {unit}"));
        self.clock.set(self.clock.get() + self.stop_delay.get());
        let mut units = self.units.borrow_mut();
        let transient = units.get(unit).is_some_and(|unit| unit.transient);
        if transient && !self.sticky.get() {
            units.remove(unit);
        } else if let Some(entry) = units.get_mut(unit) {
            entry.active = "inactive".into();
            entry.pid = None;
        }
        Ok(())
    }

    fn reset_failed(&self, unit: &str) {
        let mut units = self.units.borrow_mut();
        if units
            .get(unit)
            .is_some_and(|entry| entry.transient && entry.active == "failed")
        {
            units.remove(unit);
        }
    }

    fn restart(&self, unit: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(format!("restart {unit}"));
        // Stopping the old process takes this long inside the restart.
        self.clock.set(self.clock.get() + self.restart_delay.get());
        Fake::start(self, unit);
        Ok(())
    }

    fn start(&self, unit: &str) -> Result<(), String> {
        self.calls.borrow_mut().push(format!("start {unit}"));
        let active = self
            .units
            .borrow()
            .get(unit)
            .ok_or_else(|| format!("Unit {unit} not found."))?
            .active
            .clone();
        if active != "active" {
            Fake::start(self, unit);
        }
        Ok(())
    }

    fn transient_units(&self) -> Result<Vec<BTreeMap<String, String>>, String> {
        Ok(self.transient_fields.borrow().clone())
    }

    fn daemon_reload(&self) -> Result<(), String> {
        self.calls.borrow_mut().push("daemon-reload".into());
        let names: Vec<String> = self.units.borrow().keys().cloned().collect();
        for name in names {
            let unit = self.units.borrow()[&name].clone();
            if !unit.transient {
                let loaded = self.loaded_text(&name, &unit);
                self.units.borrow_mut().get_mut(&name).unwrap().loaded = loaded;
            }
        }
        Ok(())
    }

    fn systemd_run(&self, args: &[String]) -> Result<(), String> {
        self.calls
            .borrow_mut()
            .push(format!("systemd-run {}", args.join(" ")));
        let mut name = None;
        let mut description = None;
        let mut unit_lines = Vec::new();
        let mut service_lines = Vec::new();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if let Some(value) = arg.strip_prefix("--unit=") {
                name = Some(value.to_owned());
            } else if let Some(value) = arg.strip_prefix("--description=") {
                description = Some(value.to_owned());
            } else if arg == "-p" {
                index += 1;
                let property = match self.rewrite_property.borrow().as_ref() {
                    Some((from, to)) => args[index].replace(from, to),
                    None => args[index].clone(),
                };
                if let Some(refused) = self.refuse_property.borrow().as_deref() {
                    if property.contains(refused) {
                        return Err(format!("Unknown assignment: {property}"));
                    }
                }
                let (key, value) = property.split_once('=').unwrap();
                let value = if key == "Environment" {
                    split_words(value)
                        .map_err(|error| error.local().to_owned())?
                        .iter()
                        .map(|word| quote_word(&word.replace('%', "%%")))
                        .collect::<Vec<_>>()
                        .join(" ")
                } else {
                    value.replace('%', "%%")
                };
                let line = format!("{key}={value}");
                if UNIT_KEYS.contains(&key) {
                    unit_lines.push(line);
                } else {
                    service_lines.push(line);
                }
            } else if arg == "--" {
                index += 1;
                break;
            }
            index += 1;
        }
        let argv: Vec<String> = args[index..].to_vec();
        let name = name.ok_or("no --unit")?;
        if self.units.borrow().contains_key(&name) {
            self.calls
                .borrow_mut()
                .push(format!("refused: {name} already loaded"));
            return Err(format!("Unit {name} was already loaded"));
        }
        let mut text = String::from(
            "# This is a transient unit file, created programmatically via the systemd API. Do not edit.\n[Unit]\n",
        );
        text.push_str(&format!(
            "Description={}\n",
            description
                .unwrap_or_else(|| format!("[systemd-run] {}", argv.join(" ")))
                .replace('%', "%%")
        ));
        for line in unit_lines {
            text.push_str(&format!("{line}\n"));
        }
        text.push_str("\n[Service]\n");
        for line in service_lines {
            text.push_str(&format!("{line}\n"));
        }
        let exec = ExecCommand {
            prefix: String::new(),
            argv: argv.iter().map(|word| word.replace('%', "%%")).collect(),
        };
        text.push_str(&format!("ExecStart=\nExecStart={}\n", exec.render()));
        let fragment = PathBuf::from(format!("/run/user/1000/systemd/transient/{name}"));
        let unit = FakeUnit {
            transient: true,
            loaded: format!("# {}\n{text}", fragment.display()),
            text,
            fragment,
            active: "inactive".into(),
            pid: None,
        };
        self.units.borrow_mut().insert(name.clone(), unit);
        Fake::start(self, &name);
        Ok(())
    }

    fn binary_commit(&self, binary: &Path) -> Option<String> {
        let pending = self.binary_commit_hook.borrow_mut().take();
        if let Some((left, hook)) = pending {
            if left == 0 {
                hook();
            } else {
                *self.binary_commit_hook.borrow_mut() = Some((left - 1, hook));
            }
        }
        if let Some(commit) = self.commits.borrow().get(binary) {
            return Some(commit.clone());
        }
        if let Ok(target) = fs::read_link(binary) {
            if let Some(commit) = self.commits.borrow().get(&target) {
                return Some(commit.clone());
            }
        }
        if !binary.to_string_lossy().contains("/snapshots/") {
            if let Ok(bytes) = fs::read(binary) {
                let known = self.commits.borrow();
                if let Some((_, commit)) = known
                    .iter()
                    .find(|(path, _)| fs::read(path).is_ok_and(|other| other == bytes))
                {
                    return Some(commit.clone());
                }
            }
        }
        // A link-form unit's binary runs through its services link (#2441).
        let binary = if binary.to_string_lossy().contains("/links/") {
            resolve_links(binary)
        } else {
            binary.to_path_buf()
        };
        self.commits.borrow().get(&binary).cloned().or_else(|| {
            // Snapshot binaries report their snapshot's commit, named by its (possibly staged,
            // dot-prefixed) directory; NEW unless it is one of the other test commits (#2441).
            let text = binary.to_string_lossy().into_owned();
            let (_, rest) = text.split_once("/snapshots/")?;
            let name = rest.split('/').next().unwrap_or("");
            // A snapshot that stands there reports its own commit;
            // a staged one has no manifest yet, so its directory
            // name is matched against the commits the test knows.
            if let Some(commit) = binary
                .parent()
                .and_then(|bin| bin.parent())
                .and_then(|dir| fs::read(dir.join("snapshot.json")).ok())
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|document| document["commit"].as_str().map(str::to_owned))
            {
                return Some(commit);
            }
            let mut known: Vec<String> = self.commits.borrow().values().cloned().collect();
            known.extend([NEW.to_owned(), THIRD.to_owned(), FOURTH.to_owned()]);
            Some(
                known
                    .into_iter()
                    .find(|commit| commit.len() >= 12 && name.contains(&commit[..12]))
                    .unwrap_or_else(|| NEW.to_owned()),
            )
        })
    }

    fn binary_version(&self, binary: &Path) -> Option<String> {
        if let Some(version) = self.versions.borrow().get(binary) {
            return Some(version.clone());
        }
        self.binary_commit(binary)
            .map(|commit| format!("agentctl 0.2.2\ncommit {commit}\n"))
    }

    fn file_sha256(&self, path: &Path) -> Option<String> {
        crate::subagents::read_regular_file(path)
            .ok()
            .flatten()
            .map(|bytes| content_sha256(&bytes))
    }

    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        let now = self
            .clock
            .get()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs_f64();
        if path.ends_with("pass-progress.json") {
            // The daemon writes this at daemon start (#1914) and keeps its
            // heartbeat advancing; its first pass begins `watch_pass_begin_delay`
            // after the process starts (a lock wait before it, in `starting`).
            if !self.watch_progress.get() {
                return None;
            }
            let started = self.watch_started(path)?;
            let daemon_started = started.duration_since(UNIX_EPOCH).unwrap().as_secs_f64();
            let pass_started = daemon_started + self.watch_pass_begin_delay.get().as_secs_f64();
            let heartbeat = if self.watch_progress_frozen.get() {
                daemon_started
            } else {
                now
            };
            return Some(
                serde_json::to_vec(&json!({
                    "schema": "agentctl-watch-progress/v1",
                    "daemon_started_at": daemon_started,
                    "pass_started_at": pass_started,
                    "heartbeat_at": heartbeat,
                    "phase": if now >= pass_started { "pass" } else { "starting" },
                }))
                .unwrap(),
            );
        }
        if path.ends_with("agent-watch.json") || path.ends_with("health.json") {
            // The watcher completes a pass `watch_pass_delay` after its process starts.
            let started = self.watch_started(path)?;
            if self.clock.get() < started + self.watch_pass_delay.get() {
                return None;
            }
            return Some(
                serde_json::to_vec(
                    &json!({"checked_at": now, "agents": self.watch_agent_count.get()}),
                )
                .unwrap(),
            );
        }
        fs::read(path).ok()
    }

    fn process_exe(&self, pid: u32) -> Option<PathBuf> {
        self.exes.borrow().get(&pid).cloned()
    }

    fn process_children(&self, pid: u32) -> Option<Vec<u32>> {
        if self.children_unknown.get() {
            return None;
        }
        Some(
            self.children
                .borrow()
                .get(&pid)
                .cloned()
                .unwrap_or_default(),
        )
    }

    fn process_environ(&self, pid: u32) -> Option<Vec<(String, String)>> {
        self.environs.borrow().get(&pid).cloned()
    }

    fn run(
        &self,
        _program: &Path,
        args: &[String],
        _environment: &[(String, String)],
    ) -> Result<(i32, String), String> {
        if _environment
            .iter()
            .any(|(name, _)| name.starts_with("TURNOVER_"))
        {
            self.notify_calls
                .borrow_mut()
                .push((_program.to_path_buf(), _environment.to_vec()));
            return Ok((0, String::new()));
        }
        assert!(args.iter().any(|arg| arg == "health"));
        self.health_args.borrow_mut().push(args.to_vec());
        if self.health_unsupported.borrow().as_deref() == Some(_program) {
            return Ok((2, "unknown command health".to_owned()));
        }
        self.health_runs.set(self.health_runs.get() + 1);
        if !self.died.get() && self.health_runs.get() > self.die_after_health_runs.get() {
            self.died.set(true);
            let state_dir = args
                .windows(2)
                .find(|pair| pair[0] == "--bridge-state")
                .map(|pair| pair[1].as_str())
                .unwrap_or("");
            let unit = self
                .units
                .borrow()
                .iter()
                .find(|(_, unit)| {
                    unit.loaded.contains("chat run")
                        && unit.active == "active"
                        && bridge_state_matches(&unit.loaded, state_dir)
                })
                .map(|(name, _)| name.clone());
            if let Some(unit) = unit {
                Fake::start(self, &unit);
            }
        }
        let state_dir = args
            .windows(2)
            .find(|pair| pair[0] == "--bridge-state")
            .map(|pair| pair[1].as_str())
            .unwrap_or("");
        let pid = self
            .units
            .borrow()
            .values()
            .find(|unit| {
                unit.loaded.contains("chat run")
                    && unit.active == "active"
                    && bridge_state_matches(&unit.loaded, state_dir)
            })
            .and_then(|unit| unit.pid);
        if self.bridge_down.get() {
            return Ok((
                1,
                json!({"verdict": "down", "problems": {"down": ["target lead is not registered"]}})
                    .to_string(),
            ));
        }
        let started = pid.and_then(|pid| self.starts.borrow().get(&pid).copied());
        let age = match started {
            Some(started) if self.clock.get() >= started + self.event_delay.get() => 1,
            _ => 3_600,
        };
        Ok((
            0,
            json!({
                "verdict": "ok",
                "problems": {"down": [], "degraded": []},
                "service": {"running": true, "pid": pid},
                "event_stream": {"last_item_age_seconds": age},
            })
            .to_string(),
        ))
    }

    fn headless_status(&self, _socket: &Path) -> Result<Value, String> {
        let pid = self
            .units
            .borrow()
            .values()
            .find(|unit| unit.loaded.contains("run-headless") && unit.active == "active")
            .and_then(|unit| unit.pid);
        Ok(
            json!({"ok": true, "status": if self.headless_busy.get() { "working" } else { "idle" }, "busy": self.headless_busy.get(), "wrapper_pid": pid}),
        )
    }

    fn now(&self) -> SystemTime {
        self.clock.get()
    }

    fn sleep(&self, duration: Duration) {
        self.clock.set(self.clock.get() + duration);
    }
}

struct World {
    _temporary: Temporary,
    root: PathBuf,
    registry: PathBuf,
    fake: Fake,
    snapshot: Snapshot,
}

/// A directory removed when dropped.
struct Temporary(PathBuf);

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700));
        // Snapshot files are read-only; make them removable first.
        fn unlock(path: &Path) {
            if let Ok(entries) = fs::read_dir(path) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o700));
                        unlock(&path);
                    }
                }
            }
        }
        unlock(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn temporary(label: &str) -> Temporary {
    let path = std::env::temp_dir().join(format!(
        "agentctl-services-{label}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&path).unwrap();
    // Discovery names a unit's directory the way a running process
    // reports it, physically, so a fixture under a linked temporary
    // directory has to name itself the same way.
    Temporary(fs::canonicalize(&path).unwrap())
}

/// Fake release outputs and a snapshot built from them.
fn make_snapshot(host: &dyn Host, root: &Path, work: &Path) -> Snapshot {
    make_snapshot_at(host, root, work, NEW)
}

/// A snapshot of `commit` from fake release outputs under `work`.
fn make_snapshot_at(host: &dyn Host, root: &Path, work: &Path, commit: &str) -> Snapshot {
    let release = work.join("release");
    fs::create_dir_all(&release).unwrap();
    for name in [
        "agentctl",
        "agentctl-slack-outbound",
        "agentctl-slack-plugin",
    ] {
        fs::write(release.join(name), format!("#!/bin/sh\necho {name}\n")).unwrap();
    }
    let manifest = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
    )
    .unwrap();
    snapshot::install_snapshot(
        host,
        root,
        commit,
        &release,
        &manifest,
        &json!({"test": true}),
    )
    .expect("snapshot")
}

fn transient_args(unit: &str, description: &str, props: &[&str], argv: &[&str]) -> Vec<String> {
    let mut args = vec![
        format!("--unit={unit}"),
        format!("--description={description}"),
    ];
    for prop in props {
        args.push("-p".into());
        args.push((*prop).to_owned());
    }
    args.push("--".into());
    args.extend(argv.iter().map(|word| (*word).to_owned()));
    args
}

fn world() -> World {
    let temporary = temporary("world");
    let base = temporary.0.clone();
    let root = base.join("root");
    let registry = base.join("team/.agentctl");
    fs::create_dir_all(&registry).unwrap();
    let fake = Fake::new(base.join("drop-ins"));
    let snapshot = make_snapshot(&fake, &root, &base);
    let old = "/state/bin/agentctl-old";
    fake.commits
        .borrow_mut()
        .insert(PathBuf::from(old), OLD.to_owned());
    let registry_text = registry.to_string_lossy().into_owned();
    // A bridge, as an operator makes one: a `sh -c` script with its log redirection.
    fake.systemd_run(&transient_args(
        "bridge.service",
        "chat bridge for the team",
        &[
            "Restart=on-failure",
            &format!("WorkingDirectory={}", base.join("team").display()),
            "Environment=\"AGENTCTL_HOME=/state/home-old\" \"PATH=/team/bin:/usr/bin:/bin\" \"HOME=/home/u\"",
        ],
        &[
            "/bin/sh",
            "-c",
            &format!(
                "exec {old} --registry {registry_text} --herdr-bin /team/bin/herdr chat run --bridge-state /state/bridge --offer-reply-command 2>>/state/logs/bridge.log"
            ),
        ],
    ))
    .unwrap();
    // A watcher run directly, with a relative registry and a 50% marker in its description.
    fake.systemd_run(&transient_args(
        "watch.service",
        "agent watch at 50% duty",
        &[&format!("WorkingDirectory={}", base.join("team").display())],
        &[
            old,
            "watch-agents",
            "--state-dir",
            "/state/watch",
            "--stall-minutes",
            "60",
        ],
    ))
    .unwrap();
    // Units that are not this registry's services.
    fake.systemd_run(&transient_args(
        "other-team.service",
        "another registry",
        &[],
        &[old, "--registry", "/elsewhere/.agentctl", "watch-agents"],
    ))
    .unwrap();
    fake.systemd_run(&transient_args(
        "sleeper.service",
        "not agentctl",
        &[],
        &["/bin/sleep", "100"],
    ))
    .unwrap();
    World {
        _temporary: temporary,
        root,
        registry,
        fake,
        snapshot,
    }
}

fn options(world: &World) -> RefreshOptions {
    RefreshOptions {
        snapshot: world.snapshot.clone(),
        only: Vec::new(),
        dry_run: false,
        force: false,
        health_timeout: Duration::from_secs(60),
        health_timeouts: std::collections::BTreeMap::new(),
        continue_after_rollback: false,
        headless_wait: Duration::from_secs(30),
        refreshes_dir: world.root.join("refreshes"),
        links_dir: snapshot::links_dir(&world.root),
        drop_in_dir: world.fake.drop_in_dir.clone(),
        interrupted: None,
        pin_check: None,
        defer_check: None,
        // Tests of a normal move; the CLI default (no reload) is tested on its own.
        allow_reload: true,
        outbound_moves: std::collections::BTreeMap::new(),
    }
}

#[test]
fn snapshot_is_complete_private_and_selected_as_newest() {
    let world = world();
    let snapshot = &world.snapshot;
    assert!(snapshot.path.ends_with(format!("snapshots/{}", &NEW[..12])));
    for (relative, mode) in [
        (snapshot::AGENTCTL, 0o500),
        (snapshot::OUTBOUND, 0o500),
        (snapshot::PLUGIN, 0o500),
        (snapshot::MANIFEST, 0o400),
        ("snapshot.json", 0o400),
    ] {
        let metadata = fs::metadata(snapshot.path.join(relative)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o777, mode, "{relative}");
    }
    assert_eq!(snapshot.document["commit"], NEW);
    assert!(snapshot.sha256(snapshot::PLUGIN).is_some());
    assert_eq!(snapshot::select(&world.root, None).unwrap().commit, NEW);
    assert_eq!(
        snapshot::select(&world.root, Some(&NEW[..9]))
            .unwrap()
            .commit,
        NEW
    );
    assert!(snapshot::select(&world.root, Some("2222")).is_err());
    // Staging leftovers never count; a second install of the same
    // complete snapshot succeeds against it (#2110).
    let again = make_snapshot(&world.fake, &world.root, &world._temporary.0);
    assert_eq!(again.path, snapshot.path);
    let leftovers: Vec<String> = fs::read_dir(snapshot::snapshots_dir(&world.root))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(leftovers, [&NEW[..12]]);
}

#[test]
fn a_snapshot_whose_binary_reports_another_commit_is_not_installed() {
    let temporary = temporary("wrong-commit");
    let fake = Fake::new(temporary.0.join("drop-ins"));
    let release = temporary.0.join("release");
    fs::create_dir_all(&release).unwrap();
    for name in [
        "agentctl",
        "agentctl-slack-outbound",
        "agentctl-slack-plugin",
    ] {
        fs::write(release.join(name), "#!/bin/sh\n").unwrap();
    }
    // The fake reports NEW for snapshot binaries, so building "OLD" must fail its check.
    let error = snapshot::install_snapshot(
        &fake,
        &temporary.0.join("root"),
        OLD,
        &release,
        b"{}",
        &json!({}),
    )
    .unwrap_err();
    assert!(error.contains("reports commit"), "{error}");
    assert!(snapshot::list(&temporary.0.join("root")).is_empty());
    let entries = fs::read_dir(temporary.0.join("root/snapshots"))
        .unwrap()
        .count();
    assert_eq!(entries, 0, "the staging directory is removed");
}

/// Fake release outputs for a direct snapshot install.
fn fake_release(work: &Path) -> PathBuf {
    let release = work.join("release");
    fs::create_dir_all(&release).unwrap();
    for name in [
        "agentctl",
        "agentctl-slack-outbound",
        "agentctl-slack-plugin",
    ] {
        fs::write(release.join(name), format!("#!/bin/sh\necho {name}\n")).unwrap();
    }
    release
}

fn slack_manifest() -> Vec<u8> {
    fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"))
        .unwrap()
}

#[test]
fn an_incomplete_snapshot_leftover_is_moved_aside_and_does_not_block() {
    // #2110: a dead builder left the snapshot directory half-built;
    // the next builder moves it aside and lands a complete snapshot.
    let temporary = temporary("incomplete-leftover");
    let fake = Fake::new(temporary.0.join("drop-ins"));
    let root = temporary.0.join("root");
    let destination = snapshot::snapshots_dir(&root).join(&NEW[..12]);
    fs::create_dir_all(destination.join("bin")).unwrap();
    fs::write(destination.join("bin/agentctl"), "half-built\n").unwrap();
    let release = fake_release(&temporary.0);
    let installed = snapshot::install_snapshot(
        &fake,
        &root,
        NEW,
        &release,
        &slack_manifest(),
        &json!({"test": true}),
    )
    .expect("incomplete leftover must not block the build");
    assert_eq!(installed.commit, NEW);
    assert!(destination.join("snapshot.json").is_file());
    let asides: Vec<PathBuf> = fs::read_dir(snapshot::snapshots_dir(&root))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with(".incomplete-"))
        })
        .collect();
    assert_eq!(asides.len(), 1, "the leftover was moved aside: {asides:?}");
    assert_eq!(
        fs::read_to_string(asides[0].join("bin/agentctl")).unwrap(),
        "half-built\n"
    );
    assert_eq!(snapshot::list(&root).len(), 1);
}

/// A `Host` safe to share between builder threads (#2110): snapshot
/// installation only needs commit reporting, hashes, files and time.
struct ConcurrentHost;

impl Host for ConcurrentHost {
    fn service_units(&self) -> Result<Vec<String>, String> {
        Err("unused".to_owned())
    }
    fn show(&self, _units: &[String]) -> Result<Vec<super::host::UnitState>, String> {
        Ok(Vec::new())
    }
    fn cat(&self, _unit: &str) -> Result<String, String> {
        Err("unused".to_owned())
    }
    fn stop(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
    fn reset_failed(&self, _unit: &str) {}
    fn restart(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
    fn start(&self, _unit: &str) -> Result<(), String> {
        Ok(())
    }
    fn daemon_reload(&self) -> Result<(), String> {
        Ok(())
    }
    fn systemd_run(&self, _args: &[String]) -> Result<(), String> {
        Ok(())
    }
    fn binary_commit(&self, binary: &Path) -> Option<String> {
        binary
            .to_string_lossy()
            .contains("/snapshots/")
            .then(|| NEW.to_owned())
    }
    fn file_sha256(&self, path: &Path) -> Option<String> {
        crate::subagents::read_regular_file(path)
            .ok()
            .flatten()
            .map(|bytes| content_sha256(&bytes))
    }
    fn read_file(&self, path: &Path) -> Option<Vec<u8>> {
        fs::read(path).ok()
    }
    fn process_exe(&self, _pid: u32) -> Option<PathBuf> {
        None
    }
    fn process_children(&self, _pid: u32) -> Option<Vec<u32>> {
        Some(Vec::new())
    }
    fn process_environ(&self, _pid: u32) -> Option<Vec<(String, String)>> {
        None
    }
    fn run(
        &self,
        _program: &Path,
        _args: &[String],
        _environment: &[(String, String)],
    ) -> Result<(i32, String), String> {
        Ok((0, String::new()))
    }
    fn headless_status(&self, _socket: &Path) -> Result<Value, String> {
        Ok(json!({"ok": true}))
    }
    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_800_000_000)
    }
    fn sleep(&self, _duration: Duration) {}
}

#[test]
fn two_concurrent_builders_share_one_complete_snapshot() {
    // #2110: two builders of the same commit at once (a turnover and a
    // host-wide build on the same timer) both succeed, against the one
    // complete snapshot the lock serialised them into.
    let temporary = temporary("concurrent-builders");
    let root = temporary.0.join("root");
    let release = fake_release(&temporary.0);
    let host = std::sync::Arc::new(ConcurrentHost);
    let handles: Vec<_> = (0..2)
        .map(|_| {
            let host = host.clone();
            let root = root.clone();
            let release = release.clone();
            std::thread::spawn(move || {
                snapshot::install_snapshot(
                    &*host,
                    &root,
                    NEW,
                    &release,
                    &slack_manifest(),
                    &json!({"test": true}),
                )
            })
        })
        .collect();
    for handle in handles {
        let installed = handle.join().unwrap().expect("every builder succeeds");
        assert_eq!(installed.commit, NEW);
    }
    let snapshots = snapshot::list(&root);
    assert_eq!(snapshots.len(), 1, "one complete snapshot: {snapshots:?}");
    assert!(snapshots[0].path.join("snapshot.json").is_file());
    assert_eq!(
        snapshot::select(&root, Some(&NEW[..9])).unwrap().commit,
        NEW
    );
}

#[test]
fn discovers_only_this_registrys_agentctl_services() {
    let world = world();
    let (services, unreadable) = discover(&world.fake, &Tables, &world.registry).unwrap();
    assert!(unreadable.is_empty(), "{unreadable:?}");
    let units: Vec<&str> = services
        .iter()
        .map(|service| service.unit.as_str())
        .collect();
    assert_eq!(units, ["bridge.service", "watch.service"]);
    let bridge = &services[0];
    assert_eq!(bridge.kind, Kind::Bridge);
    assert_eq!(bridge.binary, PathBuf::from("/state/bin/agentctl-old"));
    assert_eq!(bridge.bridge_state, Some(PathBuf::from("/state/bridge")));
    assert_eq!(bridge.plugin_home(), Some(PathBuf::from("/state/home-old")));
    assert_eq!(bridge.log.as_deref(), Some("2>>/state/logs/bridge.log"));
    let watcher = &services[1];
    assert_eq!(watcher.kind, Kind::Watcher);
    assert_eq!(watcher.state_dir, Some(PathBuf::from("/state/watch")));
}

#[test]
fn discovery_resolves_a_units_paths_where_its_chdir_lands() {
    // A hand-written unit with `-C` and relative paths after it. The
    // bridge runs against the team's registry and state, so a filtered
    // listing has to find it there rather than dropping it, and
    // host-wide turnover mustn't group it under a registry it never
    // touches or health-check a state directory that isn't its own.
    // The binary word alone stays against WorkingDirectory, because
    // systemd resolves the executable before the process changes
    // directory.
    let temporary = temporary("chdir");
    let base = temporary.0.clone();
    let team = base.join("team");
    let registry = team.join(".agentctl");
    fs::create_dir_all(team.join("inner")).unwrap();
    fs::create_dir_all(&registry).unwrap();
    let fake = Fake::new(base.join("drop-ins"));
    fake.add_unit_file(
        "bridge.service",
        &format!(
            "[Service]\nEnvironment=\"AGENTCTL_HOME=plugin-home\" \"HOME={}\"\n\
             ExecStart=bin/agentctl-old -C team --registry ./.agentctl \
             --herdr-bin ./bin/herdr chat run --bridge-state state\nWorkingDirectory={}\n",
            base.join("home").display(),
            base.display()
        ),
    );
    fake.add_unit_file(
        "watch.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old -C team/inner -C .. \
             watch-agents --state-dir watch-state\nWorkingDirectory={}\n",
            base.display()
        ),
    );
    fake.add_unit_file(
        "headless.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --chdir=team run-headless \
             coordinator\nWorkingDirectory={}\n",
            base.display()
        ),
    );
    fake.add_unit_file(
        "restore.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old -C team restore-teams \
             --config teams.json --registry ./.agentctl --registry other/.agentctl\n\
             WorkingDirectory={}\n",
            base.display()
        ),
    );

    let (services, unreadable) = discover(&fake, &Tables, &registry).unwrap();
    assert!(unreadable.is_empty(), "{unreadable:?}");
    let units: Vec<&str> = services
        .iter()
        .map(|service| service.unit.as_str())
        .collect();
    assert_eq!(
        units,
        ["bridge.service", "headless.service", "watch.service"],
        "the filtered listing lost a service that runs here"
    );
    let bridge = &services[0];
    assert_eq!(bridge.registry, registry);
    assert_eq!(bridge.bridge_state, Some(team.join("state")));
    assert_eq!(bridge.directory, team);
    assert_eq!(bridge.working_directory, base);
    assert_eq!(bridge.binary, base.join("bin/agentctl-old"));
    assert_eq!(bridge.plugin_home(), Some(team.join("plugin-home")));
    assert_eq!(
        services[1].registry, registry,
        "the bare default follows -C"
    );
    assert_eq!(services[2].state_dir, Some(team.join("watch-state")));

    let (all, _) = discover_all(&fake, &Tables).unwrap();
    let restore = all
        .iter()
        .find(|service| service.unit == "restore.service")
        .expect("restore-teams discovered");
    let teams = restore.restore_teams.as_ref().expect("its teams");
    assert_eq!(teams.configs, [team.join("teams.json")]);
    assert_eq!(teams.filters, [registry, team.join("other/.agentctl")]);
}

#[test]
fn discovery_finds_hand_written_adv_units_beside_rendered_ones() {
    // Agentctl renders the old spellings and keeps doing so, but a
    // person copying the new help into a unit of their own shouldn't
    // lose that service from turnover or a filtered listing. The
    // parsed subcommand is the canonical one either way, and the
    // unit's own arguments stay as written.
    let temporary = temporary("adv-units");
    let base = temporary.0.clone();
    let registry = base.join("team/.agentctl");
    fs::create_dir_all(&registry).unwrap();
    let fake = Fake::new(base.join("drop-ins"));
    for (name, exec) in [
        (
            "rendered-watch.service",
            format!(
                "/state/bin/agentctl-old --registry {} watch-agents --state-dir /state/watch",
                registry.display()
            ),
        ),
        (
            "adv-watch.service",
            format!(
                "/state/bin/agentctl-old --registry {} adv ops watch-agents \
                 --state-dir /state/watch-two",
                registry.display()
            ),
        ),
        (
            "adv-bridge.service",
            format!(
                "/state/bin/agentctl-old --registry {} adv chat run --state /state/bridge",
                registry.display()
            ),
        ),
        (
            "adv-restore.service",
            format!(
                "/state/bin/agentctl-old adv recovery restore-teams \
                 --registry {} --registry {}",
                registry.display(),
                base.join("other/.agentctl").display()
            ),
        ),
    ] {
        fake.add_unit_file(
            name,
            &format!(
                "[Service]\nExecStart={exec}\nWorkingDirectory={}\n",
                base.display()
            ),
        );
    }

    let (services, unreadable) = discover(&fake, &Tables, &registry).unwrap();
    assert!(unreadable.is_empty(), "{unreadable:?}");
    let units: Vec<&str> = services
        .iter()
        .map(|service| service.unit.as_str())
        .collect();
    assert_eq!(
        units,
        [
            "adv-bridge.service",
            "adv-watch.service",
            "rendered-watch.service"
        ]
    );
    let bridge = &services[0];
    assert_eq!(bridge.kind, Kind::Bridge);
    assert_eq!(bridge.subcommand, ["chat", "run"]);
    // The legacy `--state` is the bridge state, not another registry.
    assert_eq!(bridge.bridge_state, Some(PathBuf::from("/state/bridge")));
    assert_eq!(bridge.registry, registry);
    assert!(
        bridge.args.iter().any(|word| word == "adv"),
        "the unit's own spelling was rewritten: {:?}",
        bridge.args
    );
    assert_eq!(services[1].kind, Kind::Watcher);
    assert_eq!(services[1].subcommand, ["watch-agents"]);
    assert_eq!(
        services[1].state_dir,
        Some(PathBuf::from("/state/watch-two"))
    );
    assert_eq!(services[2].subcommand, ["watch-agents"]);

    let (all, _) = discover_all(&fake, &Tables).unwrap();
    let restore = all
        .iter()
        .find(|service| service.unit == "adv-restore.service")
        .expect("adv restore-teams discovered");
    assert_eq!(restore.kind, Kind::Restore);
    assert_eq!(restore.subcommand, ["restore-teams"]);
    let teams = restore.restore_teams.as_ref().expect("its teams");
    assert_eq!(teams.filters, [registry, base.join("other/.agentctl")]);
}

#[test]
fn discovery_resolves_the_registry_the_way_the_command_does() {
    // Folding the `-C` chain into a base only answers where a unit
    // runs. Which registry it runs against is the real command's
    // resolution from there: an explicit spelling other than the bare
    // one, then the unit's own `AGENTCTL_REGISTRY`, then the upward
    // walk stopping before its home. Joining the bare default onto
    // the base instead attributed a nested unit to a directory that
    // doesn't exist and ignored its environment entirely, and the
    // filtered listing dropped it either way.
    let temporary = temporary("registry-resolution");
    let base = temporary.0.clone();
    let home = base.join("home");
    let team = home.join("team");
    let inner = team.join("inner");
    let registry = team.join(".agentctl");
    let env_registry = home.join("env-registry");
    let elsewhere = base.join("elsewhere");
    for directory in [
        &registry,
        &inner,
        &env_registry,
        &home.join(".agentctl"),
        &home.join("lonely/inner"),
        &base.join(".agentctl"),
        &elsewhere.join(".agentctl"),
        &elsewhere.join("sub"),
    ] {
        fs::create_dir_all(directory).unwrap();
    }
    std::os::unix::fs::symlink(elsewhere.join("sub"), base.join("link")).unwrap();
    std::os::unix::fs::symlink(&inner, base.join("into")).unwrap();
    let fake = Fake::new(base.join("drop-ins"));
    let unit = |name: &str, environment: &str, exec: &str, working: &Path| {
        fake.add_unit_file(
            name,
            &format!(
                "[Service]\nEnvironment={environment}\nExecStart={exec}\nWorkingDirectory={}\n",
                working.display()
            ),
        );
    };
    let own_home = format!("\"HOME={}\"", home.display());
    let carrying = format!(
        "\"HOME={}\" \"AGENTCTL_REGISTRY={}\"",
        home.display(),
        env_registry.display()
    );
    let binary = "/state/bin/agentctl-old";
    // Nested under the project, in the shapes the old guess missed:
    // no registry at all, the explicit bare spelling (the unset one),
    // an empty environment value, and the single-team restore, which
    // discovers like everything else.
    unit(
        "nested.service",
        &own_home,
        &format!("{binary} -C team/inner run-headless coordinator"),
        &home,
    );
    unit(
        "bare.service",
        &own_home,
        &format!("{binary} -C team/inner --registry .agentctl watch"),
        &home,
    );
    unit(
        "env-empty.service",
        &format!("\"HOME={}\" \"AGENTCTL_REGISTRY=\"", home.display()),
        &format!("{binary} -C team/inner watch-agents"),
        &home,
    );
    unit(
        "restore.service",
        &own_home,
        &format!("{binary} -C team/inner restore"),
        &home,
    );
    // The unit's own environment wins over the walk, absolute or
    // relative to where the command runs, and a script's assignment
    // is that environment too, over `Environment=` and empty included.
    unit(
        "env.service",
        &carrying,
        &format!("{binary} -C team/inner watch-agents"),
        &home,
    );
    unit(
        "env-relative.service",
        &format!(
            "\"HOME={}\" \"AGENTCTL_REGISTRY=../../env-registry\"",
            home.display()
        ),
        &format!("{binary} -C team/inner run-headless coordinator"),
        &home,
    );
    unit("script-set.service", &own_home, &format!("/bin/sh -c \"AGENTCTL_REGISTRY={} exec {binary} -C team/inner run-headless coordinator\"", env_registry.display()), &home);
    unit("script.service", &carrying, &format!("/bin/sh -c \"AGENTCTL_REGISTRY= exec {binary} -C team/inner run-headless coordinator\""), &home);
    // An explicit spelling beats the environment, the walk stops
    // before the unit's home (whose `.agentctl` is the plugin home,
    // with a decoy above it), and a unit whose home is empty checks
    // only where it stands.
    unit(
        "explicit.service",
        &carrying,
        &format!("{binary} -C team/inner --registry ./.agentctl watch-agents"),
        &home,
    );
    unit(
        "lonely.service",
        "\"HOME=../..\"",
        &format!("{binary} -C lonely/inner run-headless coordinator"),
        &home,
    );
    unit(
        "no-home.service",
        "\"HOME=\"",
        &format!("{binary} -C team/inner run-headless coordinator"),
        &home,
    );
    // The kernel's reading, not a lexical one. `-C link -C ..` lands
    // beside the link's target, a link into the project walks up the
    // project rather than the tree holding the link, and a `..` in an
    // argument path stays as written.
    unit(
        "link.service",
        &own_home,
        &format!("{binary} -C link -C .. watch-agents --state-dir state"),
        &base,
    );
    unit(
        "into.service",
        &own_home,
        &format!("{binary} -C into run-headless coordinator"),
        &base,
    );
    unit(
        "dots.service",
        &own_home,
        &format!("{binary} --registry link/../named chat run --bridge-state link/../state"),
        &base,
    );
    // `restore-teams` has no discovery in the real command, so neither
    // the walk nor the environment may choose a team for it here.
    unit(
        "restore-teams.service",
        &carrying,
        &format!("{binary} -C team/inner restore-teams --config teams.json --registry .agentctl"),
        &home,
    );

    let (services, unreadable) = discover_all(&fake, &Tables).unwrap();
    assert!(unreadable.is_empty(), "{unreadable:?}");
    let found = |name: &str| {
        services
            .iter()
            .find(|service| service.unit == name)
            .unwrap_or_else(|| panic!("{name} discovered"))
    };
    for (name, expected) in [
        ("nested.service", &registry),
        ("bare.service", &registry),
        ("env-empty.service", &registry),
        ("restore.service", &registry),
        ("script.service", &registry),
        ("into.service", &registry),
        ("env.service", &env_registry),
        ("script-set.service", &env_registry),
    ] {
        assert_eq!(&found(name).registry, expected, "{name}");
    }
    assert_eq!(
        found("env-relative.service").registry,
        inner.join("../../env-registry")
    );
    assert_eq!(found("explicit.service").registry, inner.join(".agentctl"));
    assert_eq!(
        found("lonely.service").registry,
        home.join("lonely/inner/.agentctl")
    );
    assert_eq!(found("no-home.service").registry, inner.join(".agentctl"));
    assert_eq!(found("link.service").directory, elsewhere);
    assert_eq!(found("link.service").registry, elsewhere.join(".agentctl"));
    assert_eq!(
        found("link.service").state_dir,
        Some(elsewhere.join("state"))
    );
    assert_eq!(found("dots.service").registry, base.join("link/../named"));
    assert_eq!(
        found("dots.service").bridge_state,
        Some(base.join("link/../state"))
    );
    let teams = found("restore-teams.service");
    assert_eq!(teams.registry, inner.join(".agentctl"));
    let teams = teams.restore_teams.as_ref().expect("its teams");
    assert_eq!(teams.configs, [inner.join("teams.json")]);
    assert!(teams.filters.is_empty(), "a bare .agentctl filters nothing");

    // The point of the resolution: a listing for the team's registry
    // finds every unit that runs against it, and only those.
    let (filtered, _) = discover(&fake, &Tables, &registry).unwrap();
    let units: Vec<&str> = filtered
        .iter()
        .map(|service| service.unit.as_str())
        .collect();
    assert_eq!(
        units,
        [
            "bare.service",
            "env-empty.service",
            "into.service",
            "nested.service",
            "restore.service",
            "script.service"
        ]
    );
    // And the `..` a unit spells still matches the directory the kernel
    // would open, even while that registry doesn't stand.
    let (dots, _) = discover(&fake, &Tables, &elsewhere.join("named")).unwrap();
    assert_eq!(
        dots.iter()
            .map(|service| service.unit.as_str())
            .collect::<Vec<_>>(),
        ["dots.service"]
    );
}

#[test]
fn list_reports_binary_commit_and_snapshot_state() {
    let world = world();
    let (document, text) = super::list(&world.fake, &Tables, &world.registry, &world.root).unwrap();
    let rows = document["services"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["commit"], OLD);
    assert_eq!(rows[0]["running_binary_matches"], true);
    assert_eq!(rows[0]["newest_snapshot"]["on_snapshot"], false);
    assert!(
        text.contains("NOT on the newest snapshot (22222222)"),
        "{text}"
    );
    assert!(text.contains("plugins   /state/home-old"), "{text}");
}

#[test]
fn refresh_moves_each_service_keeping_every_argument_and_variable() {
    let world = world();
    let before_bridge = world.fake.service_text("bridge.service");
    let before_watch = world.fake.service_text("watch.service");
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let report = refresh(&world.fake, &services, &options(&world)).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let rows = report.document["services"].as_array().unwrap();
    // The watcher goes first.
    assert_eq!(rows[0]["unit"], "watch.service");
    assert!(
        rows.iter().all(|row| row["action"] == "refreshed"),
        "{rows:?}"
    );

    let new = world.snapshot.agentctl().to_string_lossy().into_owned();
    let home = world.snapshot.home().to_string_lossy().into_owned();
    let bridge = world.fake.service_text("bridge.service");
    let expected_bridge = before_bridge
        .replace("/state/bin/agentctl-old", &new)
        .replace("/state/home-old", &home);
    assert_eq!(
        definition(&UnitText::parse(&bridge), true).unwrap(),
        definition(&UnitText::parse(&expected_bridge), true).unwrap()
    );
    // #3094 bridge-herdr-path: the whole-definition comparison above
    // already proves the replay kept it, and the health probe gets
    // the same binary the unit names.
    assert!(bridge.contains("--herdr-bin /team/bin/herdr"), "{bridge}");
    assert!(
        world.fake.health_args.borrow().iter().any(|args| {
            args.windows(2)
                .any(|pair| pair[0] == "--herdr-bin" && pair[1] == "/team/bin/herdr")
        }),
        "{:?}",
        world.fake.health_args.borrow()
    );
    let watch = world.fake.service_text("watch.service");
    assert_eq!(
        definition(&UnitText::parse(&watch), true).unwrap(),
        definition(
            &UnitText::parse(&before_watch.replace("/state/bin/agentctl-old", &new)),
            true
        )
        .unwrap()
    );
    // The description's percent sign survived the round trip, escaped as systemd writes it.
    assert!(
        watch.contains("Description=agent watch at 50%% duty"),
        "{watch}"
    );
    assert!(report
        .text
        .contains("11111111 /state/bin/agentctl-old -> 22222222"));

    // The backup and rollback commands were written, and replaying the rollback works.
    let run = PathBuf::from(report.document["run_directory"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(run.join("bridge.service.before")).unwrap(),
        before_bridge
    );
    let rollback = fs::read_to_string(run.join("ROLLBACK.sh")).unwrap();
    assert!(
        rollback.contains("systemctl --user stop bridge.service"),
        "{rollback}"
    );
    assert!(rollback.contains("/state/bin/agentctl-old"), "{rollback}");
    assert!(
        rollback.contains("AGENTCTL_HOME=/state/home-old"),
        "{rollback}"
    );
    assert!(run.join("report.json").exists());
    // A check unit ran before each real change and is gone.
    let calls = world.fake.calls();
    assert!(calls
        .iter()
        .any(|call| call.contains("--unit=agentctl-services-check-")));
    assert!(!world
        .fake
        .units
        .borrow()
        .keys()
        .any(|unit| unit.starts_with("agentctl-services-check-")));

    // A second refresh finds both current and changes nothing.
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let calls_before = world.fake.calls().len();
    let again = refresh(&world.fake, &services, &options(&world)).unwrap();
    assert_eq!(again.exit_code, 0);
    assert!(again.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["action"] == "current"));
    assert_eq!(world.fake.calls().len(), calls_before);
}

#[test]
fn dry_run_changes_and_writes_nothing() {
    let world = world();
    let before = world.fake.service_text("bridge.service");
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut dry = options(&world);
    dry.dry_run = true;
    let report = refresh(&world.fake, &services, &dry).unwrap();
    assert_eq!(report.exit_code, 0);
    assert!(report.text.contains("(dry run)"));
    assert!(
        report
            .text
            .contains("systemd-run --user --unit=bridge.service"),
        "{}",
        report.text
    );
    assert_eq!(world.fake.service_text("bridge.service"), before);
    assert!(world
        .fake
        .calls()
        .iter()
        .all(|call| !call.starts_with("stop")));
    assert!(!world.root.join("refreshes").exists());
}

fn add_repair_watch_with_interval(world: &World, interval: u64) {
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "repair-watch.service",
        &format!(
            "[Unit]\nDescription=repair watch\n\n[Service]\nEnvironment=PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} watch --state-dir /state/repairwatch --interval {interval}\nRestart=on-failure\n"
        ),
    );
}

#[test]
fn a_slow_first_watch_pass_gets_a_scaled_health_window() {
    // #1890: a kind=watch unit's first pass on a large registry takes
    // longer than the plain 120 s window; the window scales from its
    // configured interval (600 + 90), so a healthy slow pass refreshes.
    let world = world();
    add_repair_watch_with_interval(&world, 600);
    world.fake.watch_pass_delay.set(Duration::from_secs(300));
    // The old daemon has long since completed a pass, so the preflight passes.
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        report.document["services"][0]["action"], "refreshed",
        "{}",
        report.text
    );
}

#[test]
fn an_explicit_per_unit_health_timeout_wins_over_the_scaled_window() {
    // #1890: --health-timeout-for names the window exactly, even when
    // the scaled window would have waited longer.
    let world = world();
    add_repair_watch_with_interval(&world, 600);
    world.fake.watch_pass_delay.set(Duration::from_secs(300));
    // No progress proof either: only a completed pass could prove health.
    world.fake.watch_progress.set(false);
    // The old daemon has long since completed a pass, so the preflight passes.
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    only.health_timeouts
        .insert("repair-watch".to_owned(), Duration::from_secs(30));
    let report = refresh(&world.fake, &services, &only).unwrap();
    // The exact 30 s window governs the forward check (and the rollback
    // check, which therefore also fails): the scaled 690 s never applies.
    assert!(
        report.text.contains("no healthy state within 30 s"),
        "{}",
        report.text
    );
    assert_eq!(report.exit_code, 4, "{}", report.text);
}

#[test]
fn refresh_skips_a_service_pinned_at_its_turn() {
    // #2120 at the refresh layer: the pin check runs immediately
    // before each service, so the bridge is skipped untouched while
    // the watcher ahead of it refreshes.
    let world = world();
    let bridge_before = world.fake.service_text("bridge.service");
    let mut refresh_options = options(&world);
    refresh_options.pin_check = Some(std::sync::Arc::new(|_, service| {
        Ok((service.unit == "bridge.service").then(|| "held at its turn".to_owned()))
    }));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let report = refresh(&world.fake, &services, &refresh_options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let rows = report.document["services"].as_array().unwrap();
    let bridge = rows
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(bridge["action"], "skipped");
    assert!(
        bridge["reason"]
            .as_str()
            .unwrap()
            .contains("held at its turn"),
        "{bridge:?}"
    );
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    assert!(
        rows.iter()
            .any(|row| row["unit"] == "watch.service" && row["action"] == "refreshed"),
        "{rows:?}"
    );
}

#[test]
fn turnover_continues_past_a_completed_rollback() {
    // #1890: one unit's rollback no longer stops the whole run; the
    // remaining units still move and the rollback is reported at the end.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    // Fabricate the candidate snapshot so the build step reuses it
    // (as in turnover_refreshes_bridges_last_and_notifies_in_order).
    let release = world._temporary.0.join("release");
    fs::create_dir_all(&release).unwrap();
    for name in [
        "agentctl",
        "agentctl-slack-outbound",
        "agentctl-slack-plugin",
    ] {
        fs::write(release.join(name), format!("#!/bin/sh\necho {name}\n")).unwrap();
    }
    let destination = world.root.join("snapshots").join(&new[..12]);
    fs::create_dir_all(destination.join("bin")).unwrap();
    fs::create_dir_all(destination.join("home/plugins/slack")).unwrap();
    for (from, to) in [
        ("agentctl", snapshot::AGENTCTL),
        ("agentctl-slack-outbound", snapshot::OUTBOUND),
        ("agentctl-slack-plugin", snapshot::PLUGIN),
    ] {
        fs::copy(release.join(from), destination.join(to)).unwrap();
        fs::set_permissions(destination.join(to), fs::Permissions::from_mode(0o500)).unwrap();
    }
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
        destination.join(snapshot::MANIFEST),
    )
    .unwrap();
    let files: serde_json::Map<String, Value> = [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ]
    .into_iter()
    .map(|relative| {
        (
            relative.to_owned(),
            json!({"sha256": world.fake.file_sha256(&destination.join(relative)), "bytes": fs::metadata(destination.join(relative)).unwrap().len()}),
        )
    })
    .collect();
    fs::write(
        destination.join("snapshot.json"),
        json!({
            "schema": snapshot::SNAPSHOT_SCHEMA,
            "commit": new,
            "built_at": 1_800_000_000_u64,
            "source": {"test": true},
            "files": files,
        })
        .to_string(),
    )
    .unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(destination.join(snapshot::AGENTCTL), new.clone());
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    // Every unit starts from the candidate binary, and it crashes: the
    // watcher group rolls back first, and the bridge group must still be
    // attempted (and roll back too) instead of never being tried.
    *world.fake.crashing.borrow_mut() = Some(destination.join(snapshot::AGENTCTL));
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let rolled = report.document["rolled_back"].as_array().unwrap();
    assert!(
        rolled.iter().any(|unit| unit == "watch.service")
            && rolled.iter().any(|unit| unit == "bridge.service"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("rolled back and left on the old binary:"),
        "{}",
        report.text
    );
    // #3010: the alert names the rolled-back units and why.
    let failed = turnover_notifies(&world, "run-failed");
    assert!(!failed.is_empty(), "{}", report.text);
    assert!(
        failed.iter().all(|environment| {
            !environment["TURNOVER_UNIT"].is_empty()
                && environment["TURNOVER_VERDICT"].starts_with("exit-1: ")
                && environment["TURNOVER_VERDICT"].contains("rolled-back: ")
        }),
        "{failed:?}"
    );
    assert!(
        failed.iter().any(|environment| {
            environment["TURNOVER_UNIT"].contains("watch.service")
                && environment["TURNOVER_UNIT"].contains("bridge.service")
        }),
        "{failed:?}"
    );
}

#[test]
fn a_failed_health_check_rolls_back_and_stops_the_run() {
    let world = world();
    let before_watch = world.fake.service_text("watch.service");
    let before_bridge = world.fake.service_text("bridge.service");
    *world.fake.crashing.borrow_mut() = Some(world.snapshot.agentctl());
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let report = refresh(&world.fake, &services, &options(&world)).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let rows = report.document["services"].as_array().unwrap();
    assert_eq!(rows[0]["unit"], "watch.service");
    assert_eq!(rows[0]["action"], "rolled-back", "{rows:?}");
    assert_eq!(rows[1]["action"], "not-attempted");
    // The watcher runs its old binary again with its old definition; the bridge was never touched.
    assert_eq!(
        definition(
            &UnitText::parse(&world.fake.service_text("watch.service")),
            true
        )
        .unwrap(),
        definition(&UnitText::parse(&before_watch), true).unwrap()
    );
    let pid = world.fake.pid("watch.service").unwrap();
    assert_eq!(
        world.fake.process_exe(pid),
        Some(PathBuf::from("/state/bin/agentctl-old"))
    );
    assert_eq!(world.fake.service_text("bridge.service"), before_bridge);
    assert!(report.text.contains("rolled back to"), "{}", report.text);
}

/// Add the repair watch (`agentctl watch`, kind `watch`) as a unit file.
fn add_repair_watch(world: &World) {
    let registry = world.registry.to_string_lossy().into_owned();
    let state = world._temporary.0.join("repair-watch-state");
    fs::create_dir_all(&state).unwrap();
    world.fake.add_unit_file(
        "repair-watch.service",
        &format!(
            "[Unit]\nDescription=repair watch\n\n[Service]\nEnvironment=PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} watch --interval 60 --state-dir {}\nRestart=on-failure\n",
            state.display()
        ),
    );
}

#[test]
fn repair_watch_first_pass_slower_than_the_health_window_still_refreshes() {
    // #1900: a first pass over a large registry (4000 records on the fake clock: 600 s)
    // exceeds the 120 s health window. The new daemon began its pass after the restart
    // and its heartbeat advances, so health passes instead of rolling back a healthy
    // process. This rolled back before the progress proof.
    let world = world();
    add_repair_watch(&world);
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.watch_agent_count.set(4000);
    // The old daemon has long since completed a pass, so the preflight passes.
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let repair = services
        .iter()
        .find(|service| service.unit == "repair-watch.service")
        .unwrap();
    assert_eq!(repair.kind, Kind::Watch);
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        report.document["services"][0]["action"], "refreshed",
        "{}",
        report.text
    );
    assert!(
        report.document["services"][0]["health"]
            .as_str()
            .unwrap()
            .contains("in progress"),
        "{}",
        report.text
    );
}

#[test]
fn a_watch_blocked_before_its_first_pass_still_refreshes() {
    // #1914: the first pass waits on a lock for 600 s after the process starts,
    // so no pass begins within the window at all. The daemon's heartbeat has
    // advanced from daemon start (phase `starting`) since the restart, so
    // health passes instead of rolling back a live process. Before the fix the
    // progress proof required a begun pass and this rolled back.
    let world = world();
    add_repair_watch(&world);
    world
        .fake
        .watch_pass_begin_delay
        .set(Duration::from_secs(600));
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    // The old daemon has long since completed a pass, so the preflight passes.
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        report.document["services"][0]["action"], "refreshed",
        "{}",
        report.text
    );
    assert!(
        report.document["services"][0]["health"]
            .as_str()
            .unwrap()
            .contains("health proof daemon-start-progress"),
        "{}",
        report.text
    );
}

#[test]
fn a_watcher_blocked_before_its_first_pass_still_refreshes() {
    // #1914: the same starting-phase proof for `watch-agents` (kind `watcher`).
    let world = world();
    world
        .fake
        .watch_pass_begin_delay
        .set(Duration::from_secs(600));
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "refreshed");
}

#[test]
fn a_watch_frozen_before_its_first_pass_still_rolls_back() {
    // #1914: a daemon stuck before its first pass, heartbeat frozen at daemon
    // start, is not a healthy daemon: health fails and it rolls back.
    let world = world();
    add_repair_watch(&world);
    world
        .fake
        .watch_pass_begin_delay
        .set(Duration::from_secs(600));
    world.fake.watch_progress_frozen.set(true);
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_ne!(report.exit_code, 0, "{}", report.text);
    assert!(
        matches!(
            report.document["services"][0]["action"].as_str(),
            Some("rolled-back" | "rollback-failed")
        ),
        "{}",
        report.text
    );
    let pid = world.fake.pid("repair-watch.service").unwrap();
    assert_eq!(
        world.fake.process_exe(pid),
        Some(PathBuf::from("/state/bin/agentctl-old"))
    );
}

#[test]
fn watcher_first_pass_slower_than_the_health_window_still_refreshes() {
    // #1900: the same progress proof for `watch-agents` (kind `watcher`).
    let world = world();
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.watch_agent_count.set(4000);
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "refreshed");
}

#[test]
fn watch_health_window_scales_with_its_interval_without_a_progress_file() {
    // #1900: kind `watch` gets the scaled window too (interval 60 -> 150 s), so a
    // 140 s first pass from a daemon that writes no progress file still completes.
    let world = world();
    add_repair_watch(&world);
    world.fake.watch_progress.set(false);
    world.fake.watch_pass_delay.set(Duration::from_secs(140));
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "refreshed");
    assert!(
        report.document["services"][0]["health"]
            .as_str()
            .unwrap()
            .contains("pass completed"),
        "{}",
        report.text
    );
}

#[test]
fn a_watch_that_never_begins_a_pass_still_rolls_back() {
    // #1900: no progress file and no completed pass within the window: rollback stays.
    let world = world();
    add_repair_watch(&world);
    world.fake.watch_progress.set(false);
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_ne!(report.exit_code, 0, "{}", report.text);
    // The old definition and binary are restored; the old daemon's own first pass is
    // just as slow, so its rollback health may also time out (rollback-failed).
    assert!(
        matches!(
            report.document["services"][0]["action"].as_str(),
            Some("rolled-back" | "rollback-failed")
        ),
        "{}",
        report.text
    );
    let pid = world.fake.pid("repair-watch.service").unwrap();
    assert_eq!(
        world.fake.process_exe(pid),
        Some(PathBuf::from("/state/bin/agentctl-old"))
    );
}

#[test]
fn a_watch_with_a_frozen_heartbeat_still_rolls_back() {
    // #1900: a pass that began but whose heartbeat never advances is a stuck pass,
    // not a healthy one (coordinator's strict rule: at least two advances).
    let world = world();
    add_repair_watch(&world);
    world.fake.watch_progress_frozen.set(true);
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.sleep(Duration::from_secs(3600));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["repair-watch.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_ne!(report.exit_code, 0, "{}", report.text);
    assert!(
        matches!(
            report.document["services"][0]["action"].as_str(),
            Some("rolled-back" | "rollback-failed")
        ),
        "{}",
        report.text
    );
    let pid = world.fake.pid("repair-watch.service").unwrap();
    assert_eq!(
        world.fake.process_exe(pid),
        Some(PathBuf::from("/state/bin/agentctl-old"))
    );
}

#[test]
fn a_property_systemd_run_refuses_stops_before_the_unit_is_touched() {
    let world = world();
    let before = world.fake.service_text("watch.service");
    let pid = world.fake.pid("watch.service");
    *world.fake.refuse_property.borrow_mut() = Some("WorkingDirectory".into());
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["watch".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1);
    assert_eq!(report.document["services"][0]["action"], "failed-unchanged");
    assert_eq!(world.fake.service_text("watch.service"), before);
    assert_eq!(world.fake.pid("watch.service"), pid);
    assert!(!world
        .fake
        .calls()
        .iter()
        .any(|call| call == "stop watch.service"));
}

#[test]
fn only_names_an_existing_service() {
    let world = world();
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["sleeper".into()];
    assert!(refresh(&world.fake, &services, &only).is_err());
}

#[test]
fn a_unit_file_service_gets_a_drop_in_and_loses_it_on_rollback() {
    let world = world();
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "headless.service",
        &format!(
            "[Unit]\nDescription=headless wrapper\n\n[Service]\nEnvironment=PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} run-headless --approval-timeout 600 lead\nRestart=on-failure\n"
        ),
    );
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let headless = services
        .iter()
        .find(|service| service.unit == "headless.service")
        .unwrap();
    assert_eq!(headless.kind, Kind::Headless);
    assert_eq!(headless.agent.as_deref(), Some("lead"));

    let mut only = options(&world);
    only.only = vec!["headless.service".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let drop_in = world
        .fake
        .drop_in_dir
        .join("headless.service.d")
        .join(DROP_IN);
    let content = fs::read_to_string(&drop_in).unwrap();
    assert!(content.contains("ExecStart=\n"), "{content}");
    // #2441: the drop-in names the unit's services link, which points at the snapshot.
    let link = snapshot::links_dir(&world.root).join("headless.service");
    assert!(
        content.contains(&link.join("bin/agentctl").to_string_lossy().into_owned()),
        "{content}"
    );
    assert!(!content.contains(NEW), "{content}");
    assert_eq!(fs::read_link(&link).unwrap(), world.snapshot.path);
    let pid = world.fake.pid("headless.service").unwrap();
    assert_eq!(world.fake.process_exe(pid), Some(world.snapshot.agentctl()));
    let calls = world.fake.calls();
    assert!(calls.contains(&"daemon-reload".to_owned()));
    assert!(calls.contains(&"restart headless.service".to_owned()));

    // Now a refresh that fails its check: the drop-in is removed and the old binary runs again.
    fs::remove_file(&drop_in).unwrap();
    world.fake.daemon_reload().unwrap();
    world.fake.restart("headless.service").unwrap();
    *world.fake.crashing.borrow_mut() = Some(world.snapshot.agentctl());
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "rolled-back");
    assert!(!drop_in.exists());
    let pid = world.fake.pid("headless.service").unwrap();
    assert_eq!(
        world.fake.process_exe(pid),
        Some(PathBuf::from("/state/bin/agentctl-old"))
    );
}

/// A transient watcher whose `sh -c` script has no `exec`: the shell
/// stays the main process and agentctl runs as its child (#2227).
fn add_shelled_watcher(world: &World) {
    world
        .fake
        .systemd_run(&transient_args(
            "shelled.service",
            "watcher in a shell",
            &[&format!(
                "WorkingDirectory={}",
                world._temporary.0.join("team").display()
            )],
            &[
                "/bin/sh",
                "-c",
                "/state/bin/agentctl-old watch-agents --state-dir /state/shelled 2>>/state/logs/shelled.log",
            ],
        ))
        .unwrap();
}

#[test]
fn refresh_finds_the_agentctl_child_of_a_shell_without_exec() {
    let world = world();
    add_shelled_watcher(&world);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    assert!(services
        .iter()
        .any(|service| service.unit == "shelled.service"));
    let mut only = options(&world);
    only.only = vec!["shelled.service".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "refreshed");
}

#[test]
fn refresh_reports_unknowable_children_instead_of_a_timeout() {
    // #2227: children that cannot be determined at all are reported as
    // unknowable at once, not waited out as a health timeout.
    let world = world();
    add_shelled_watcher(&world);
    world.fake.children_unknown.set(true);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["shelled.service".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("could not be determined"),
        "{}",
        report.text
    );
    assert!(report.text.contains("unknowable"), "{}", report.text);
    assert!(
        !report.text.contains("no healthy state within"),
        "{}",
        report.text
    );
}

#[test]
fn definitions_compare_words_not_quoting() {
    let left = UnitText::parse("[Service]\nExecStart=/bin/a \"b c\"\nEnvironment=X=1 Y=2\n");
    let right = UnitText::parse(
        "[Service]\nExecStart=\"/bin/a\" 'b c'\nEnvironment=\"X=1\"\nEnvironment=Y=2\n",
    );
    assert_eq!(
        definition(&left, false).unwrap(),
        definition(&right, false).unwrap()
    );
}

#[test]
fn refresh_health_window_counts_from_the_new_process_start() {
    // #795: stopping the old bridge takes 100 s inside the restart and
    // its first stream event lands 45 s after the new process starts.
    // A 120 s health window counted from the restart call would expire
    // before that event; counted from the process start it does not.
    let world = world();
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "slowbridge.service",
        &format!(
            "[Unit]\nDescription=slow bridge\n\n[Service]\nEnvironment=PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} chat run --bridge-state /state/slowbridge\nRestart=on-failure\n"
        ),
    );
    world.fake.restart_delay.set(Duration::from_secs(100));
    world.fake.event_delay.set(Duration::from_secs(45));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["slowbridge.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = &report.document["services"][0];
    assert_eq!(row["action"], "refreshed", "{row}");
    assert!(
        row["health"].as_str().unwrap().contains("100 s"),
        "the report says how long the stop took: {row}"
    );
}

#[test]
fn refresh_does_not_count_the_stop_as_stay_up_time() {
    // #795 review: the stay-up soak (SOAK) must be measured from the
    // new process's start, not from before the stop. A 100 s stop and
    // a first passing probe must not count as the process staying up:
    // when it dies seconds later, the refresh must fail, not succeed.
    let world = world();
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "slowbridge.service",
        &format!(
            "[Unit]\nDescription=slow bridge\n\n[Service]\nEnvironment=PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} chat run --bridge-state /state/slowbridge\nRestart=on-failure\n"
        ),
    );
    world.fake.restart_delay.set(Duration::from_secs(100));
    // Preflight (run 1) and the first forward probe (run 2) pass; the
    // process dies before the next probe.
    world.fake.die_after_health_runs.set(2);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["slowbridge.service".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(
        report.document["services"][0]["action"], "rolled-back",
        "{}",
        report.text
    );
}

#[test]
fn refresh_health_window_counts_from_the_new_process_start_transient() {
    // #795: same window rule on the transient path, where the time is
    // spent stopping and unloading the old unit.
    let world = world();
    world.fake.stop_delay.set(Duration::from_secs(100));
    world.fake.event_delay.set(Duration::from_secs(45));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["bridge".into()];
    only.health_timeout = Duration::from_secs(120);
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = &report.document["services"][0];
    assert_eq!(row["action"], "refreshed", "{row}");
    assert!(
        row["health"].as_str().unwrap().contains("100 s"),
        "the report says how long the stop took: {row}"
    );
}

#[test]
fn a_unit_that_stays_loaded_after_stop_is_started_again_from_its_own_definition() {
    let world = world();
    let before = world.fake.service_text("watch.service");
    world.fake.sticky.set(true);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["watch.service".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let row = &report.document["services"][0];
    assert_eq!(row["action"], "rolled-back", "{row}");
    assert!(
        row["error"].as_str().unwrap().contains("stays loaded"),
        "{row}"
    );
    assert_eq!(world.fake.service_text("watch.service"), before);
    let pid = world.fake.pid("watch.service").unwrap();
    assert_eq!(
        world.fake.process_exe(pid),
        Some(PathBuf::from("/state/bin/agentctl-old"))
    );
    assert!(world
        .fake
        .calls()
        .contains(&"start watch.service".to_owned()));
}

#[test]
fn a_service_unhealthy_before_the_refresh_is_left_alone() {
    let world = world();
    let before = world.fake.service_text("bridge.service");
    world.fake.bridge_down.set(true);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["bridge".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "failed-unchanged");
    assert!(
        report.text.contains("not healthy before the refresh"),
        "{}",
        report.text
    );
    assert_eq!(world.fake.service_text("bridge.service"), before);
    assert!(!world.fake.calls().iter().any(|call| call.contains("check")));
}

#[test]
fn a_bridge_whose_old_binary_lacks_chat_health_refreshes() {
    let world = world();
    *world.fake.health_unsupported.borrow_mut() = Some(PathBuf::from("/state/bin/agentctl-old"));
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["bridge".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "refreshed");
}

#[test]
fn a_crashing_snapshot_rolls_back_a_bridge_whose_old_binary_lacks_chat_health() {
    let world = world();
    *world.fake.health_unsupported.borrow_mut() = Some(PathBuf::from("/state/bin/agentctl-old"));
    *world.fake.crashing.borrow_mut() = Some(world.snapshot.agentctl());
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["bridge".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(report.document["services"][0]["action"], "rolled-back");
}

#[test]
fn an_interrupted_refresh_attempts_nothing_more() {
    let world = world();
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut interrupted = options(&world);
    interrupted.interrupted = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
        true,
    )));
    let report = refresh(&world.fake, &services, &interrupted).unwrap();
    assert_eq!(report.exit_code, 1);
    assert!(report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row["action"] == "not-attempted"));
    // #3010: the first unit carries the interrupt as its reason, so a
    // turnover alert can name it; the rest were left after it.
    let rows = report.document["services"].as_array().unwrap();
    assert_eq!(rows[0]["reason"], "the refresh was interrupted");
    assert!(
        rows[1..]
            .iter()
            .all(|row| row["reason"] == "not attempted after the failure above"),
        "{rows:?}"
    );
    assert!(world
        .fake
        .calls()
        .iter()
        .all(|call| !call.starts_with("stop")));
}

#[test]
fn a_transient_unit_with_a_drop_in_is_refused() {
    let world = world();
    let (mut services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let watcher = services
        .iter_mut()
        .find(|service| service.unit == "watch.service")
        .unwrap();
    watcher.text.push_str("\n# /home/u/.config/systemd/user.control/watch.service.d/50-CPUQuota.conf\n[Service]\nCPUQuota=50%\n");
    watcher.parsed = UnitText::parse(&watcher.text);
    let error = super::refresh::plan(
        watcher,
        &world.snapshot,
        &world.fake.drop_in_dir,
        &snapshot::links_dir(&world.root),
        false,
    )
    .unwrap_err();
    assert!(error.local().contains("drop-ins"), "{error}");
}

#[test]
fn the_bridge_must_run_with_the_snapshots_plugin_home() {
    let world = world();
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let bridge = services
        .iter()
        .find(|service| service.unit == "bridge.service")
        .unwrap();
    let pid = world.fake.pid("bridge.service").unwrap();
    // The old process runs with the old home; a check that expects the snapshot's must fail.
    let expected = vec![(
        "AGENTCTL_HOME".to_owned(),
        world.snapshot.home().to_string_lossy().into_owned(),
    )];
    let error = super::refresh::health(
        &world.fake,
        bridge,
        Path::new("/state/bin/agentctl-old"),
        Path::new("/state/bin/agentctl-old"),
        &expected,
        UNIX_EPOCH,
        UNIX_EPOCH,
        Duration::from_secs(60),
    )
    .unwrap_err();
    assert!(
        error.contains(&format!(
            "process {pid} runs with AGENTCTL_HOME /state/home-old"
        )),
        "{error}"
    );
}

/// A real checkout with two commits: OLD, then NEW touching the crate.
fn turnover_checkout(base: &Path) -> (PathBuf, String, String) {
    let checkout = base.join("checkout");
    fs::create_dir_all(checkout.join("rs/agentctl")).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(args)
            .env("GIT_CONFIG_COUNT", "2")
            .env("GIT_CONFIG_KEY_0", "user.email")
            .env("GIT_CONFIG_VALUE_0", "turnover@test")
            .env("GIT_CONFIG_KEY_1", "user.name")
            .env("GIT_CONFIG_VALUE_1", "turnover")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {:?}: {}",
            args,
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "--quiet"]);
    fs::write(checkout.join("rs/agentctl/code.rs"), "old\n").unwrap();
    fs::write(checkout.join("README.md"), "one\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "one"]);
    let old = git(&["rev-parse", "HEAD"]);
    fs::write(checkout.join("rs/agentctl/code.rs"), "new\n").unwrap();
    fs::write(checkout.join("README.md"), "two\n").unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "two"]);
    let new = git(&["rev-parse", "HEAD"]);
    (checkout, old, new)
}

fn turnover_options(world: &World, checkout: PathBuf) -> TurnoverOptions {
    TurnoverOptions {
        root: world.root.clone(),
        drop_in_dir: world.fake.drop_in_dir.clone(),
        checkout,
        revision: "HEAD".to_owned(),
        cargo: PathBuf::from("cargo"),
        work_dir: world.root.clone(),
        keep_work: false,
        report_only: true,
        dry_run: false,
        health_timeout: Duration::from_secs(60),
        health_timeouts: std::collections::BTreeMap::new(),
        headless_wait: Duration::from_secs(30),
        notify: None,
        global_binary: None,
        interrupted: None,
        allow_reload: false,
        global_only: false,
        adopt_unknown_global: false,
        exclude_window: None,
    }
}

#[test]
fn turnover_report_decides_per_unit_and_names_pins() {
    // #1179: host-wide discovery across registries, change-aware
    // decisions, and a second registry's pin honoured and named.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    // A second registry with a watcher and a whole-registry pin.
    let other_registry = world._temporary.0.join("other/.agentctl");
    fs::create_dir_all(&other_registry).unwrap();
    fs::write(
        other_registry.join("turnover.pin"),
        "owner-managed bridge\n",
    )
    .unwrap();
    world.fake.add_unit_file(
        "other-watch.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir /state/other-watch\nWorkingDirectory=/tmp\n",
            other_registry.display()
        ),
    );
    let options = turnover_options(&world, checkout);
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 74, "{}", report.text);
    let rows = report.document["services"].as_array().unwrap();
    let by_unit = |unit: &str| rows.iter().find(|row| row["unit"] == unit).expect(unit);
    assert_eq!(by_unit("bridge.service")["decision"], "refresh");
    assert_eq!(
        by_unit("bridge.service")["changed_paths"],
        json!(["rs/agentctl/code.rs"])
    );
    assert_eq!(by_unit("bridge.service")["running_commit"], old);
    assert_eq!(by_unit("bridge.service")["candidate_commit"], new);
    assert_eq!(by_unit("other-watch.service")["decision"], "pinned");
    assert!(
        by_unit("other-watch.service")["detail"]
            .as_str()
            .unwrap()
            .contains("owner-managed bridge"),
        "{report:?}"
    );
    assert!(
        report.text.contains("pinned: owner-managed bridge"),
        "{}",
        report.text
    );
    // Discovery saw both registries' units in one pass.
    let (all, _) = discover_all(&world.fake, &Tables).unwrap();
    assert!(all
        .iter()
        .any(|service| service.unit == "other-watch.service"));
}

#[test]
fn a_piped_or_dangling_turnover_pin_refuses_the_run() {
    // #3437 review: turnover read the same pins verify refuses
    // through the host's degrading read, so a FIFO hung the run
    // and a dangling link read as absence — the unit somebody
    // pinned restarted. Each case gets its own world, because
    // `read_pins` reads the registry pin first: a dangling
    // `turnover.pin` can only ever name itself, so asking its
    // error for the collection left the collection uncovered and
    // the assertion impossible. Fixture setup stands outside the
    // hang budget, which wraps the piped turnover alone.
    let turnover_world = || {
        let world = world();
        let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
        world
            .fake
            .commits
            .borrow_mut()
            .insert(PathBuf::from("/state/bin/agentctl-old"), old);
        let options = turnover_options(&world, checkout);
        (world, options)
    };

    let (world, options) = turnover_world();
    let pin = world.registry.join("turnover.pin");
    crate::restore::pipe_at(&pin);
    let piped = crate::restore::without_hanging(
        "turnover piped pin",
        std::slice::from_ref(&pin),
        move || turnover(&world.fake, &Tables, &options).unwrap_err(),
    );
    assert!(
        piped.contains(&format!(
            "cannot read {}: not a regular file",
            pin.display()
        )),
        "{piped}"
    );

    // A dangling registry pin refuses by its own name, and only
    // that name: nothing in this error can supply the plural.
    let (world, options) = turnover_world();
    let pin = world.registry.join("turnover.pin");
    std::os::unix::fs::symlink(world.registry.join("gone"), &pin).unwrap();
    let dangling = turnover(&world.fake, &Tables, &options).unwrap_err();
    assert!(
        dangling.contains(&format!("cannot read {}", pin.display())),
        "{dangling}"
    );
    assert!(!dangling.contains("turnover-pins"), "{dangling}");

    // A dangling collection is the case prune's walk exists for:
    // the registry pin is genuinely absent, each unit leaf under
    // the moved directory answers absent too, and only the walk
    // can say the collection doesn't resolve.
    let (world, options) = turnover_world();
    assert!(!world.registry.join("turnover.pin").exists());
    let collection = world.registry.join("turnover-pins");
    std::os::unix::fs::symlink(world.registry.join("gone"), &collection).unwrap();
    let dangling = turnover(&world.fake, &Tables, &options).unwrap_err();
    assert!(
        dangling.contains(&format!("pin {}/", collection.display()))
            && dangling.contains(".pin cannot be read:")
            && dangling.contains(&format!(
                "{} does not resolve to a directory",
                collection.display()
            )),
        "{dangling}"
    );
}

#[test]
fn turnover_report_is_unchanged_when_only_unrelated_paths_moved() {
    // Reply 274: no affecting change, no restart; the row says since when.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    // The candidate is the OLD commit: nothing can have changed.
    let mut options = turnover_options(&world, checkout);
    options.revision = old.clone();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    let rows = report.document["services"].as_array().unwrap();
    assert!(
        rows.iter().all(|row| row["decision"] == "unchanged"),
        "{}",
        report.text
    );
    // The units are unchanged; the report still exits behind because
    // neither registry gardens (#2878: no keeper, no timer, no pin).
    let gardening = report.document["gardening"].as_array().unwrap();
    assert!(
        gardening
            .iter()
            .all(|row| row["state"] == "behind" && row["fix"] == "agentctl tabs enable"),
        "{}",
        report.text
    );
    assert_eq!(report.exit_code, 74, "{}", report.text);
}

#[test]
fn turnover_scheduled_outcomes_map_every_exit_code() {
    // #1220: 0 and 74 complete a scheduled run; 1, 4 and 75 fail it.
    assert_eq!(scheduled_outcome(0), ScheduledOutcome::Success);
    assert_eq!(scheduled_outcome(74), ScheduledOutcome::Success);
    assert_eq!(scheduled_outcome(1), ScheduledOutcome::Failure);
    assert_eq!(scheduled_outcome(4), ScheduledOutcome::Failure);
    assert_eq!(scheduled_outcome(75), ScheduledOutcome::Failure);
    assert_eq!(scheduled_outcome(2), ScheduledOutcome::Failure);
    assert_eq!(TIMER_NOTIFY_AGENT, "turnover-timer");
    let message = notify_message(|name| match name {
        "TURNOVER_PHASE" => Some("unit-done".to_owned()),
        "TURNOVER_REGISTRY" => Some("/r/.agentctl".to_owned()),
        "TURNOVER_UNIT" => Some("bridge.service".to_owned()),
        "TURNOVER_OLD_SHA" => Some(OLD.to_owned()),
        "TURNOVER_NEW_SHA" => Some(NEW.to_owned()),
        "TURNOVER_VERDICT" => Some("refreshed".to_owned()),
        _ => None,
    });
    assert_eq!(
        message,
        format!("turnover unit-done: registry /r/.agentctl, unit bridge.service, {OLD} -> {NEW}, verdict refreshed\n")
    );
}

#[test]
fn turnover_notify_refuses_a_phase_with_no_phase_or_registry() {
    // #1292: a wrapper run outside turnover sends nothing.
    assert!(notify_env_problem(|name| match name {
        "TURNOVER_PHASE" => None,
        "TURNOVER_REGISTRY" => None,
        _ => None,
    })
    .is_some_and(|problem| problem.contains("TURNOVER_PHASE")));
    assert!(notify_env_problem(|name| match name {
        "TURNOVER_PHASE" => Some("unit-done".to_owned()),
        _ => None,
    })
    .is_some_and(|problem| problem.contains("TURNOVER_REGISTRY")));
    assert!(notify_env_problem(|name| match name {
        "TURNOVER_PHASE" => Some("  ".to_owned()),
        "TURNOVER_REGISTRY" => Some("/r/.agentctl".to_owned()),
        _ => None,
    })
    .is_some_and(|problem| problem.contains("TURNOVER_PHASE")));
    assert!(notify_env_problem(|name| match name {
        "TURNOVER_PHASE" => Some("unit-done".to_owned()),
        "TURNOVER_REGISTRY" => Some(String::new()),
        _ => None,
    })
    .is_some_and(|problem| problem.contains("TURNOVER_REGISTRY")));
    assert_eq!(
        notify_env_problem(|name| match name {
            "TURNOVER_PHASE" => Some("unit-done".to_owned()),
            "TURNOVER_REGISTRY" => Some("/r/.agentctl".to_owned()),
            _ => None,
        }),
        None
    );
}

#[test]
fn turnover_notify_routes_to_each_registry_designated_coordinator() {
    // #1220 (b): TURNOVER_REGISTRY's own coordinator gets its reports —
    // restore.json wins, coordinator.json is the fallback, an explicit
    // recipient beats both, and nothing is written into the registry.
    let world = world();
    let base = &world._temporary.0;
    let ours = base.join("ours/.agentctl");
    fs::create_dir_all(&ours).unwrap();
    fs::write(
        ours.join("restore.json"),
        r#"{"coordinator": "coordinator"}"#,
    )
    .unwrap();
    fs::write(ours.join("coordinator.json"), r#"{"name": "coordinator"}"#).unwrap();
    assert_eq!(notify_recipient(Some(&ours), None).unwrap(), "coordinator");
    let other = base.join("other-a/.agentctl");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("coordinator.json"), r#"{"name": "coord-b"}"#).unwrap();
    assert_eq!(notify_recipient(Some(&other), None).unwrap(), "coord-b");
    let third = base.join("other-b/.agentctl");
    fs::create_dir_all(&third).unwrap();
    fs::write(third.join("restore.json"), r#"{"coordinator": "coord-c"}"#).unwrap();
    assert_eq!(notify_recipient(Some(&third), None).unwrap(), "coord-c");
    assert_eq!(
        notify_recipient(Some(&third), Some("owner")).unwrap(),
        "owner"
    );
    assert_eq!(notify_recipient(None, None).unwrap(), "coordinator");
}

#[test]
fn turnover_notify_refuses_a_piped_coordinator_file() {
    // #3437 review: damage refuses by name in both files the
    // routing reads, so a report can't hang and can't quietly
    // fall through to another recipient. An explicit recipient
    // still reads nothing at all.
    let world = world();
    let registry = world._temporary.0.join("piped/.agentctl");
    fs::create_dir_all(&registry).unwrap();
    let restore = registry.join("restore.json");
    let designation = registry.join("coordinator.json");
    crate::restore::pipe_at(&restore);
    fs::write(&designation, r#"{"name": "coord-b"}"#).unwrap();
    let read_registry = registry.clone();
    let error = crate::restore::without_hanging(
        "notify_recipient",
        std::slice::from_ref(&restore),
        move || notify_recipient(Some(&read_registry), None).unwrap_err(),
    );
    assert!(error.contains("not a regular file"), "{error}");
    assert_eq!(
        notify_recipient(Some(&registry), Some("owner")).unwrap(),
        "owner",
        "an explicit recipient read a pipe"
    );
    fs::remove_file(&restore).unwrap();
    fs::remove_file(&designation).unwrap();
    crate::restore::pipe_at(&designation);
    let read_registry = registry.clone();
    let error = crate::restore::without_hanging(
        "notify_recipient fallback",
        std::slice::from_ref(&designation),
        move || notify_recipient(Some(&read_registry), None).unwrap_err(),
    );
    assert!(error.contains("coordinator.json"), "{error}");
    fs::remove_file(&designation).unwrap();
    fs::write(&restore, "{ not json").unwrap();
    assert!(notify_recipient(Some(&registry), None).is_err());
    fs::remove_file(&restore).unwrap();
    std::os::unix::fs::symlink(registry.join("gone"), &restore).unwrap();
    assert!(notify_recipient(Some(&registry), None).is_err());
}

#[test]
fn turnover_refuses_a_candidate_behind_a_running_commit() {
    // #1289: a stale source must not move any unit backwards.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    // The world's units run the NEW commit; the candidate is its ancestor.
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), new.clone());
    let mut options = turnover_options(&world, checkout);
    options.revision = old.clone();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert!(
        report.text.contains("refusing a downgrade"),
        "{}",
        report.text
    );
    let rows = report.document["services"].as_array().unwrap();
    assert!(
        rows.iter().any(|row| row["decision"] == "ahead"),
        "{}",
        report.text
    );
    // Apply mode refuses the same way and moves nothing.
    options.report_only = false;
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    let calls_before = world.fake.calls.borrow().len();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert_eq!(
        world.fake.calls.borrow().len(),
        calls_before,
        "{}",
        report.text
    );
    // #3010: the alert names the ahead units and why, never a blank unit.
    let failed = turnover_notifies(&world, "run-failed");
    assert!(!failed.is_empty(), "{}", report.text);
    assert!(
        failed.iter().all(|environment| {
            !environment["TURNOVER_UNIT"].is_empty()
                && environment["TURNOVER_VERDICT"].starts_with("exit-75: ")
                && environment["TURNOVER_VERDICT"].contains("ahead: ")
        }),
        "{failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|environment| environment["TURNOVER_UNIT"].contains("bridge.service")),
        "{failed:?}"
    );
}

#[test]
fn turnover_report_other_daemon_without_commit_is_report_only() {
    // #1220: an other-daemon row with no commit must not force exit 75
    // when every agentctl service is current.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    let mut options = turnover_options(&world, checkout);
    options.revision = old.clone();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    world.fake.units.borrow_mut().insert(
        "tick.service".to_owned(),
        FakeUnit {
            transient: false,
            text: "[Service]\nExecStart=/state/bin/tick-hub run\n".to_owned(),
            fragment: PathBuf::from("/home/u/.config/systemd/user/tick.service"),
            loaded: "[Service]\nExecStart={ path=/state/bin/tick-hub ; argv[]=/state/bin/tick-hub run }\n".to_owned(),
            active: "active".to_owned(),
            pid: None,
        },
    );
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    let rows = report.document["services"].as_array().unwrap();
    let tick = rows
        .iter()
        .find(|row| row["unit"] == "tick.service")
        .expect("tick row");
    assert_eq!(tick["decision"], "report-only", "{}", report.text);
    // The report-only daemon forces no 75; the 74 is the gardening
    // row alone (#2878: no runner gardens either registry).
    assert!(
        report.document["gardening"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["state"] == "behind"),
        "{}",
        report.text
    );
    assert_eq!(report.exit_code, 74, "{}", report.text);
}

#[test]
fn turnover_report_names_gardening_held_and_current() {
    // #2878: a pinned registry reports its gardening row held; a
    // registry whose keeper unit is active reports it current.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    let mut options = turnover_options(&world, checkout);
    options.revision = old.clone();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    fs::write(world.registry.join("tab-hygiene.pin"), "manual layout\n").unwrap();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    let gardening = report.document["gardening"].as_array().unwrap();
    let team = gardening
        .iter()
        .find(|row| row["registry"] == world.registry.to_string_lossy().as_ref())
        .expect("team gardening row");
    assert_eq!(team["state"], "held", "{}", report.text);
    assert!(
        team["detail"].as_str().unwrap().contains("manual layout"),
        "{}",
        report.text
    );
    assert!(
        report.text.contains("gardening") && report.text.contains("held"),
        "{}",
        report.text
    );
    // Unpin and run the keeper: the row turns current via watch.
    fs::remove_file(world.registry.join("tab-hygiene.pin")).unwrap();
    world.fake.units.borrow_mut().insert(
        "agent-watch.service".to_owned(),
        FakeUnit {
            transient: false,
            text: format!(
                "[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch\n",
                world.registry.display()
            ),
            fragment: PathBuf::from("/home/u/.config/systemd/user/agent-watch.service"),
            loaded: format!(
                "[Service]\nExecStart={{ path=/state/bin/agentctl-old ; argv[]=/state/bin/agentctl-old --registry {} watch }}\n",
                world.registry.display()
            ),
            active: "active".to_owned(),
            pid: None,
        },
    );
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    let team = report.document["gardening"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["registry"] == world.registry.to_string_lossy().as_ref())
        .expect("team gardening row")
        .clone();
    assert_eq!(team["state"], "current", "{}", report.text);
    assert_eq!(team["via"], "watch");
    assert_eq!(team["unit"], "agent-watch.service");
}

#[test]
fn turnover_failure_alerts_the_coordinator_through_notify() {
    // #1220: an unknown agentctl unit exits 75, a scheduled failure, and
    // the notify command observes a run-failed phase.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    let mut options = turnover_options(&world, checkout);
    options.revision = old.clone();
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    world.fake.add_unit_file(
        "mystery-watch.service",
        "[Service]\nExecStart=/state/bin/agentctl-mystery --registry /tmp watch-agents\nWorkingDirectory=/tmp\n",
    );
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    // #3010: every alert names its units and why, never a blank unit.
    let failed = turnover_notifies(&world, "run-failed");
    assert!(!failed.is_empty(), "{}", report.text);
    assert!(
        failed.iter().all(|environment| {
            !environment["TURNOVER_UNIT"].is_empty()
                && environment["TURNOVER_VERDICT"].starts_with("exit-75: ")
                && environment["TURNOVER_VERDICT"].contains("skipped-unknown: ")
        }),
        "{failed:?}"
    );
    assert!(
        failed
            .iter()
            .any(|environment| environment["TURNOVER_UNIT"].contains("mystery-watch.service")),
        "{failed:?}"
    );
}

#[test]
fn turnover_apply_tidies_an_empty_pin_directory() {
    // #1220: a staged run leaves no empty pin directory behind.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    let mut options = turnover_options(&world, checkout);
    options.revision = old.clone();
    options.report_only = false;
    options.dry_run = true;
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let registry = world._temporary.0.join("team/.agentctl");
    // Dry runs change nothing, so the directory is still there.
    fs::create_dir_all(registry.join("turnover-pins")).unwrap();
    turnover(&world.fake, &Tables, &options).unwrap();
    assert!(registry.join("turnover-pins").is_dir());
    options.dry_run = false;
    options.report_only = true;
    // Report mode is read-only too.
    turnover(&world.fake, &Tables, &options).unwrap();
    assert!(registry.join("turnover-pins").is_dir());
    options.report_only = false;
    turnover(&world.fake, &Tables, &options).unwrap();
    assert!(!registry.join("turnover-pins").exists());
    // A no-change apply run sends no notify at all (#1220, coord7's
    // question): the wrapper is only invoked inside the refresh block
    // and for a run-failed alert, so an all-current host is silent,
    // never sent a blank or partial template.
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(
        world.fake.notify_calls.borrow().is_empty(),
        "{:?}",
        world.fake.notify_calls.borrow()
    );
}

#[test]
fn bridge_restart_warning_tells_the_agent_to_use_file_replies() {
    // #1220: before a bridge restart, its agent is warned to use
    // file-based replies during the window; the warning is observed.
    let world = world();
    let state = world._temporary.0.join("bridge-state");
    fs::create_dir_all(&state).unwrap();
    fs::write(
        state.join("bridge.json"),
        r#"{"config": {"agent_name": "coordinator"}}"#,
    )
    .unwrap();
    world.fake.add_unit_file(
        "warn-bridge.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --registry {} chat run --bridge-state {}\nWorkingDirectory=/tmp\n",
            world._temporary.0.join("team/.agentctl").display(),
            state.display()
        ),
    );
    let (services, _) = discover_all(&world.fake, &Tables).unwrap();
    let service = services
        .iter()
        .find(|service| service.unit == "warn-bridge.service")
        .expect("bridge discovered");
    let mut notes = Vec::new();
    warn_agent_behind_bridge(&world.fake, service, NEW, &mut notes);
    assert!(
        notes.iter().any(|note| note.contains("warned coordinator")),
        "{notes:?}"
    );
    let calls = world.fake.notify_calls.borrow();
    assert!(
        calls.iter().any(|(_, environment)| {
            environment
                .iter()
                .any(|(name, value)| name == "TURNOVER_PHASE" && value == "bridge-restart-warning")
                && environment
                    .iter()
                    .any(|(name, value)| name == "AGENTCTL_AGENT" && value == TIMER_NOTIFY_AGENT)
        }),
        "{calls:?}"
    );
    // No bridge.json agent: the failure to warn is named, not silent.
    fs::write(state.join("bridge.json"), "{}").unwrap();
    let mut notes = Vec::new();
    warn_agent_behind_bridge(&world.fake, service, NEW, &mut notes);
    assert!(
        notes.iter().any(|note| note.contains("names no agent")),
        "{notes:?}"
    );
}

#[test]
fn moving_a_symlinked_global_binary_names_its_previous_target() {
    // #1220: no backup file is written for a symlink; the rollback named
    // is repointing it at its previous target.
    let world = world();
    let base = &world._temporary.0;
    let snapshot_dir = base.join("snap-for-global");
    fs::create_dir_all(snapshot_dir.join("bin")).unwrap();
    fs::write(snapshot_dir.join("bin/agentctl"), "new binary\n").unwrap();
    let snapshot = Snapshot {
        path: snapshot_dir,
        commit: NEW.to_owned(),
        built_at: 0,
        document: json!({}),
    };
    let previous = base.join("agentctl-previous");
    fs::write(&previous, "old binary\n").unwrap();
    let global = base.join("global-agentctl");
    std::os::unix::fs::symlink(&previous, &global).unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(global.clone(), NEW.to_owned());
    let mut options = turnover_options(&world, base.join("checkout"));
    options.global_binary = Some(global.clone());
    let detail = move_global_binary(&world.fake, &options, &snapshot, NEW).unwrap();
    assert!(
        detail.contains(&format!("repoint the symlink to {}", previous.display())),
        "{detail}"
    );
    assert!(!detail.contains("backup"), "{detail}");
    assert_eq!(fs::read_link(&global).unwrap(), snapshot.agentctl());
}

/// Fabricate a complete snapshot of the candidate commit `new`, so a
/// turnover's build step reuses it instead of running cargo.
fn fabricate_candidate_snapshot(world: &World, new: &str) -> PathBuf {
    let destination = world.root.join("snapshots").join(&new[..12]);
    fs::create_dir_all(destination.join("bin")).unwrap();
    fs::create_dir_all(destination.join("home/plugins/slack")).unwrap();
    for relative in [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ] {
        fs::copy(
            world.snapshot.path.join(relative),
            destination.join(relative),
        )
        .unwrap();
    }
    let files: serde_json::Map<String, Value> = [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ]
    .into_iter()
    .map(|relative| {
        (
            relative.to_owned(),
            json!({"sha256": world.fake.file_sha256(&destination.join(relative)), "bytes": fs::metadata(destination.join(relative)).unwrap().len()}),
        )
    })
    .collect();
    fs::write(
        destination.join("snapshot.json"),
        json!({
            "schema": snapshot::SNAPSHOT_SCHEMA,
            "commit": new,
            "built_at": 1_800_000_000_u64,
            "source": {"test": true},
            "files": files,
        })
        .to_string(),
    )
    .unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(destination.join(snapshot::AGENTCTL), new.to_owned());
    destination
}

fn global_only_options(world: &World, checkout: PathBuf, global: PathBuf) -> TurnoverOptions {
    let mut options = turnover_options(world, checkout);
    options.report_only = false;
    options.global_binary = Some(global);
    options.global_only = true;
    options.notify = Some(vec!["notify".to_owned()]);
    options
}

#[test]
fn global_only_adopts_an_unknown_symlink_without_discovery() {
    let world = world();
    let (checkout, _old, new) = turnover_checkout(&world._temporary.0);
    let destination = fabricate_candidate_snapshot(&world, &new);
    let previous = world._temporary.0.join("agentctl-old-global");
    fs::write(&previous, "unknown old binary\n").unwrap();
    let global = world._temporary.0.join("global-agentctl");
    std::os::unix::fs::symlink(&previous, &global).unwrap();
    world
        .fake
        .versions
        .borrow_mut()
        .insert(global.clone(), "agentctl 0.1.0\n".to_owned());
    let calls_before = world.fake.calls().len();
    let mut options = global_only_options(&world, checkout, global.clone());
    options.adopt_unknown_global = true;
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        fs::read_link(&global).unwrap(),
        destination.join(snapshot::AGENTCTL)
    );
    assert_eq!(world.fake.discovery_calls.get(), 0);
    assert_eq!(world.fake.calls().len(), calls_before);
    assert!(world.fake.notify_calls.borrow().is_empty());
    let backups = fs::read_dir(world.root.join("global-backups"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .collect::<Vec<_>>();
    assert_eq!(backups.len(), 1, "{backups:?}");
    let identity = fs::read_to_string(&backups[0]).unwrap();
    assert!(
        identity.contains(&previous.display().to_string()),
        "{identity}"
    );
    assert!(
        identity.contains(&content_sha256(b"unknown old binary\n")),
        "{identity}"
    );
}

#[test]
fn global_only_backs_up_an_unknown_file() {
    let world = world();
    let (checkout, _old, new) = turnover_checkout(&world._temporary.0);
    fabricate_candidate_snapshot(&world, &new);
    let global = world._temporary.0.join("global-agentctl");
    fs::write(&global, "unknown file binary\n").unwrap();
    world
        .fake
        .versions
        .borrow_mut()
        .insert(global.clone(), "agentctl 0.1.0\n".to_owned());
    let mut options = global_only_options(&world, checkout, global.clone());
    options.adopt_unknown_global = true;
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        fs::read_to_string(world.root.join("global-backups/agentctl-unknown")).unwrap(),
        "unknown file binary\n"
    );
    assert_eq!(world.fake.discovery_calls.get(), 0);
}

#[test]
fn global_only_refusals_current_and_dry_run_change_nothing() {
    for case in [
        "no-consent",
        "pin",
        "ahead",
        "other",
        "current",
        "dry",
        "report",
    ] {
        let world = world();
        let (checkout, old, new) = turnover_checkout(&world._temporary.0);
        fabricate_candidate_snapshot(&world, &new);
        let previous = world._temporary.0.join("agentctl-old-global");
        fs::write(&previous, "old global binary\n").unwrap();
        let global = world._temporary.0.join("global-agentctl");
        std::os::unix::fs::symlink(&previous, &global).unwrap();
        world.fake.versions.borrow_mut().insert(
            global.clone(),
            if case == "other" {
                "other-tool 1.0\n".to_owned()
            } else {
                "agentctl 0.1.0\n".to_owned()
            },
        );
        let mut options = global_only_options(&world, checkout, global.clone());
        options.adopt_unknown_global = case != "no-consent";
        match case {
            "pin" => {
                fs::create_dir_all(&world.root).unwrap();
                fs::write(world.root.join("global.pin"), "held\n").unwrap();
            }
            "ahead" => {
                options.revision = old;
                world
                    .fake
                    .commits
                    .borrow_mut()
                    .insert(global.clone(), new.clone());
            }
            "current" => {
                world
                    .fake
                    .commits
                    .borrow_mut()
                    .insert(global.clone(), new.clone());
            }
            "dry" => options.dry_run = true,
            "report" => options.report_only = true,
            _ => {}
        }
        let report = turnover(&world.fake, &Tables, &options).unwrap();
        assert_eq!(
            fs::read_link(&global).unwrap(),
            previous,
            "{case}: {}",
            report.text
        );
        assert_eq!(world.fake.discovery_calls.get(), 0, "{case}");
        assert!(!world.root.join("global-backups").exists(), "{case}");
        let expected = match case {
            "pin" | "current" | "dry" => 0,
            "report" => 74,
            _ => 75,
        };
        assert_eq!(report.exit_code, expected, "{case}: {}", report.text);
    }
}

#[test]
fn turnover_skips_a_unit_pinned_after_planning() {
    // #2120: the pin is written after planning, while the turnover is
    // waiting on the watcher (the fake writes it on the first unit
    // stop); when the bridge's turn comes it is re-read, the bridge is
    // left untouched, and the skip is reported.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    let destination = fabricate_candidate_snapshot(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let bridge_before = world.fake.service_text("bridge.service");
    *world.fake.pin_to_write.borrow_mut() = Some((
        world.registry.join("turnover-pins/bridge.service.pin"),
        "held while the turnover waited".to_owned(),
    ));
    let calls_before = world.fake.calls().len();
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let rows = report.document["services"].as_array().unwrap();
    let bridge = rows
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .expect("bridge row");
    assert_eq!(bridge["decision"], "pinned", "{}", report.text);
    assert!(
        bridge["detail"]
            .as_str()
            .unwrap()
            .contains("held while the turnover waited"),
        "{}",
        report.text
    );
    assert!(
        report.text.contains("pinned at its turn"),
        "the skip is in the run's notices: {}",
        report.text
    );
    // The pinned unit was never touched; the watcher still refreshed.
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    assert!(
        world.fake.calls()[calls_before..]
            .iter()
            .all(|call| !call.contains("bridge.service")),
        "no action on the pinned unit: {:?}",
        &world.fake.calls()[calls_before..]
    );
    let candidate_agentctl = destination.join(snapshot::AGENTCTL);
    assert!(
        world
            .fake
            .service_text("watch.service")
            .contains(&candidate_agentctl.to_string_lossy().into_owned()),
        "watcher moved to the candidate snapshot"
    );
}

#[test]
fn turnover_refreshes_bridges_last_and_notifies_in_order() {
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    // The candidate snapshot must exist under its real commit for the
    // build step to reuse it instead of running cargo.
    let release = world._temporary.0.join("release");
    fs::create_dir_all(&release).unwrap();
    for name in [
        "agentctl",
        "agentctl-slack-outbound",
        "agentctl-slack-plugin",
    ] {
        fs::write(release.join(name), format!("#!/bin/sh\necho {name}\n")).unwrap();
    }
    let manifest = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
    )
    .unwrap();
    // Fabricate the candidate snapshot directly (install_snapshot's
    // staged-binary check cannot be taught a real git SHA through the
    // fake's commit map, whose staging path carries the test pid).
    let _ = &manifest;
    let destination = world.root.join("snapshots").join(&new[..12]);
    fs::create_dir_all(destination.join("bin")).unwrap();
    fs::create_dir_all(destination.join("home/plugins/slack")).unwrap();
    for (from, to) in [
        ("agentctl", snapshot::AGENTCTL),
        ("agentctl-slack-outbound", snapshot::OUTBOUND),
        ("agentctl-slack-plugin", snapshot::PLUGIN),
    ] {
        fs::copy(release.join(from), destination.join(to)).unwrap();
        fs::set_permissions(destination.join(to), fs::Permissions::from_mode(0o500)).unwrap();
    }
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
        destination.join(snapshot::MANIFEST),
    )
    .unwrap();
    let files: serde_json::Map<String, Value> = [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ]
    .into_iter()
    .map(|relative| {
        (
            relative.to_owned(),
            json!({"sha256": world.fake.file_sha256(&destination.join(relative)), "bytes": fs::metadata(destination.join(relative)).unwrap().len()}),
        )
    })
    .collect();
    fs::write(
        destination.join("snapshot.json"),
        json!({
            "schema": snapshot::SNAPSHOT_SCHEMA,
            "commit": new,
            "built_at": 1_800_000_000_u64,
            "source": {"test": true},
            "files": files,
        })
        .to_string(),
    )
    .unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(destination.join(snapshot::AGENTCTL), new.clone());
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    // Point the prebuilt world snapshot (commit NEW const) aside: rename
    // its directory so select-by-candidate in build finds only ours. The
    // build step reuses an existing snapshot of the candidate commit.
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    options.notify = Some(vec!["/bin/true".to_owned()]);
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let notifies = world.fake.notify_calls.borrow();
    let verdicts: Vec<&str> = notifies
        .iter()
        .map(|(_, env)| {
            env.iter()
                .find(|(name, _)| name == "TURNOVER_UNIT")
                .map(|(_, value)| value.as_str())
                .unwrap_or("?")
        })
        .collect();
    // registry-start names the first unit; unit-done lines follow in
    // refresh order with the bridge last.
    let bridge_at = verdicts
        .iter()
        .rposition(|unit| *unit == "bridge.service")
        .unwrap();
    let watch_at = verdicts
        .iter()
        .position(|unit| *unit == "watch.service")
        .unwrap();
    assert!(watch_at < bridge_at, "notify order: {verdicts:?}");
    assert!(notifies.iter().all(|(_, env)| env
        .iter()
        .any(|(name, value)| name == "TURNOVER_NEW_SHA" && value == &new)));
}

#[test]
fn turnover_expands_percent_h_in_execstart_and_honours_the_pin_it_finds() {
    // #1493: a unit whose ExecStart and WorkingDirectory use %h, with no
    // --registry, must resolve its registry under the real home, so the
    // pin under that registry is found and honoured.
    let temporary = temporary("percent-h");
    let base = temporary.0.clone();
    let home = base.join("home");
    let registry = home.join("work/team/.agentctl");
    fs::create_dir_all(registry.join("turnover-pins")).unwrap();
    fs::write(
        registry.join("turnover-pins/spec-bridge.service.pin"),
        "held for the specifier fixture\n",
    )
    .unwrap();
    let fake = Fake::new(base.join("drop-ins"));
    let root = base.join("root");
    make_snapshot(&fake, &root, &base);
    let binary = home.join(".local/bin/agentctl");
    fake.commits
        .borrow_mut()
        .insert(binary.clone(), OLD.to_owned());
    fake.add_unit_file(
        "spec-bridge.service",
        &format!(
            "[Service]\nEnvironment=\"HOME={}\"\nExecStart=%h/.local/bin/agentctl chat run --state %h/.local/state/bridge\nWorkingDirectory=%h/work/team\n",
            home.display()
        ),
    );
    let (services, unreadable) = discover_all(&fake, &Tables).unwrap();
    assert!(unreadable.is_empty(), "{unreadable:?}");
    let service = services
        .iter()
        .find(|service| service.unit == "spec-bridge.service")
        .expect("specifier bridge discovered");
    assert_eq!(service.registry, registry, "registry under the real home");
    assert_eq!(service.binary, binary);
    assert_eq!(service.bridge_state, Some(home.join(".local/state/bridge")));
    assert_eq!(service.working_directory, home.join("work/team"));
    // The pin under the expanded registry is honoured in a report.
    let (checkout, _old, _new) = turnover_checkout(&base);
    // The running binary reports OLD; make the candidate differ on an
    // affecting path so an unpinned unit would refresh.
    fake.commits.borrow_mut().insert(binary, OLD.to_owned());
    let options = TurnoverOptions {
        root: root.clone(),
        drop_in_dir: fake.drop_in_dir.clone(),
        checkout,
        revision: "HEAD".to_owned(),
        cargo: PathBuf::from("cargo"),
        work_dir: root,
        keep_work: false,
        report_only: true,
        dry_run: false,
        health_timeout: Duration::from_secs(60),
        health_timeouts: std::collections::BTreeMap::new(),
        headless_wait: Duration::from_secs(30),
        notify: None,
        global_binary: None,
        interrupted: None,
        allow_reload: false,
        global_only: false,
        adopt_unknown_global: false,
        exclude_window: None,
    };
    let report = turnover(&fake, &Tables, &options).unwrap();
    let rows = report.document["services"].as_array().unwrap();
    let row = rows
        .iter()
        .find(|row| row["unit"] == "spec-bridge.service")
        .expect("specifier row");
    assert_eq!(row["decision"], "pinned", "{}", report.text);
    assert!(
        row["detail"]
            .as_str()
            .unwrap()
            .contains("held for the specifier fixture"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("turnover-pins/spec-bridge.service.pin"),
        "report names where the pin was looked for: {}",
        report.text
    );
}

#[test]
fn turnover_skips_an_unknown_unit_and_refreshes_the_rest() {
    // #1493 item 3 (coordinator-amended): one unknown unit is skipped and
    // named, the two refreshable units are refreshed, exit is 75.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    // Fabricate a snapshot of the candidate commit, as in
    // turnover_refreshes_bridges_last_and_notifies_in_order.
    let destination = world.root.join("snapshots").join(&new[..12]);
    fs::create_dir_all(destination.join("bin")).unwrap();
    fs::create_dir_all(destination.join("home/plugins/slack")).unwrap();
    for relative in [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ] {
        fs::copy(
            world.snapshot.path.join(relative),
            destination.join(relative),
        )
        .unwrap();
    }
    let files: serde_json::Map<String, Value> = [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ]
    .into_iter()
    .map(|relative| {
        (
            relative.to_owned(),
            json!({"sha256": world.fake.file_sha256(&destination.join(relative)), "bytes": fs::metadata(destination.join(relative)).unwrap().len()}),
        )
    })
    .collect();
    fs::write(
        destination.join("snapshot.json"),
        json!({
            "schema": snapshot::SNAPSHOT_SCHEMA,
            "commit": new,
            "built_at": 1_800_000_000_u64,
            "source": {"test": true},
            "files": files,
        })
        .to_string(),
    )
    .unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(destination.join(snapshot::AGENTCTL), new.clone());
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    // An unknown unit in the same registry: its binary reports no commit.
    world.fake.add_unit_file(
        "mystery-watch.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-mystery --registry {} watch-agents\nWorkingDirectory=/tmp\n",
            world.registry.display()
        ),
    );
    let mystery_before = world.fake.service_text("mystery-watch.service");
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert!(
        report.text.contains("mystery-watch.service"),
        "{}",
        report.text
    );
    assert!(report.text.contains("skipped"), "{}", report.text);
    // The unknown unit was never touched; the other two were refreshed
    // (their refresh verdicts are in the combined text).
    assert_eq!(
        world.fake.service_text("mystery-watch.service"),
        mystery_before
    );
    let rows = report.document["services"].as_array().unwrap();
    let mystery = rows
        .iter()
        .find(|row| row["unit"] == "mystery-watch.service")
        .expect("mystery row");
    assert_eq!(mystery["decision"], "unknown", "{}", report.text);
    assert!(
        !world
            .fake
            .calls()
            .iter()
            .any(|call| call.contains("mystery-watch")),
        "{:?}",
        world.fake.calls()
    );
    // The run-failed / skipped notice names the unknown unit.
    let calls = world.fake.notify_calls.borrow();
    assert!(
        calls.iter().any(|(_, environment)| environment
            .iter()
            .any(|(name, value)| name == "TURNOVER_UNIT" && value == "mystery-watch.service")),
        "{calls:?}"
    );
}

// #1917: prune keeps referenced snapshots and deletes only the rest.

const PRUNE_STALE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const PRUNE_LIVE: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const PRUNE_ROLLBACK: &str = "cccccccccccccccccccccccccccccccccccccccc";
const PRUNE_PINNED: &str = "dddddddddddddddddddddddddddddddddddddddd";
const PRUNE_TARGET: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const PRUNE_NEWEST: &str = "ffffffffffffffffffffffffffffffffffffffff";

fn write_test_snapshot(root: &Path, commit: &str, committed_at: u64) -> PathBuf {
    let directory = root.join("snapshots").join(&commit[..12]);
    fs::create_dir_all(directory.join("home/plugins/slack")).unwrap();
    fs::create_dir_all(directory.join("bin")).unwrap();
    let manifest = fs::read(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
    )
    .unwrap();
    let mut files = serde_json::Map::new();
    for relative in [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ] {
        let bytes = if relative == snapshot::MANIFEST {
            manifest.clone()
        } else {
            format!("#!/bin/sh\necho {relative} {commit}\n").into_bytes()
        };
        let path = directory.join(relative);
        fs::write(&path, &bytes).unwrap();
        fs::set_permissions(
            &path,
            fs::Permissions::from_mode(if relative == snapshot::MANIFEST {
                0o400
            } else {
                0o500
            }),
        )
        .unwrap();
        files.insert(
            relative.to_owned(),
            json!({"sha256": content_sha256(&bytes), "bytes": bytes.len()}),
        );
    }
    let document = json!({
        "schema": snapshot::SNAPSHOT_SCHEMA,
        "commit": commit,
        "built_at": committed_at + 1000,
        "source": {"committed_at": committed_at},
        "files": files,
    });
    fs::write(
        directory.join("snapshot.json"),
        serde_json::to_vec(&document).unwrap(),
    )
    .unwrap();
    directory
}

fn watch_on_snapshot(fake: &Fake, unit: &str, snapshot_dir: &Path, registry: &Path) {
    let binary = snapshot_dir.join("bin/agentctl");
    fake.systemd_run(&transient_args(
        unit,
        " prune test watcher",
        &[&format!(
            "WorkingDirectory={}",
            registry.parent().unwrap().display()
        )],
        &[
            &binary.to_string_lossy(),
            "--registry",
            &registry.to_string_lossy(),
            "watch-agents",
            "--state-dir",
            "/state/prune-watch",
        ],
    ))
    .unwrap();
}

struct PruneWorld {
    _temporary: Temporary,
    root: PathBuf,
    fake: Fake,
    directories: BTreeMap<String, PathBuf>,
}

fn prune_world() -> PruneWorld {
    let temporary = temporary("prune");
    let base = temporary.0.clone();
    let root = base.join("root");
    let registry = base.join("team/.agentctl");
    fs::create_dir_all(&registry).unwrap();
    let fake = Fake::new(base.join("drop-ins"));
    let mut directories = BTreeMap::new();
    for (label, commit, committed_at) in [
        ("stale", PRUNE_STALE, 10),
        ("live", PRUNE_LIVE, 20),
        ("rollback", PRUNE_ROLLBACK, 30),
        ("pinned", PRUNE_PINNED, 40),
        ("target", PRUNE_TARGET, 50),
        ("newest", PRUNE_NEWEST, 60),
    ] {
        directories.insert(
            label.to_owned(),
            write_test_snapshot(&root, commit, committed_at),
        );
    }
    // A live watcher runs the "live" snapshot.
    watch_on_snapshot(&fake, "live.service", &directories["live"], &registry);
    // An inactive watcher runs the "pinned" snapshot, protected by its pin.
    watch_on_snapshot(&fake, "pinned.service", &directories["pinned"], &registry);
    fake.units
        .borrow_mut()
        .get_mut("pinned.service")
        .unwrap()
        .active = "inactive".into();
    let pins = registry.join("turnover-pins");
    fs::create_dir_all(&pins).unwrap();
    fs::write(
        pins.join("pinned.service.pin"),
        "do not move this watcher\n",
    )
    .unwrap();
    // A refresh record onto "target" rolls back to the "rollback" snapshot.
    let record = root
        .join("refreshes")
        .join(format!("20260101T000000Z-{}", &PRUNE_TARGET[..12]));
    fs::create_dir_all(&record).unwrap();
    fs::write(
        record.join("ROLLBACK.sh"),
        format!(
            "#!/bin/sh\n# back to {}\n",
            directories["rollback"].join("bin/agentctl").display()
        ),
    )
    .unwrap();
    fs::write(
        record.join("report.json"),
        serde_json::to_vec(&json!({
            "schema": "agentctl-services-refresh/v1",
            "snapshot": {"commit": PRUNE_TARGET},
        }))
        .unwrap(),
    )
    .unwrap();
    PruneWorld {
        _temporary: temporary,
        root,
        fake,
        directories,
    }
}

fn prune_options(world: &PruneWorld, apply: bool) -> PruneOptions {
    PruneOptions {
        root: world.root.clone(),
        keep_newest: 1,
        apply,
        global_binary: None,
    }
}

#[test]
fn prune_dry_run_deletes_nothing_and_names_every_keep_reason() {
    let world = prune_world();
    let report = prune(&world.fake, &Tables, &prune_options(&world, false)).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["dry_run"], true);
    for directory in world.directories.values() {
        assert!(
            directory.exists(),
            "dry run removed {}",
            directory.display()
        );
    }
    let rows = report.document["snapshots"].as_array().unwrap();
    let kept = |commit: &str| {
        rows.iter()
            .find(|row| row["commit"] == commit)
            .unwrap_or_else(|| panic!("no row for {commit}"))
    };
    assert_eq!(kept(PRUNE_STALE)["kept"], false, "{}", report.text);
    for (commit, reason) in [
        (PRUNE_LIVE, "live unit"),
        (PRUNE_ROLLBACK, "rollback record"),
        (PRUNE_TARGET, "rollback record"),
        (PRUNE_PINNED, "turnover pin"),
        (PRUNE_NEWEST, "newest"),
    ] {
        let row = kept(commit);
        assert_eq!(row["kept"], true, "{commit}: {}", report.text);
        assert!(
            row["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|kept_reason| kept_reason.as_str().unwrap().contains(reason)),
            "{commit} kept without {reason:?}: {}",
            report.text
        );
        assert!(
            report.text.contains(reason),
            "text names no {reason:?}: {}",
            report.text
        );
    }
}

#[test]
fn prune_apply_never_deletes_a_referenced_snapshot() {
    let world = prune_world();
    let report = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(
        !world.directories["stale"].exists(),
        "unreferenced stale snapshot survived --apply"
    );
    for label in ["live", "rollback", "pinned", "target", "newest"] {
        assert!(
            world.directories[label].exists(),
            "referenced snapshot {label} was deleted: {}",
            report.text
        );
    }
    // Even keeping none of the newest, a referenced snapshot survives.
    let mut options = prune_options(&world, true);
    options.keep_newest = 0;
    let report = prune(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    for label in ["live", "rollback", "pinned", "target"] {
        assert!(
            world.directories[label].exists(),
            "referenced snapshot {label} deleted with --keep 0: {}",
            report.text
        );
    }
    assert!(
        !world.directories["newest"].exists(),
        "with --keep 0 the merely-newest snapshot is deleted: {}",
        report.text
    );
}

// ---- #2441: reload-safe refresh (--no-reload) ----

/// Add the unit-file headless wrapper the drop-in tests use, running the old binary.
fn add_headless_unit_file(world: &World) {
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "headless.service",
        &format!(
            "[Unit]\nDescription=headless wrapper\n\n[Service]\nEnvironment=PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} run-headless --approval-timeout 600 lead\nRestart=on-failure\n"
        ),
    );
}

fn headless_drop_in(world: &World) -> PathBuf {
    world
        .fake
        .drop_in_dir
        .join("headless.service.d")
        .join(DROP_IN)
}

fn reload_calls(world: &World) -> usize {
    world
        .fake
        .calls()
        .iter()
        .filter(|call| *call == "daemon-reload")
        .count()
}

fn row_for<'a>(report: &'a super::refresh::RefreshReport, unit: &str) -> &'a Value {
    report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == unit)
        .unwrap_or_else(|| panic!("no row for {unit}: {}", report.text))
}

#[test]
fn no_reload_skips_a_unit_file_whose_drop_in_would_be_written() {
    let world = world();
    add_headless_unit_file(&world);
    let before = world.fake.service_text("headless.service");
    let pid = world.fake.pid("headless.service");
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["headless.service".into()];
    only.allow_reload = false;
    let calls_before = world.fake.calls().len();
    let report = refresh(&world.fake, &services, &only).unwrap();
    // Fail closed: skipped and named, never a stale drop-in left for the next reload.
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = row_for(&report, "headless.service");
    assert_eq!(row["action"], "skipped", "{}", report.text);
    assert_eq!(row["form"], "drop-in");
    let reason = row["reason"].as_str().unwrap();
    assert!(reason.starts_with("needs-daemon-reload: "), "{reason}");
    assert!(reason.contains("be written"), "{reason}");
    // Nothing was written, reloaded, stopped or restarted, and no rollback record was made.
    assert!(!headless_drop_in(&world).exists());
    let calls = world.fake.calls()[calls_before..].to_vec();
    assert!(
        calls
            .iter()
            .all(|call| call != "daemon-reload" && !call.ends_with("headless.service")),
        "{calls:?}"
    );
    assert_eq!(world.fake.service_text("headless.service"), before);
    assert_eq!(world.fake.pid("headless.service"), pid);
    assert!(report.document["run_directory"].is_null());
    assert!(
        report
            .text
            .contains("headless.service (run-headless): skipped: needs-daemon-reload"),
        "{}",
        report.text
    );
    let state = &world.fake.show(&["headless.service".to_owned()]).unwrap()[0];
    assert!(!state.need_daemon_reload);
}

#[test]
fn no_reload_skip_leaves_the_drop_in_bytes_and_need_daemon_reload_unchanged() {
    let world = world();
    add_headless_unit_file(&world);
    // An earlier refresh's drop-in for another binary, loaded.
    let drop_in = headless_drop_in(&world);
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    let legacy = "# Written by `agentctl services refresh` for snapshot 3333.\n[Service]\nExecStart=\nExecStart=/state/bin/agentctl-old --registry REG run-headless --approval-timeout 600 lead\n"
        .replace("REG", &world.registry.to_string_lossy());
    fs::write(&drop_in, &legacy).unwrap();
    let old_time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::options()
        .write(true)
        .open(&drop_in)
        .unwrap()
        .set_modified(old_time)
        .unwrap();
    world.fake.daemon_reload().unwrap();
    world.fake.restart("headless.service").unwrap();
    let reloads = reload_calls(&world);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["headless.service".into()];
    only.allow_reload = false;
    let state = &world.fake.show(&["headless.service".to_owned()]).unwrap()[0];
    assert!(!state.need_daemon_reload);
    let pid = world.fake.pid("headless.service");
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        row_for(&report, "headless.service")["action"],
        "skipped",
        "{}",
        report.text
    );
    let reason = row_for(&report, "headless.service")["reason"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        reason.starts_with("needs-daemon-reload: ") && reason.contains("must change"),
        "{reason}"
    );
    assert_eq!(fs::read_to_string(&drop_in).unwrap(), legacy);
    assert_eq!(
        fs::metadata(&drop_in).unwrap().modified().unwrap(),
        old_time
    );
    // The loaded drop-in is exactly as it was (same bytes, same timestamp), so systemd still
    // reports NeedDaemonReload=no; the unit was neither reloaded nor restarted.
    let state = &world.fake.show(&["headless.service".to_owned()]).unwrap()[0];
    assert!(!state.need_daemon_reload);
    assert_eq!(reload_calls(&world), reloads);
    assert_eq!(world.fake.pid("headless.service"), pid);
}

#[test]
fn no_reload_skips_a_unit_whose_files_are_not_what_systemd_loaded() {
    let world = world();
    add_headless_unit_file(&world);
    // The planned drop-in, as a normal refresh writes it.
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["headless.service".into()];
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let drop_in = headless_drop_in(&world);
    let planned = fs::read_to_string(&drop_in).unwrap();
    // Back to the old binary, then the planned drop-in put on disk with no reload: systemd
    // still runs the old definition and reports NeedDaemonReload=yes.
    fs::remove_file(&drop_in).unwrap();
    world.fake.daemon_reload().unwrap();
    world.fake.restart("headless.service").unwrap();
    fs::write(&drop_in, &planned).unwrap();
    let state = &world.fake.show(&["headless.service".to_owned()]).unwrap()[0];
    assert!(state.need_daemon_reload);
    let reloads = reload_calls(&world);
    let pid = world.fake.pid("headless.service");
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    only.allow_reload = false;
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(row_for(&report, "headless.service")["action"], "skipped");
    let reason = row_for(&report, "headless.service")["reason"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(reason.contains("NeedDaemonReload=yes"), "{reason}");
    assert_eq!(reload_calls(&world), reloads);
    assert_eq!(world.fake.pid("headless.service"), pid);
    assert_eq!(fs::read_to_string(&drop_in).unwrap(), planned);
}

#[test]
fn no_reload_still_moves_a_transient_unit_by_replay() {
    let world = world();
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["watch.service".into()];
    only.allow_reload = false;
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = row_for(&report, "watch.service");
    assert_eq!(row["action"], "refreshed", "{}", report.text);
    assert_eq!(row["form"], "transient");
    assert_eq!(row["reload"], "none");
    let calls = world.fake.calls();
    assert!(calls.iter().any(|call| call == "stop watch.service"));
    assert!(calls
        .iter()
        .any(|call| call.starts_with("systemd-run --unit=watch.service")));
    assert_eq!(reload_calls(&world), 0, "{calls:?}");
}

#[test]
fn no_reload_dry_run_shows_form_reload_and_skips() {
    let world = world();
    add_headless_unit_file(&world);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut dry = options(&world);
    dry.dry_run = true;
    let report = refresh(&world.fake, &services, &dry).unwrap();
    let headless = row_for(&report, "headless.service");
    assert_eq!(headless["action"], "would-refresh");
    assert_eq!(headless["form"], "drop-in");
    assert_eq!(headless["reload"], "daemon-reload");
    assert_eq!(row_for(&report, "watch.service")["reload"], "none");
    dry.allow_reload = false;
    let calls_before = world.fake.calls().len();
    let report = refresh(&world.fake, &services, &dry).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let headless = row_for(&report, "headless.service");
    assert_eq!(headless["action"], "skipped");
    assert!(headless["reason"]
        .as_str()
        .unwrap()
        .starts_with("needs-daemon-reload: "));
    assert!(
        report
            .text
            .contains("headless.service (run-headless): skipped (dry run): needs-daemon-reload"),
        "{}",
        report.text
    );
    assert_eq!(row_for(&report, "watch.service")["action"], "would-refresh");
    // A dry run only reads.
    assert!(world.fake.calls()[calls_before..]
        .iter()
        .all(|call| !call.starts_with("systemd-run") && call != "daemon-reload"));
}

#[test]
fn no_reload_force_restarts_a_loaded_drop_in_without_writing_or_reloading() {
    let world = world();
    add_headless_unit_file(&world);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["headless.service".into()];
    assert_eq!(refresh(&world.fake, &services, &only).unwrap().exit_code, 0);
    let drop_in = headless_drop_in(&world);
    let modified = fs::metadata(&drop_in).unwrap().modified().unwrap();
    let reloads = reload_calls(&world);
    let pid = world.fake.pid("headless.service");
    // Already on the snapshot, drop-in loaded: --force restarts it, reload-free.
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    only.allow_reload = false;
    only.force = true;
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = row_for(&report, "headless.service");
    assert_eq!(row["action"], "refreshed", "{}", report.text);
    assert_eq!(row["reload"], "none");
    assert_eq!(reload_calls(&world), reloads);
    assert_ne!(world.fake.pid("headless.service"), pid);
    assert_eq!(
        fs::metadata(&drop_in).unwrap().modified().unwrap(),
        modified
    );
    let rollback = fs::read_to_string(
        PathBuf::from(report.document["run_directory"].as_str().unwrap()).join("ROLLBACK.sh"),
    )
    .unwrap();
    assert!(
        !rollback.contains("systemctl --user daemon-reload"),
        "{rollback}"
    );
}

#[test]
fn no_reload_rollback_never_reloads() {
    let world = world();
    add_headless_unit_file(&world);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["headless.service".into()];
    assert_eq!(refresh(&world.fake, &services, &only).unwrap().exit_code, 0);
    let reloads = reload_calls(&world);
    // The forced reload-free restart fails its check: the rollback is a restart, no reload.
    *world.fake.crashing.borrow_mut() = Some(world.snapshot.agentctl());
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    only.allow_reload = false;
    only.force = true;
    let report = refresh(&world.fake, &services, &only).unwrap();
    assert_ne!(report.exit_code, 0, "{}", report.text);
    let action = row_for(&report, "headless.service")["action"].clone();
    assert!(
        action == "rolled-back" || action == "rollback-failed",
        "{}",
        report.text
    );
    assert_eq!(reload_calls(&world), reloads, "{:?}", world.fake.calls());
}

// ---- #2441 part 2: link-form drop-ins ----

const THIRD: &str = "3333333333333333333333333333333333333333";
const FOURTH: &str = "4444444444444444444444444444444444444444";

/// Another snapshot in the world, whose agentctl reports `commit`.
fn next_snapshot(world: &World, commit: &str) -> Snapshot {
    let work = world._temporary.0.join(format!("work-{}", &commit[..4]));
    let next = make_snapshot_at(&world.fake, &world.root, &work, commit);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(next.agentctl(), commit.to_owned());
    next
}

fn headless_link(world: &World) -> PathBuf {
    snapshot::links_dir(&world.root).join("headless.service")
}

/// Refresh only `unit` onto `snapshot`.
fn refresh_unit(
    world: &World,
    unit: &str,
    snapshot: &Snapshot,
    allow_reload: bool,
) -> super::refresh::RefreshReport {
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(world);
    only.only = vec![unit.to_owned()];
    only.snapshot = snapshot.clone();
    only.allow_reload = allow_reload;
    refresh(&world.fake, &services, &only).unwrap()
}

#[test]
fn a_link_form_unit_moves_by_repointing_its_link_with_no_reload_either_way() {
    let world = world();
    add_headless_unit_file(&world);
    // The first move writes the link-form drop-in: the one reload.
    let report = refresh_unit(&world, "headless.service", &world.snapshot, true);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = row_for(&report, "headless.service");
    assert_eq!(row["form"], "drop-in");
    assert_eq!(row["reload"], "daemon-reload");
    assert_eq!(reload_calls(&world), 1);
    let drop_in = headless_drop_in(&world);
    let text = fs::read_to_string(&drop_in).unwrap();
    let modified = fs::metadata(&drop_in).unwrap().modified().unwrap();
    let link = headless_link(&world);
    assert_eq!(fs::read_link(&link).unwrap(), world.snapshot.path);
    // Later moves, with and without --no-reload: the link moves, nothing else changes.
    let mut previous = world.snapshot.path.clone();
    for (commit, allow_reload) in [(THIRD, false), (FOURTH, true)] {
        let next = next_snapshot(&world, commit);
        let report = refresh_unit(&world, "headless.service", &next, allow_reload);
        assert_eq!(report.exit_code, 0, "{}", report.text);
        let row = row_for(&report, "headless.service");
        assert_eq!(row["action"], "refreshed", "{}", report.text);
        assert_eq!(row["form"], "link");
        assert_eq!(row["reload"], "none");
        assert_eq!(row["link"]["old_target"], json!(previous));
        assert_eq!(row["link"]["new_target"], json!(next.path));
        assert_eq!(reload_calls(&world), 1, "{:?}", world.fake.calls());
        assert_eq!(fs::read_to_string(&drop_in).unwrap(), text);
        assert_eq!(
            fs::metadata(&drop_in).unwrap().modified().unwrap(),
            modified
        );
        assert_eq!(fs::read_link(&link).unwrap(), next.path);
        let pid = world.fake.pid("headless.service").unwrap();
        assert_eq!(world.fake.process_exe(pid), Some(next.agentctl()));
        let directory = PathBuf::from(report.document["run_directory"].as_str().unwrap());
        let rollback = fs::read_to_string(directory.join("ROLLBACK.sh")).unwrap();
        assert!(rollback.contains("ln -sfn"), "{rollback}");
        assert!(
            rollback.contains(&previous.to_string_lossy().into_owned()),
            "{rollback}"
        );
        assert!(
            !rollback.contains("systemctl --user daemon-reload"),
            "{rollback}"
        );
        assert!(rollback.contains("systemctl --user restart headless.service"));
        assert_eq!(
            fs::read_to_string(directory.join("headless.service.previous-link")).unwrap(),
            format!("{}\n", previous.display())
        );
        previous = next.path.clone();
    }
}

#[test]
fn a_failed_link_form_move_points_the_link_back_with_no_reload() {
    let world = world();
    add_headless_unit_file(&world);
    assert_eq!(
        refresh_unit(&world, "headless.service", &world.snapshot, true).exit_code,
        0
    );
    let next = next_snapshot(&world, THIRD);
    *world.fake.crashing.borrow_mut() = Some(next.agentctl());
    let report = refresh_unit(&world, "headless.service", &next, false);
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(
        row_for(&report, "headless.service")["action"],
        "rolled-back",
        "{}",
        report.text
    );
    assert_eq!(
        fs::read_link(headless_link(&world)).unwrap(),
        world.snapshot.path
    );
    let pid = world.fake.pid("headless.service").unwrap();
    assert_eq!(world.fake.process_exe(pid), Some(world.snapshot.agentctl()));
    assert_eq!(reload_calls(&world), 1, "{:?}", world.fake.calls());
}

#[test]
fn moving_a_legacy_drop_in_to_link_form_takes_exactly_one_reload() {
    let world = world();
    add_headless_unit_file(&world);
    // A drop-in written by an older refresh, naming a binary directly, loaded.
    let drop_in = headless_drop_in(&world);
    fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
    let legacy = "# Written by `agentctl services refresh` for snapshot 1111.\n[Service]\nExecStart=\nExecStart=/state/bin/agentctl-old --registry REG run-headless --approval-timeout 600 lead\n"
        .replace("REG", &world.registry.to_string_lossy());
    fs::write(&drop_in, legacy).unwrap();
    world.fake.daemon_reload().unwrap();
    world.fake.restart("headless.service").unwrap();
    let reloads = reload_calls(&world);
    let report = refresh_unit(&world, "headless.service", &world.snapshot, true);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(row_for(&report, "headless.service")["form"], "drop-in");
    assert_eq!(reload_calls(&world), reloads + 1);
    let text = fs::read_to_string(&drop_in).unwrap();
    assert!(text.contains("in link form"), "{text}");
    let directory = PathBuf::from(report.document["run_directory"].as_str().unwrap());
    let rollback = fs::read_to_string(directory.join("ROLLBACK.sh")).unwrap();
    // Its rollback puts the legacy drop-in back, removes the new link and reloads.
    assert!(rollback.contains("previous-drop-in.conf"), "{rollback}");
    assert!(
        rollback.contains(&format!("rm -f {}", headless_link(&world).display())),
        "{rollback}"
    );
    assert!(
        rollback.contains("systemctl --user daemon-reload"),
        "{rollback}"
    );
    let next = next_snapshot(&world, THIRD);
    let report = refresh_unit(&world, "headless.service", &next, true);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(reload_calls(&world), reloads + 1);
}

#[test]
fn a_unit_file_bridge_keeps_one_drop_in_text_across_snapshots() {
    let world = world();
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "filebridge.service",
        &format!(
            "[Unit]\nDescription=file bridge\n\n[Service]\nEnvironment=AGENTCTL_HOME=/state/home-old PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} --herdr-bin /team/bin/herdr chat run --bridge-state /state/filebridge\n"
        ),
    );
    let report = refresh_unit(&world, "filebridge.service", &world.snapshot, true);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let link = snapshot::links_dir(&world.root).join("filebridge.service");
    let drop_in = world
        .fake
        .drop_in_dir
        .join("filebridge.service.d")
        .join(DROP_IN);
    let text = fs::read_to_string(&drop_in).unwrap();
    assert!(
        text.contains(&format!("AGENTCTL_HOME={}", link.join("home").display())),
        "{text}"
    );
    // #3094 bridge-herdr-path: the flag installed in the command
    // survives in the one drop-in text, and the health probe gets it.
    // The drop-in is parsed rather than searched, because the renderer
    // double-quotes every word; the sibling sh -c bridge keeps the
    // flag inside one shell string, which is how the unquoted
    // substring passed there and failed here.
    let command = ExecCommand::parse(
        UnitText::parse(&text)
            .last("Service", "ExecStart")
            .expect("the drop-in names an ExecStart"),
    )
    .unwrap();
    assert!(
        command
            .argv
            .windows(2)
            .any(|pair| pair[0] == "--herdr-bin" && pair[1] == "/team/bin/herdr"),
        "{text}"
    );
    assert!(
        world.fake.health_args.borrow().iter().any(|args| {
            args.windows(2)
                .any(|pair| pair[0] == "--herdr-bin" && pair[1] == "/team/bin/herdr")
        }),
        "{:?}",
        world.fake.health_args.borrow()
    );
    let next = next_snapshot(&world, THIRD);
    let report = refresh_unit(&world, "filebridge.service", &next, false);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = row_for(&report, "filebridge.service");
    assert_eq!(row["form"], "link");
    assert_eq!(row["reload"], "none");
    assert_eq!(fs::read_to_string(&drop_in).unwrap(), text);
    assert_eq!(reload_calls(&world), 1);
    // services list sees it on the newest snapshot, through the link.
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let bridge = services
        .iter()
        .find(|service| service.unit == "filebridge.service")
        .unwrap();
    assert_eq!(bridge.link_root(), Some(world.root.clone()));
    assert_eq!(
        fs::canonicalize(bridge.run_binary()).unwrap(),
        fs::canonicalize(next.agentctl()).unwrap()
    );
    assert_eq!(
        fs::canonicalize(bridge.run_plugin_home().unwrap()).unwrap(),
        fs::canonicalize(next.home()).unwrap()
    );
}

#[test]
fn a_bridge_without_a_herdr_flag_keeps_lacking_it() {
    // #3094 bridge-herdr-path: refresh preserves commands rather
    // than inventing arguments, and it has no Herdr input of its own.
    // A deployed bridge migrates through the install warning and the
    // one-line drop-in edit, never through a guessed path here.
    let world = world();
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "oldbridge.service",
        &format!(
            "[Unit]\nDescription=old bridge\n\n[Service]\nEnvironment=AGENTCTL_HOME=/state/home-old PATH=/usr/bin:/bin\nExecStart=/state/bin/agentctl-old --registry {registry} chat run --bridge-state /state/oldbridge\n"
        ),
    );
    let report = refresh_unit(&world, "oldbridge.service", &world.snapshot, true);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let drop_in = world
        .fake
        .drop_in_dir
        .join("oldbridge.service.d")
        .join(DROP_IN);
    let text = fs::read_to_string(&drop_in).unwrap();
    assert!(!text.contains("--herdr-bin"), "{text}");
    assert!(
        world
            .fake
            .health_args
            .borrow()
            .iter()
            .filter(|args| args.iter().any(|arg| arg == "/state/oldbridge"))
            .all(|args| !args.iter().any(|arg| arg == "--herdr-bin")),
        "{:?}",
        world.fake.health_args.borrow()
    );
}

#[test]
fn an_inactive_link_form_restore_unit_moves_its_link_only() {
    let world = world();
    let registry = world.registry.to_string_lossy().into_owned();
    world.fake.add_unit_file(
        "restore.service",
        &format!(
            "[Unit]\nDescription=boot restore\n\n[Service]\nType=oneshot\nExecStart=/state/bin/agentctl-old --registry {registry} restore\n"
        ),
    );
    world.fake.stop("restore.service").unwrap();
    let report = refresh_unit(&world, "restore.service", &world.snapshot, true);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        row_for(&report, "restore.service")["action"],
        "updated-inactive"
    );
    assert_eq!(reload_calls(&world), 1);
    let next = next_snapshot(&world, THIRD);
    let report = refresh_unit(&world, "restore.service", &next, false);
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let row = row_for(&report, "restore.service");
    assert_eq!(row["action"], "updated-inactive", "{}", report.text);
    assert_eq!(row["reload"], "none");
    assert_eq!(reload_calls(&world), 1);
    let link = snapshot::links_dir(&world.root).join("restore.service");
    assert_eq!(fs::read_link(link).unwrap(), next.path);
    assert!(world.fake.pid("restore.service").is_none());
}

#[test]
fn prune_keeps_every_snapshot_a_services_link_points_at() {
    let world = prune_world();
    let links = snapshot::links_dir(&world.root);
    fs::create_dir_all(&links).unwrap();
    std::os::unix::fs::symlink(&world.directories["stale"], links.join("idle.service")).unwrap();
    let report = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(world.directories["stale"].exists(), "{}", report.text);
    assert!(report.text.contains("services link"), "{}", report.text);
}

// ---- #2441: services transients (pre/post reload check) ----

/// A transient unit as `systemctl show` reports it.
fn transient_fields(unit: &str, active: &str, cgroup: &str) -> BTreeMap<String, String> {
    [
        ("Id", unit),
        ("Transient", "yes"),
        ("LoadState", "loaded"),
        ("ActiveState", active),
        (
            "SubState",
            if active == "active" {
                "running"
            } else {
                "dead"
            },
        ),
        ("ControlGroup", cgroup),
        ("MainPID", "0"),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value.to_owned()))
    .collect()
}

/// A fake cgroup directory with its accounting files.
fn write_cgroup(root: &Path, cgroup: &str, populated: bool, usage: Option<u64>) {
    let directory = root.join(cgroup.trim_start_matches('/'));
    fs::create_dir_all(&directory).unwrap();
    fs::write(
        directory.join("cgroup.events"),
        format!("populated {}\nfrozen 0\n", u8::from(populated)),
    )
    .unwrap();
    fs::write(
        directory.join("cgroup.procs"),
        if populated { "4242\n4243\n" } else { "" },
    )
    .unwrap();
    match usage {
        Some(usage) => fs::write(
            directory.join("cpu.stat"),
            format!("usage_usec {usage}\nuser_usec 1\nsystem_usec 1\n"),
        )
        .unwrap(),
        None => {
            let _ = fs::remove_file(directory.join("cpu.stat"));
        }
    }
    fs::write(directory.join("memory.current"), "1048576\n").unwrap();
}

const SCOPE_A: &str = "/user.slice/app.slice/run-meter-a.scope";
const SCOPE_B: &str = "/user.slice/app.slice/run-meter-b.scope";
const SCOPE_C: &str = "/user.slice/app.slice/run-meter-c.scope";
const SCOPE_D: &str = "/user.slice/app.slice/run-meter-d.scope";

#[test]
fn transients_record_lists_only_transient_units_with_their_cgroups() {
    let temporary = temporary("transients-list");
    let cgroups = temporary.0.join("cgroup");
    let fake = Fake::new(temporary.0.join("drop-ins"));
    write_cgroup(&cgroups, SCOPE_A, true, Some(1_000));
    let mut unit_file = transient_fields("bridge.service", "active", "/user.slice/bridge.service");
    unit_file.insert("Transient".into(), "no".into());
    *fake.transient_fields.borrow_mut() = vec![
        transient_fields("run-meter-a.scope", "active", SCOPE_A),
        unit_file,
    ];
    let units = super::transients::collect(&fake, &cgroups).unwrap();
    assert_eq!(units.len(), 1, "{units:?}");
    assert_eq!(units[0].unit, "run-meter-a.scope");
    assert_eq!(units[0].populated, Some(true));
    assert_eq!(units[0].processes, Some(2));
    assert_eq!(units[0].cpu_usage_usec, Some(1_000));
    assert_eq!(units[0].memory_current, Some(1_048_576));
    // Saved, it reads back the same; a second save to the same file is refused.
    let path = temporary.0.join("before.json");
    let document = super::transients::record(&units, 1.0);
    super::transients::save(&path, &document).unwrap();
    assert_eq!(super::transients::load(&path).unwrap(), units);
    assert!(super::transients::save(&path, &document).is_err());
    // A plain listing changed nothing: no systemctl call that acts.
    assert!(fake.calls().is_empty(), "{:?}", fake.calls());
}

#[test]
fn transients_check_names_a_live_scope_systemd_calls_dead() {
    let temporary = temporary("transients-check");
    let cgroups = temporary.0.join("cgroup");
    let fake = Fake::new(temporary.0.join("drop-ins"));
    for scope in [SCOPE_A, SCOPE_B, SCOPE_C, SCOPE_D] {
        write_cgroup(&cgroups, scope, true, Some(1_000));
    }
    *fake.transient_fields.borrow_mut() = vec![
        transient_fields("run-meter-a.scope", "active", SCOPE_A),
        transient_fields("run-meter-b.scope", "active", SCOPE_B),
        transient_fields("run-meter-c.scope", "active", SCOPE_C),
        transient_fields("run-meter-d.scope", "active", SCOPE_D),
    ];
    let saved = super::transients::collect(&fake, &cgroups).unwrap();
    // After a reload: A still metered; B's processes live on but systemd calls it dead (the
    // failure the check exists for); C finished; D lost its CPU accounting.
    write_cgroup(&cgroups, SCOPE_A, true, Some(5_000));
    write_cgroup(&cgroups, SCOPE_C, false, Some(1_200));
    write_cgroup(&cgroups, SCOPE_D, true, None);
    *fake.transient_fields.borrow_mut() = vec![
        transient_fields("run-meter-a.scope", "active", SCOPE_A),
        transient_fields("run-meter-b.scope", "inactive", SCOPE_B),
        transient_fields("run-meter-d.scope", "active", SCOPE_D),
        transient_fields(
            "run-new.scope",
            "active",
            "/user.slice/app.slice/run-new.scope",
        ),
    ];
    let report = super::transients::check(&fake, &cgroups, &saved).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let verdict = |unit: &str| {
        report.document["units"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["unit"] == unit)
            .map(|row| row["verdict"].as_str().unwrap().to_owned())
            .unwrap()
    };
    assert_eq!(verdict("run-meter-a.scope"), "kept", "{}", report.text);
    assert_eq!(verdict("run-meter-b.scope"), "lost", "{}", report.text);
    assert_eq!(verdict("run-meter-c.scope"), "ended", "{}", report.text);
    assert_eq!(verdict("run-meter-d.scope"), "lost", "{}", report.text);
    assert_eq!(report.document["lost"], 2);
    assert_eq!(report.document["new_units"], json!(["run-new.scope"]));
    assert!(
        report
            .text
            .contains("run-meter-b.scope: LOST (/user.slice/app.slice/run-meter-b.scope): its cgroup still has processes, but systemd reports it inactive/dead"),
        "{}",
        report.text
    );
    assert!(report.text.contains("LOST: 2 of 4"), "{}", report.text);
    // A unit systemd no longer lists at all, cgroup alive, is lost too; all kept is exit 0.
    *fake.transient_fields.borrow_mut() =
        vec![transient_fields("run-meter-a.scope", "active", SCOPE_A)];
    let only_a: Vec<_> = saved
        .iter()
        .filter(|unit| unit.unit == "run-meter-a.scope")
        .cloned()
        .collect();
    let report = super::transients::check(&fake, &cgroups, &only_a).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let only_b: Vec<_> = saved
        .iter()
        .filter(|unit| unit.unit == "run-meter-b.scope")
        .cloned()
        .collect();
    let report = super::transients::check(&fake, &cgroups, &only_b).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("no longer lists the unit by name"),
        "{}",
        report.text
    );
}

/// The candidate snapshot of `new` fabricated in place, so turnover's build step reuses it
/// (as the other applying turnover tests do), with its binary reporting `new`.
fn fabricate_candidate(world: &World, new: &str) -> PathBuf {
    let release = world._temporary.0.join("release-candidate");
    fs::create_dir_all(&release).unwrap();
    for name in [
        "agentctl",
        "agentctl-slack-outbound",
        "agentctl-slack-plugin",
    ] {
        fs::write(release.join(name), format!("#!/bin/sh\necho {name}\n")).unwrap();
    }
    let destination = world.root.join("snapshots").join(&new[..12]);
    fs::create_dir_all(destination.join("bin")).unwrap();
    fs::create_dir_all(destination.join("home/plugins/slack")).unwrap();
    for (from, to) in [
        ("agentctl", snapshot::AGENTCTL),
        ("agentctl-slack-outbound", snapshot::OUTBOUND),
        ("agentctl-slack-plugin", snapshot::PLUGIN),
    ] {
        fs::copy(release.join(from), destination.join(to)).unwrap();
        fs::set_permissions(destination.join(to), fs::Permissions::from_mode(0o500)).unwrap();
    }
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
        destination.join(snapshot::MANIFEST),
    )
    .unwrap();
    let files: serde_json::Map<String, Value> = [
        snapshot::AGENTCTL,
        snapshot::OUTBOUND,
        snapshot::PLUGIN,
        snapshot::MANIFEST,
    ]
    .into_iter()
    .map(|relative| {
        (
            relative.to_owned(),
            json!({"sha256": world.fake.file_sha256(&destination.join(relative)), "bytes": fs::metadata(destination.join(relative)).unwrap().len()}),
        )
    })
    .collect();
    fs::write(
        destination.join("snapshot.json"),
        json!({
            "schema": snapshot::SNAPSHOT_SCHEMA,
            "commit": new,
            "built_at": 1_800_000_000_u64,
            "source": {"test": true},
            "files": files,
        })
        .to_string(),
    )
    .unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(destination.join(snapshot::AGENTCTL), new.to_owned());
    destination
}

#[test]
fn turnover_by_default_skips_a_unit_that_needs_a_reload_and_moves_the_rest() {
    let world = world();
    add_headless_unit_file(&world);
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    fabricate_candidate(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    assert!(!options.allow_reload);
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    // The unit file is skipped unchanged and named; the transient units still move, and a
    // scheduled run is not a failure for it.
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(reload_calls(&world), 0, "{:?}", world.fake.calls());
    assert!(!headless_drop_in(&world).exists());
    let state = &world.fake.show(&["headless.service".to_owned()]).unwrap()[0];
    assert!(!state.need_daemon_reload);
    assert!(
        report.text.contains(
            "headless.service not moved (no reload without --allow-reload): needs-daemon-reload"
        ),
        "{}",
        report.text
    );
    let refreshed: Vec<String> = report.document["refreshes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|document| document["services"].as_array().cloned().unwrap_or_default())
        .filter(|row| row["action"] == "refreshed")
        .map(|row| row["unit"].as_str().unwrap().to_owned())
        .collect();
    assert!(
        refreshed.contains(&"watch.service".to_owned())
            && refreshed.contains(&"bridge.service".to_owned()),
        "{refreshed:?}\n{}",
        report.text
    );
}

/// Notify environments for one phase, as maps (#3010).
fn turnover_notifies(world: &World, phase: &str) -> Vec<BTreeMap<String, String>> {
    world
        .fake
        .notify_calls
        .borrow()
        .iter()
        .map(|(_, environment)| environment.iter().cloned().collect())
        .filter(|environment: &BTreeMap<String, String>| {
            environment.get("TURNOVER_PHASE").map(String::as_str) == Some(phase)
        })
        .collect()
}

/// Refreshed units beside a needs-daemon-reload skip and an inactive
/// skip, with notify on (#3010). Generic fixture names only.
fn turnover_skip_mix() -> (World, TurnoverOptions, String, String) {
    let world = world();
    add_headless_unit_file(&world);
    world.fake.add_unit_file(
        "inactive-watch.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir /state/inactive-watch\nWorkingDirectory=/tmp\n",
            world.registry.display()
        ),
    );
    {
        let mut units = world.fake.units.borrow_mut();
        let inactive = units.get_mut("inactive-watch.service").unwrap();
        inactive.active = "inactive".into();
        inactive.pid = None;
    }
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    fabricate_candidate(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    (world, options, old, new)
}

fn turnover_refresh_entry<'a>(
    report: &'a super::turnover::TurnoverReport,
    unit: &str,
) -> &'a Value {
    report.document["refreshes"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|document| document["services"].as_array().into_iter().flatten())
        .find(|row| row["unit"] == unit)
        .unwrap_or_else(|| panic!("no refresh entry for {unit}: {}", report.text))
}

#[test]
fn turnover_skips_and_inactive_units_do_not_fail_an_otherwise_successful_run() {
    // #3010: a needs-daemon-reload skip and an inactive skip are named
    // with their reasons and do not change the exit status, as the
    // services guide says.
    let (world, options, _old, _new) = turnover_skip_mix();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(
        report.document["refreshes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|document| document["exit_code"] == 0),
        "{}",
        report.text
    );
    assert_eq!(
        turnover_refresh_entry(&report, "bridge.service")["action"],
        "refreshed"
    );
    let headless = turnover_refresh_entry(&report, "headless.service");
    assert_eq!(headless["action"], "skipped", "{}", report.text);
    assert!(
        headless["reason"]
            .as_str()
            .unwrap()
            .starts_with("needs-daemon-reload: "),
        "{headless}"
    );
    let inactive = turnover_refresh_entry(&report, "inactive-watch.service");
    assert_eq!(inactive["action"], "skipped", "{}", report.text);
    assert_eq!(inactive["reason"], "the unit is inactive, not active");
    assert!(
        turnover_notifies(&world, "run-failed").is_empty(),
        "{:?}",
        world.fake.notify_calls.borrow()
    );
    let done = turnover_notifies(&world, "unit-done");
    let verdict = |unit: &str| {
        done.iter()
            .find(|environment| environment["TURNOVER_UNIT"] == unit)
            .unwrap_or_else(|| panic!("no unit-done for {unit}: {done:?}"))["TURNOVER_VERDICT"]
            .clone()
    };
    assert!(
        verdict("headless.service").starts_with("skipped: needs-daemon-reload: "),
        "{done:?}"
    );
    assert_eq!(
        verdict("inactive-watch.service"),
        "skipped: the unit is inactive, not active"
    );
}

#[test]
fn turnover_global_failure_after_clean_refreshes_names_the_global_binary() {
    // #3010: every refresh report can exit 0 and the run still exit 1
    // when the global binary move fails after them. The alert must name
    // that binary and its reason, never a blank unit, and must not blame
    // the skipped units.
    let (world, mut options, old, _new) = turnover_skip_mix();
    let global = world._temporary.0.join("global-bin/agentctl");
    fs::create_dir_all(global.parent().unwrap()).unwrap();
    fs::write(&global, "old global\n").unwrap();
    // The fake keeps reporting the old commit for this path, so the
    // post-move verification fails and the move rolls back.
    world.fake.commits.borrow_mut().insert(global.clone(), old);
    options.global_binary = Some(global.clone());
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.document["refreshes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|document| document["exit_code"] == 0),
        "{}",
        report.text
    );
    assert_eq!(
        turnover_refresh_entry(&report, "bridge.service")["action"],
        "refreshed"
    );
    assert_eq!(
        turnover_refresh_entry(&report, "headless.service")["action"],
        "skipped"
    );
    assert_eq!(
        turnover_refresh_entry(&report, "inactive-watch.service")["action"],
        "skipped"
    );
    let failed = turnover_notifies(&world, "run-failed");
    assert!(!failed.is_empty(), "{}", report.text);
    for environment in &failed {
        assert_eq!(
            environment["TURNOVER_UNIT"],
            global.display().to_string(),
            "{failed:?}"
        );
        let verdict = &environment["TURNOVER_VERDICT"];
        assert!(verdict.starts_with("exit-1: "), "{verdict}");
        assert!(
            verdict.contains("global binary move failed and was rolled back"),
            "{verdict}"
        );
        assert!(!verdict.contains("headless.service"), "{verdict}");
        assert!(!verdict.contains("inactive-watch.service"), "{verdict}");
    }
    assert!(
        report
            .text
            .contains("global binary move failed and was rolled back"),
        "{}",
        report.text
    );
}

#[test]
fn turnover_interrupted_refresh_names_the_unit_it_did_not_attempt() {
    // #3010: an interrupt is a named cause, not a blank-unit exit 1.
    let (world, mut options, _old, _new) = turnover_skip_mix();
    // One registry: registry order is sorted by canonical path, so which
    // registry is first depends on where the fixture temp directory sits.
    world
        .fake
        .units
        .borrow_mut()
        .retain(|name, _| name != "other-team.service" && name != "inactive-watch.service");
    options.interrupted = Some(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
        true,
    )));
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["TURNOVER_UNIT"], "watch.service");
    assert!(
        failed[0]["TURNOVER_VERDICT"]
            .contains("exit-1: watch.service: not-attempted: the refresh was interrupted"),
        "{failed:?}"
    );
}

/// A synthetic value no notify environment may carry (#3010).
const NOTIFY_SENTINEL: &str = "synthetic-token-3010-do-not-notify";

fn assert_no_notify_env_contains(world: &World, needle: &str) {
    for (_, environment) in world.fake.notify_calls.borrow().iter() {
        for (name, value) in environment {
            assert!(
                !name.contains(needle) && !value.contains(needle),
                "notify environment carries {needle}: {environment:?}"
            );
        }
    }
}

/// Report options at the commit the fixture units already run, with
/// notify on (#3010).
fn turnover_current_options(world: &World) -> TurnoverOptions {
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let mut options = turnover_options(world, checkout);
    options.revision = old;
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    options
}

/// Only the transient watcher, applying, with notify on (#3010).
fn turnover_watch_only() -> (World, TurnoverOptions) {
    let world = world();
    world
        .fake
        .units
        .borrow_mut()
        .retain(|name, _| name == "watch.service");
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    fabricate_candidate(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    (world, options)
}

fn add_unreadable_script(world: &World, unit: &str, script: &str) {
    let exec = ExecCommand {
        prefix: String::new(),
        argv: vec!["/bin/sh".into(), "-c".into(), script.to_owned()],
    }
    .render();
    let text = format!("[Service]\nExecStart={exec}\nWorkingDirectory=/tmp\n");
    let fragment = PathBuf::from(format!("/home/u/.config/systemd/user/{unit}"));
    world.fake.units.borrow_mut().insert(
        unit.to_owned(),
        FakeUnit {
            transient: false,
            loaded: format!("# {}\n{text}", fragment.display()),
            text,
            fragment,
            active: "active".into(),
            pid: None,
        },
    );
}

#[test]
fn turnover_unreadable_alert_names_units_without_their_values() {
    // #3010: an unreadable cause has no registry, so each registry is
    // alerted. The script and the raw parse value stay local, even
    // though both carry the sentinel.
    let world = world();
    let options = turnover_current_options(&world);
    add_unreadable_script(
        &world,
        "scripted.service",
        &format!(
            "/state/bin/agentctl-old --registry {} watch-agents; SYNTHETIC_TOKEN={NOTIFY_SENTINEL} /bin/true",
            world.registry.display()
        ),
    );
    let text = format!(
        "[Service]\nEnvironment={NOTIFY_SENTINEL}\nExecStart=/state/bin/agentctl-old --registry {} watch-agents\n",
        world.registry.display()
    );
    let fragment = PathBuf::from("/home/u/.config/systemd/user/unparsed.service");
    world.fake.units.borrow_mut().insert(
        "unparsed.service".to_owned(),
        FakeUnit {
            transient: false,
            loaded: format!("# {}\n{text}", fragment.display()),
            text,
            fragment,
            active: "active".into(),
            pid: None,
        },
    );
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert!(report.text.contains(NOTIFY_SENTINEL), "{}", report.text);
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 2, "{failed:?}");
    for environment in &failed {
        assert!(environment["TURNOVER_UNIT"].contains("scripted.service"));
        assert!(environment["TURNOVER_UNIT"].contains("unparsed.service"));
        let verdict = &environment["TURNOVER_VERDICT"];
        assert!(verdict.starts_with("exit-75: "), "{verdict}");
        assert!(
            verdict.contains("unreadable: its sh -c script runs more than the agentctl command"),
            "{verdict}"
        );
        assert!(
            verdict.contains("unreadable: an Environment word has no ="),
            "{verdict}"
        );
    }
    assert_no_notify_env_contains(&world, NOTIFY_SENTINEL);
}

fn add_watch_sentinel_environment(world: &World) {
    let mut units = world.fake.units.borrow_mut();
    let watch = units.get_mut("watch.service").unwrap();
    for text in [&mut watch.text, &mut watch.loaded] {
        *text = text.replace(
            "\nExecStart=\n",
            &format!("\nEnvironment=\"SYNTHETIC_TOKEN={NOTIFY_SENTINEL}\"\nExecStart=\n"),
        );
    }
}

#[test]
fn turnover_transient_environment_difference_notifies_keys_only() {
    // #3010: systemd reads the check unit's Environment back changed.
    // Notify gets the differing key, and the local report on disk
    // keeps both synthetic values.
    let (world, options) = turnover_watch_only();
    add_watch_sentinel_environment(&world);
    *world.fake.rewrite_property.borrow_mut() = Some((
        NOTIFY_SENTINEL.to_owned(),
        "synthetic-token-3010-changed".to_owned(),
    ));
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let entry = turnover_refresh_entry(&report, "watch.service");
    assert_eq!(entry["action"], "failed-unchanged", "{}", report.text);
    assert!(entry["error"].as_str().unwrap().contains(NOTIFY_SENTINEL));
    let run = report.document["refreshes"][0]["run_directory"]
        .as_str()
        .unwrap();
    let disk = fs::read_to_string(Path::new(run).join("report.json")).unwrap();
    assert!(disk.contains(NOTIFY_SENTINEL), "{disk}");
    assert!(disk.contains("synthetic-token-3010-changed"), "{disk}");
    let done = turnover_notifies(&world, "unit-done");
    assert_eq!(done.len(), 1, "{done:?}");
    assert!(
        done[0]["TURNOVER_VERDICT"].contains(
            "failed-unchanged: systemd-run does not reproduce the unit's definition: \
             differing keys Service.Environment"
        ),
        "{done:?}"
    );
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["TURNOVER_UNIT"], "watch.service");
    assert!(
        failed[0]["TURNOVER_VERDICT"].contains("differing keys Service.Environment"),
        "{failed:?}"
    );
    assert_no_notify_env_contains(&world, "synthetic-token-3010");
}

#[test]
fn turnover_systemd_run_output_stays_in_the_local_report() {
    // #3010: systemd-run output may echo the property it refused, so
    // notify gets only what failed.
    let (world, options) = turnover_watch_only();
    add_watch_sentinel_environment(&world);
    *world.fake.refuse_property.borrow_mut() = Some(NOTIFY_SENTINEL.to_owned());
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(report.text.contains(NOTIFY_SENTINEL), "{}", report.text);
    let failed = turnover_notifies(&world, "run-failed");
    assert!(
        failed[0]["TURNOVER_VERDICT"]
            .contains("systemd-run refused the unit's properties (command output"),
        "{failed:?}"
    );
    assert_no_notify_env_contains(&world, NOTIFY_SENTINEL);
}

#[test]
fn turnover_unknown_gardening_alert_names_the_row() {
    // #3010: a report whose tab_hygiene duty cannot be read alerts
    // that registry, and the config error stays in the local report.
    let world = world();
    world
        .fake
        .units
        .borrow_mut()
        .retain(|name, _| name == "watch.service");
    let options = turnover_current_options(&world);
    fs::write(world.registry.join("restore.json"), "{ not json\n").unwrap();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert!(
        report.document["gardening"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("restore.json"),
        "{}",
        report.text
    );
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["TURNOVER_UNIT"], "tab-gardening");
    assert_eq!(
        failed[0]["TURNOVER_REGISTRY"],
        world.registry.display().to_string()
    );
    assert!(
        failed[0]["TURNOVER_VERDICT"].contains(
            "exit-75: tab-gardening: tab-gardening unknown: the tab_hygiene duty cannot be read"
        ),
        "{failed:?}"
    );
    assert!(
        !failed[0]["TURNOVER_VERDICT"].contains("restore.json"),
        "{failed:?}"
    );
}

#[test]
fn turnover_rollback_failed_alert_names_the_unit_and_both_reasons() {
    // #3010: the new watcher and the restored old watcher both miss
    // the health window, so the run exits 4 and says so by unit.
    let (world, options) = turnover_watch_only();
    world.fake.watch_progress.set(false);
    world.fake.watch_pass_delay.set(Duration::from_secs(600));
    world.fake.sleep(Duration::from_secs(3600));
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 4, "{}", report.text);
    assert_eq!(
        turnover_refresh_entry(&report, "watch.service")["action"],
        "rollback-failed",
        "{}",
        report.text
    );
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    assert_eq!(failed[0]["TURNOVER_UNIT"], "watch.service");
    let verdict = &failed[0]["TURNOVER_VERDICT"];
    assert!(
        verdict.starts_with("exit-4: watch.service: rollback-failed: "),
        "{verdict}"
    );
    assert!(
        verdict.contains("; rollback failed: restored to the old definition and binary, but "),
        "{verdict}"
    );
    let done = turnover_notifies(&world, "unit-done");
    assert!(
        done[0]["TURNOVER_VERDICT"].contains("rollback-failed: "),
        "{done:?}"
    );
}

#[test]
fn turnover_many_causes_bound_the_notify_environment() {
    // #3010: many causes cannot make notify fail with E2BIG. Both
    // fields end with the marker, and the local report keeps all.
    let world = world();
    world
        .fake
        .units
        .borrow_mut()
        .retain(|name, _| name == "watch.service");
    let options = turnover_current_options(&world);
    for index in 0..160 {
        add_unreadable_script(
            &world,
            &format!("unreadable-{index:03}.service"),
            "/state/bin/agentctl-old watch-agents; /bin/true",
        );
    }
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert!(report.text.contains("unreadable-159.service"));
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    let marker = " ... [truncated; see the local report]";
    assert!(failed[0]["TURNOVER_UNIT"].len() <= NOTIFY_UNIT_MAX_BYTES);
    assert!(failed[0]["TURNOVER_UNIT"].ends_with(marker), "{failed:?}");
    assert!(failed[0]["TURNOVER_VERDICT"].len() <= NOTIFY_VERDICT_MAX_BYTES);
    assert!(
        failed[0]["TURNOVER_VERDICT"].ends_with(marker),
        "{failed:?}"
    );
    assert!(failed[0]["TURNOVER_VERDICT"].starts_with("exit-75: unreadable-000.service:"));
}

/// One unit of this registry whose binary the fake knows no commit for,
/// left in `state` (#3074).
fn add_unknown_unit(world: &World, unit: &str, binary: &str, command: &str, state: &str) {
    world.fake.add_unit_file(
        unit,
        &format!(
            "[Service]\nExecStart={binary} --registry {} {command}\nWorkingDirectory=/tmp\n",
            world.registry.display()
        ),
    );
    let mut units = world.fake.units.borrow_mut();
    let entry = units.get_mut(unit).unwrap();
    entry.active = state.into();
    if state != "active" {
        entry.pid = None;
    }
}

#[test]
fn turnover_inactive_unknown_units_are_skipped_and_named_without_failing() {
    // #3074: legacy long-running units that are not running -- one whose
    // binary reports no commit, one whose commit cannot be compared in
    // the checkout -- are skipped untouched and named, while the live
    // unit refreshes and the run succeeds, in apply, report and dry-run
    // alike. They are nobody's run-failed cause.
    let (world, mut options) = turnover_watch_only();
    fs::write(world.registry.join("tab-hygiene.pin"), "manual layout\n").unwrap();
    add_unknown_unit(
        &world,
        "legacy-watch.service",
        "/state/bin/agentctl-legacy",
        "watch-agents",
        "inactive",
    );
    add_unknown_unit(
        &world,
        "elsewhere-watch.service",
        "/state/bin/agentctl-elsewhere",
        "watch-agents",
        "inactive",
    );
    world.fake.commits.borrow_mut().insert(
        PathBuf::from("/state/bin/agentctl-elsewhere"),
        "3333333333333333333333333333333333333333".to_owned(),
    );
    let legacy_before = world.fake.service_text("legacy-watch.service");
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(
        turnover_refresh_entry(&report, "watch.service")["action"],
        "refreshed",
        "{}",
        report.text
    );
    for unit in ["legacy-watch.service", "elsewhere-watch.service"] {
        let row = report.document["services"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["unit"] == unit)
            .unwrap_or_else(|| panic!("no row for {unit}: {}", report.text))
            .clone();
        assert_eq!(row["decision"], "unknown", "{}", report.text);
        assert_eq!(row["active_state"], "inactive", "{}", report.text);
        assert!(
            report
                .text
                .contains(&format!("skipped inactive unknown unit {unit}:"))
                && report.text.contains("does not fail the run"),
            "{}",
            report.text
        );
        assert!(
            report.document["notes"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .any(|note| note.contains(unit) && note.contains("does not fail the run")),
            "{}",
            report.text
        );
        assert!(
            !world.fake.calls().iter().any(|call| call.contains(unit)),
            "{:?}",
            world.fake.calls()
        );
    }
    assert_eq!(
        world.fake.service_text("legacy-watch.service"),
        legacy_before
    );
    assert!(turnover_notifies(&world, "run-failed").is_empty());
    // The live unit is current now and gardening is held, so a report
    // where only the inactive unknowns remain is clean, not 75 or 74.
    options.report_only = true;
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(
        report
            .text
            .contains("skipped inactive unknown unit legacy-watch.service:"),
        "{}",
        report.text
    );
    options.report_only = false;
    options.dry_run = true;
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(
        report
            .text
            .contains("skipped inactive unknown unit elsewhere-watch.service:"),
        "{}",
        report.text
    );
    assert!(turnover_notifies(&world, "run-failed").is_empty());
}

#[test]
fn turnover_unknown_units_that_are_not_proved_inactive_still_fail_and_alert() {
    // #3074: only a long-running unit systemd calls inactive is quiet.
    // An active, activating or failed unknown, an inactive restore
    // oneshot (inactive is its normal state between boots), an inactive
    // unit that cannot be read at all (its kind is unproved), and the
    // global binary (no unit state) each still exit 75 and are named in
    // the alert; the inactive legacy unit beside them is not blamed.
    let world = world();
    world
        .fake
        .units
        .borrow_mut()
        .retain(|name, _| name == "watch.service");
    let mut options = turnover_current_options(&world);
    fs::write(world.registry.join("tab-hygiene.pin"), "manual layout\n").unwrap();
    for (unit, binary, command, state) in [
        (
            "active-watch.service",
            "/state/bin/agentctl-active",
            "watch-agents",
            "active",
        ),
        (
            "activating-watch.service",
            "/state/bin/agentctl-activating",
            "watch-agents",
            "activating",
        ),
        (
            "failed-watch.service",
            "/state/bin/agentctl-failed",
            "watch-agents",
            "failed",
        ),
        (
            "legacy-restore.service",
            "/state/bin/agentctl-restore",
            "restore",
            "inactive",
        ),
        (
            "legacy-watch.service",
            "/state/bin/agentctl-legacy",
            "watch-agents",
            "inactive",
        ),
    ] {
        add_unknown_unit(&world, unit, binary, command, state);
    }
    add_unreadable_script(
        &world,
        "unreadable-legacy.service",
        "/state/bin/agentctl-old watch-agents; /bin/true",
    );
    {
        let mut units = world.fake.units.borrow_mut();
        let entry = units.get_mut("unreadable-legacy.service").unwrap();
        entry.active = "inactive".into();
        entry.pid = None;
    }
    options.global_binary = Some(PathBuf::from("/state/bin/agentctl-global-mystery"));
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert!(
        report
            .text
            .contains("skipped inactive unknown unit legacy-watch.service:"),
        "{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("legacy-restore.service: the binary reports no commit")
            && report.text.contains("inactive between boots"),
        "{}",
        report.text
    );
    let global = report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["kind"] == "global")
        .expect("global row")
        .clone();
    assert_eq!(global["decision"], "unknown", "{}", report.text);
    assert_eq!(global["active_state"], Value::Null, "{}", report.text);
    let failed = turnover_notifies(&world, "run-failed");
    assert_eq!(failed.len(), 1, "{failed:?}");
    for unit in [
        "active-watch.service",
        "activating-watch.service",
        "failed-watch.service",
        "legacy-restore.service",
        "unreadable-legacy.service",
        "/state/bin/agentctl-global-mystery",
    ] {
        assert!(
            failed[0]["TURNOVER_UNIT"].contains(unit)
                && failed[0]["TURNOVER_VERDICT"].contains(unit),
            "{unit} not alerted: {failed:?}"
        );
    }
    assert!(
        !failed[0]["TURNOVER_UNIT"].contains("legacy-watch.service")
            && !failed[0]["TURNOVER_VERDICT"].contains("legacy-watch.service"),
        "the inactive legacy unit is not a cause: {failed:?}"
    );
}

/// The #3075 use case, and a clock reading by its Unix second. Every
/// reading below was taken from the IANA zone itself, and every
/// applying one is after the fake world's own start, so no fixture
/// process appears to start in its future.
fn protected_window() -> ExclusionWindow {
    ExclusionWindow::parse("07:00-09:00 America/New_York").unwrap()
}

fn at(unix: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(unix)
}

#[test]
fn exclusion_window_judges_wall_time_boundaries_and_dst() {
    // #3075: [07:00, 09:00) in New York wall time, winter and summer,
    // through midnight when spelled so, and at both DST turns.
    let window = protected_window();
    assert_eq!(window.canonical(), "07:00-09:00 America/New_York");
    assert_eq!(
        ExclusionWindow::parse("  07:00-09:00   America/New_York ")
            .unwrap()
            .canonical(),
        "07:00-09:00 America/New_York"
    );
    for (unix, inside, observed) in [
        // 2027-01-18, EST.
        (1_800_273_599, false, "2027-01-18T06:59:59-05:00"),
        (1_800_273_600, true, "2027-01-18T07:00:00-05:00"),
        (1_800_280_799, true, "2027-01-18T08:59:59-05:00"),
        (1_800_280_800, false, "2027-01-18T09:00:00-05:00"),
        // 2027-07-14, EDT: the same wall window an hour earlier in UTC.
        (1_815_562_799, false, "2027-07-14T06:59:59-04:00"),
        (1_815_562_800, true, "2027-07-14T07:00:00-04:00"),
        (1_815_570_000, false, "2027-07-14T09:00:00-04:00"),
    ] {
        let check = window.check(at(unix)).unwrap();
        assert_eq!(check.observed_at, observed);
        assert_eq!(check.detail.is_some(), inside, "{observed}");
        if inside {
            let detail = check.detail.unwrap();
            assert!(
                detail.starts_with("exclusion-window: ")
                    && detail.contains("07:00-09:00 America/New_York")
                    && detail.contains("next scheduled run"),
                "{detail}"
            );
        }
    }
    let overnight = ExclusionWindow::parse("22:00-06:00 America/New_York").unwrap();
    for (unix, inside) in [
        (1_800_333_000, true),  // 23:30
        (1_800_268_200, true),  // 05:30
        (1_800_270_000, false), // 06:00, the end minute
        (1_800_291_600, false), // 12:00
    ] {
        assert_eq!(
            overnight.check(at(unix)).unwrap().detail.is_some(),
            inside,
            "{unix}"
        );
    }
    // Spring forward 2027-03-14: 01:59 EST, then 03:00 EDT, and no
    // reading in the gap. Fall back 2027-11-07: 01:30 twice, both in.
    let spring = ExclusionWindow::parse("01:30-03:30 America/New_York").unwrap();
    assert!(spring.check(at(1_805_007_540)).unwrap().detail.is_some());
    assert!(spring.check(at(1_805_007_600)).unwrap().detail.is_some());
    assert!(spring.check(at(1_805_009_400)).unwrap().detail.is_none());
    let fall = ExclusionWindow::parse("01:00-02:00 America/New_York").unwrap();
    for unix in [1_825_565_400, 1_825_569_000] {
        assert!(fall.check(at(unix)).unwrap().detail.is_some(), "{unix}");
    }
    assert!(fall.check(at(1_825_570_800)).unwrap().detail.is_none());
    for refused in [
        "",
        "07:00-09:00",
        "07:00-09:00 America/New_York extra",
        "7:00-09:00 America/New_York",
        "07:00-24:00 America/New_York",
        "07:60-09:00 America/New_York",
        "07:00/09:00 America/New_York",
        "07:00-09:00 New_York",
    ] {
        assert!(ExclusionWindow::parse(refused).is_err(), "{refused:?}");
    }
    assert!(ExclusionWindow::parse("07:00-07:00 America/New_York")
        .unwrap_err()
        .contains("empty"));
    assert!(ExclusionWindow::parse("07:00-09:00 New_York")
        .unwrap_err()
        .contains("IANA"));
    assert!(window.check(UNIX_EPOCH - Duration::from_secs(1)).is_err());
    assert_eq!(scheduled_outcome(74), ScheduledOutcome::Success);
}

#[test]
fn turnover_inside_its_exclusion_window_defers_before_discovery() {
    // #3075, the boot catch-up itself: the clock stands at 08:00 in
    // New York, as a Persistent timer firing a missed 05:30 run at
    // boot finds it. Every mode defers by name at 74, and nothing is
    // discovered, built, notified or moved. Outside the window the
    // same run proceeds and names the window; with no window, 08:00
    // is an ordinary run and its report names none.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    let mut options = turnover_options(&world, checkout);
    options.exclude_window = Some(protected_window());
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    options.global_binary = Some(PathBuf::from("/state/bin/agentctl-old"));
    world.fake.clock.set(at(1_800_277_200)); // 2027-01-18 08:00 EST
    let calls_before = world.fake.calls().len();
    for (report_only, dry_run, global_only) in [
        (false, false, false),
        (true, false, false),
        (false, true, false),
        (false, false, true),
    ] {
        options.report_only = report_only;
        options.dry_run = dry_run;
        options.global_only = global_only;
        let report = turnover(&world.fake, &Tables, &options).unwrap();
        assert_eq!(report.exit_code, 74, "{}", report.text);
        assert_eq!(report.document["candidate_commit"], new, "{}", report.text);
        assert_eq!(
            report.document["services"].as_array().unwrap().len(),
            0,
            "{}",
            report.text
        );
        let window = &report.document["exclusion_window"];
        assert_eq!(window["window"], "07:00-09:00 America/New_York");
        assert_eq!(window["start"], "07:00");
        assert_eq!(window["end"], "09:00");
        assert_eq!(window["timezone"], "America/New_York");
        assert_eq!(window["observed_at"], "2027-01-18T08:00:00-05:00");
        assert_eq!(window["deferred"], true);
        assert!(
            window["detail"]
                .as_str()
                .unwrap()
                .starts_with("exclusion-window: "),
            "{window}"
        );
        assert!(
            report
                .text
                .contains("exclusion-window: 2027-01-18T08:00:00-05:00")
                && report
                    .text
                    .contains("nothing was discovered, built, notified, or moved"),
            "{}",
            report.text
        );
        assert_eq!(world.fake.discovery_calls.get(), 0);
        assert_eq!(world.fake.calls().len(), calls_before);
        assert!(world.fake.notify_calls.borrow().is_empty());
    }
    // 09:00 is outside: the report discovers and says so.
    options.report_only = true;
    options.dry_run = false;
    options.global_only = false;
    world.fake.clock.set(at(1_800_280_800));
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert!(world.fake.discovery_calls.get() > 0, "{}", report.text);
    assert!(
        !report.document["services"].as_array().unwrap().is_empty(),
        "{}",
        report.text
    );
    assert_eq!(report.document["exclusion_window"]["deferred"], false);
    assert_eq!(
        report.document["exclusion_window"]["observed_at"],
        "2027-01-18T09:00:00-05:00"
    );
    assert!(
        report.text.contains("is outside 07:00-09:00"),
        "{}",
        report.text
    );
    // No window configured: 08:00 reports as it always did.
    options.exclude_window = None;
    world.fake.clock.set(at(1_800_277_200));
    let discovered = world.fake.discovery_calls.get();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert!(world.fake.discovery_calls.get() > discovered);
    assert!(
        report.document.get("exclusion_window").is_none(),
        "{report:?}"
    );
    assert!(!report.text.contains("exclusion-window"), "{}", report.text);
}

/// A watcher and a bridge to refresh, the clock at 06:59:45 in New
/// York (#3075): the watcher's own health soak carries the fake clock
/// past 07:00, so the window opens while a service is in hand.
fn turnover_opening_window() -> (World, TurnoverOptions) {
    let world = world();
    world
        .fake
        .units
        .borrow_mut()
        .retain(|name, _| name == "watch.service" || name == "bridge.service");
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    fabricate_candidate(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    options.exclude_window = Some(protected_window());
    options.notify = Some(vec!["/bin/notify".to_owned()]);
    world.fake.clock.set(at(1_800_273_585)); // 2027-01-18 06:59:45 EST
    (world, options)
}

#[test]
fn turnover_window_opening_mid_run_starts_nothing_new() {
    // #3075: the service in hand finishes, the bridge behind it is
    // never warned, discovered for a refresh or touched, its
    // unit-done verdict names the deferral, and no alert follows.
    let (world, options) = turnover_opening_window();
    let bridge_before = world.fake.service_text("bridge.service");
    let calls_before = world.fake.calls().len();
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 74, "{}", report.text);
    assert_eq!(report.document["exclusion_window"]["deferred"], true);
    assert!(
        report.document["exclusion_window"]["observed_at"]
            .as_str()
            .unwrap()
            .starts_with("2027-01-18T07:"),
        "{}",
        report.text
    );
    assert_eq!(
        turnover_refresh_entry(&report, "watch.service")["action"],
        "refreshed",
        "{}",
        report.text
    );
    assert!(
        report.document["refreshes"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|document| document["services"].as_array().into_iter().flatten())
            .all(|row| row["unit"] != "bridge.service"),
        "{}",
        report.text
    );
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    assert!(
        !world.fake.calls()[calls_before..]
            .iter()
            .any(|call| call.contains("bridge.service")),
        "{:?}",
        world.fake.calls()
    );
    let done = turnover_notifies(&world, "unit-done");
    let bridge = done
        .iter()
        .find(|environment| environment["TURNOVER_UNIT"] == "bridge.service")
        .expect("the bridge is named");
    assert!(
        bridge["TURNOVER_VERDICT"].starts_with("deferred: exclusion-window: "),
        "{bridge:?}"
    );
    assert!(turnover_notifies(&world, "run-failed").is_empty());
}

#[test]
fn turnover_deferral_keeps_a_harder_failure_and_its_alert() {
    // #3075: 74 is only a deferral with nothing failed. An active
    // unknown beside the same mid-run deferral still exits 75 and is
    // named in the alert, as it was before the window existed.
    let (world, options) = turnover_opening_window();
    add_unknown_unit(
        &world,
        "active-watch.service",
        "/state/bin/agentctl-active",
        "watch-agents",
        "active",
    );
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 75, "{}", report.text);
    assert_eq!(report.document["exclusion_window"]["deferred"], true);
    let failed = turnover_notifies(&world, "run-failed");
    assert!(
        failed
            .iter()
            .any(|environment| environment["TURNOVER_UNIT"].contains("active-watch.service")),
        "{failed:?}"
    );
}

#[test]
fn refresh_defers_a_service_whose_turn_falls_inside_the_window() {
    // #3075 at the refresh layer, one call holding both services: the
    // watcher's health soak opens the window, so the bridge behind it
    // in the same group is skipped untouched by the per-service check,
    // not failed.
    let world = world();
    let bridge_before = world.fake.service_text("bridge.service");
    let mut refresh_options = options(&world);
    let window = protected_window();
    refresh_options.defer_check = Some(std::sync::Arc::new(move |host, _service| {
        Ok(window.check(host.now())?.detail)
    }));
    world.fake.clock.set(at(1_800_273_585)); // 2027-01-18 06:59:45 EST
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let report = refresh(&world.fake, &services, &refresh_options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    let rows = report.document["services"].as_array().unwrap();
    let bridge = rows
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(bridge["action"], "skipped", "{}", report.text);
    assert!(
        bridge["reason"]
            .as_str()
            .unwrap()
            .starts_with("exclusion-window: 2027-01-18T07:"),
        "{bridge:?}"
    );
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    assert!(
        rows.iter()
            .any(|row| row["unit"] == "watch.service" && row["action"] == "refreshed"),
        "{rows:?}"
    );
}

// #3109 team-pinned-agentctl: one registry deploys from its committed
// gitlink, and host-wide turnover, the global binary, another team,
// and another host's units all stay outside it.

fn team_git(checkout: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(checkout)
        .args(args)
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "user.email")
        .env("GIT_CONFIG_VALUE_0", "team-pin@test")
        .env("GIT_CONFIG_KEY_1", "user.name")
        .env("GIT_CONFIG_VALUE_1", "team-pin")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A harness repository whose committed tree pins `commit` at
/// a tools submodule, not initialised. The
/// objects come from the checkout the test names with `--from`, as
/// a mirror would supply them.
fn team_pin_superproject(base: &Path, commit: &str) -> PathBuf {
    let superproject = base.join("harness");
    fs::create_dir_all(superproject.join("tools/agent-utils")).unwrap();
    team_git(&superproject, &["init", "--quiet"]);
    fs::write(superproject.join("README.md"), "team\n").unwrap();
    team_git(
        &superproject,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{commit},tools/agent-utils"),
        ],
    );
    team_git(&superproject, &["add", "README.md"]);
    team_git(&superproject, &["commit", "-q", "-m", "pin"]);
    superproject
}

fn team_pin_options(
    world: &World,
    superproject: PathBuf,
    source: PathBuf,
    mode: TeamPinMode,
) -> TeamPinOptions {
    TeamPinOptions {
        registry: world.registry.clone(),
        root: world.root.clone(),
        superproject,
        submodule: PathBuf::from("tools/agent-utils"),
        source: Some(source),
        mode,
        allow_uncovered: Vec::new(),
        drop_in_dir: world.fake.drop_in_dir.clone(),
        cargo: None,
        work_dir: world._temporary.0.clone(),
        keep_work: false,
        health_timeout: Duration::from_secs(60),
        health_timeouts: std::collections::BTreeMap::new(),
        headless_wait: Duration::from_secs(30),
        allow_reload: true,
        force: false,
        interrupted: None,
        hostname: Some("host-one.example".to_owned()),
    }
}

#[test]
fn a_team_pin_apply_moves_one_registry_and_flips_current_last() {
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    let superproject = team_pin_superproject(&world._temporary.0, &new);
    let destination = fabricate_candidate_snapshot(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    // Another host's restore oneshot, in the shared unit directory.
    world.fake.add_unit_file(
        "restore-other-host.service",
        &format!(
            "[Unit]\nConditionHost=host-two*\n\n[Service]\nExecStart=/state/bin/agentctl-old --registry {} restore\n",
            world.registry.display()
        ),
    );
    {
        let mut units = world.fake.units.borrow_mut();
        let unit = units.get_mut("restore-other-host.service").unwrap();
        unit.active = "inactive".into();
        unit.pid = None;
    }
    let global = world._temporary.0.join("global-agentctl");
    std::os::unix::fs::symlink(world.snapshot.agentctl(), &global).unwrap();
    let other_before = world.fake.service_text("other-team.service");
    let other_pid = world.fake.pid("other-team.service");
    let restore_before = world.fake.service_text("restore-other-host.service");

    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    assert_eq!(status.document["pinned_commit"], new);
    assert_eq!(
        status.document["other_host_units"][0]["unit"],
        "restore-other-host.service"
    );
    assert!(!world.registry.join("team-pin.json").exists());

    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["converged"], true);
    let team = team_dir(&world.root, &world.registry);
    assert_eq!(fs::read_link(team.join("current")).unwrap(), destination);
    assert!(world.registry.join("team-pin.json").exists());
    assert!(Path::new(report.document["deploy_record"].as_str().unwrap()).exists());
    // The boundary: another team, another host, and the global link
    // are byte-identical, process included.
    assert_eq!(world.fake.service_text("other-team.service"), other_before);
    assert_eq!(world.fake.pid("other-team.service"), other_pid);
    assert_eq!(
        world.fake.service_text("restore-other-host.service"),
        restore_before
    );
    assert_eq!(fs::read_link(&global).unwrap(), world.snapshot.agentctl());
    for unit in ["bridge.service", "watch.service"] {
        assert!(
            world
                .fake
                .service_text(unit)
                .contains(&destination.to_string_lossy().into_owned()),
            "{unit} did not move to the pin"
        );
    }
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 0, "{}", status.text);

    // Rollback is a committed gitlink revert deployed the same way,
    // and previous then holds the commit current came from.
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    team_git(
        &superproject,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{old},tools/agent-utils"),
        ],
    );
    team_git(&superproject, &["commit", "-q", "-m", "revert pin"]);
    let rollback = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(rollback.exit_code, 0, "{}", rollback.text);
    assert_eq!(
        fs::read_link(team.join("current")).unwrap(),
        old_destination
    );
    assert_eq!(fs::read_link(team.join("previous")).unwrap(), destination);
}

#[test]
fn an_uncovered_unit_blocks_a_team_pin_and_a_crash_never_flips_current() {
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    let superproject = team_pin_superproject(&world._temporary.0, &new);
    let destination = fabricate_candidate_snapshot(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    // The host-wide turnover oneshot itself: agentctl naming this
    // registry, and no kind refresh knows.
    world.fake.add_unit_file(
        "agentctl-scheduled-turnover.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --registry {} services turnover --from /mirror.git\n",
            world.registry.display()
        ),
    );
    let bridge_before = world.fake.service_text("bridge.service");
    let blocked = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(blocked.exit_code, 1, "{}", blocked.text);
    assert!(
        blocked
            .text
            .contains("--allow-uncovered agentctl-scheduled-turnover.service"),
        "{}",
        blocked.text
    );
    assert!(
        world.registry.join("team-pin.json").exists(),
        "ownership lands before the census can block"
    );
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    let team = team_dir(&world.root, &world.registry);
    assert!(!team.join("current").exists());

    // Named, the oneshot no longer blocks; a crashing snapshot does,
    // and current stays where it was while refresh rolls back.
    *world.fake.crashing.borrow_mut() = Some(destination.join(snapshot::AGENTCTL));
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Apply);
    options.allow_uncovered = vec!["agentctl-scheduled-turnover".to_owned()];
    let failed = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(failed.exit_code, 1, "{}", failed.text);
    assert_eq!(failed.document["converged"], false);
    assert!(!team.join("current").exists(), "{}", failed.text);
    assert!(Path::new(failed.document["deploy_record"].as_str().unwrap()).exists());
}

#[test]
fn a_dirty_gitlink_declares_nothing_and_turnover_honours_the_marker() {
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    let superproject = team_pin_superproject(&world._temporary.0, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    // A staged pin move is not a pin.
    team_git(
        &superproject,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{old},tools/agent-utils"),
        ],
    );
    let refused = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Declare,
        ),
    )
    .unwrap();
    assert_eq!(refused.exit_code, 1, "{}", refused.text);
    assert!(!world.registry.join("team-pin.json").exists());
    team_git(
        &superproject,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{new},tools/agent-utils"),
        ],
    );
    let declared = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout.clone(), TeamPinMode::Declare),
    )
    .unwrap();
    assert_eq!(declared.exit_code, 0, "{}", declared.text);
    assert!(
        !world.registry.join("turnover.pin").exists(),
        "watch repair stays on"
    );

    // Turnover still decides the unpinned team, and only that team.
    let other_registry = world._temporary.0.join("other/.agentctl");
    fs::create_dir_all(&other_registry).unwrap();
    world.fake.add_unit_file(
        "other-watch.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir /state/other-watch\nWorkingDirectory=/tmp\n",
            other_registry.display()
        ),
    );
    let report = turnover(&world.fake, &Tables, &turnover_options(&world, checkout)).unwrap();
    let rows = report.document["services"].as_array().unwrap();
    let by_unit = |unit: &str| rows.iter().find(|row| row["unit"] == unit).expect(unit);
    assert_eq!(
        by_unit("bridge.service")["decision"],
        "pinned",
        "{}",
        report.text
    );
    assert!(by_unit("bridge.service")["detail"]
        .as_str()
        .unwrap()
        .contains("team-pinned-agentctl"));
    assert_eq!(
        by_unit("bridge.service")["pin_path"],
        json!(world.registry.join("team-pin.json"))
    );
    assert_eq!(
        by_unit("other-watch.service")["decision"],
        "refresh",
        "{}",
        report.text
    );
}

#[test]
fn a_marker_written_after_planning_still_stops_turnover() {
    // The fresh per-unit check, not only planning: the fake writes
    // the marker on the first stop, as a team-pin apply declaring
    // ownership while a turnover waits on the watcher would.
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    fabricate_candidate_snapshot(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    let bridge_before = world.fake.service_text("bridge.service");
    *world.fake.pin_to_write.borrow_mut() = Some((
        world.registry.join("team-pin.json"),
        json!({
            "schema": "agentctl-team-pin/v1",
            "superproject": "/harness",
            "submodule": "tools/agent-utils",
        })
        .to_string(),
    ));
    let mut options = turnover_options(&world, checkout);
    options.report_only = false;
    let report = turnover(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    let rows = report.document["services"].as_array().unwrap();
    let bridge = rows
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(bridge["decision"], "pinned", "{}", report.text);
    assert!(bridge["detail"]
        .as_str()
        .unwrap()
        .contains("team-pinned-agentctl"));
}

#[test]
fn prune_keeps_every_teams_current_and_previous() {
    let world = prune_world();
    let extra = write_test_snapshot(&world.root, "9999999999999999999999999999999999999999", 5);
    let team = world.root.join("teams/0123456789abcdef");
    fs::create_dir_all(&team).unwrap();
    std::os::unix::fs::symlink(&world.directories["stale"], team.join("current")).unwrap();
    std::os::unix::fs::symlink(&extra, team.join("previous")).unwrap();
    let report = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(world.directories["stale"].exists(), "{}", report.text);
    assert!(extra.exists(), "{}", report.text);
    assert!(report.text.contains("team link"), "{}", report.text);

    // A team directory that cannot be read as one blocks the run.
    fs::write(world.root.join("teams/not-a-team"), "x\n").unwrap();
    let blocked = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(blocked.exit_code, 1, "{}", blocked.text);
    assert!(world.directories["stale"].exists());
}

// Cold-review probes for #3109: convergence must name the boot
// restore, the running process, and a healthy team CLI, or fail.

fn pinned_world() -> (World, PathBuf, String, String, PathBuf, PathBuf) {
    let world = world();
    let (checkout, old, new) = turnover_checkout(&world._temporary.0);
    let superproject = team_pin_superproject(&world._temporary.0, &new);
    let destination = fabricate_candidate_snapshot(&world, &new);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    (world, checkout, old, new, superproject, destination)
}

fn set_unit_state(fake: &Fake, unit: &str, active: &str) {
    let mut units = fake.units.borrow_mut();
    let unit = units.get_mut(unit).unwrap();
    unit.active = active.into();
    if active != "active" {
        unit.pid = None;
    }
}

/// Leave a process carrying `home` as its plugin home, whatever
/// its definition now names: a drop-in edit plus a daemon-reload
/// without a restart (#3109).
fn drift_plugin_home(fake: &Fake, pid: u32, home: &str) {
    let mut environs = fake.environs.borrow_mut();
    let environment = environs.get_mut(&pid).unwrap();
    match environment
        .iter_mut()
        .find(|(name, _)| name == "AGENTCTL_HOME")
    {
        Some(entry) => entry.1 = home.to_owned(),
        None => environment.push(("AGENTCTL_HOME".to_owned(), home.to_owned())),
    }
}

/// Leave a readable process environment naming neither
/// `AGENTCTL_HOME` nor `HOME`, as a bridge started with a
/// scrubbed environment carries (#3109).
fn scrub_plugin_home(fake: &Fake, pid: u32) {
    fake.environs
        .borrow_mut()
        .get_mut(&pid)
        .unwrap()
        .retain(|(name, _)| name != "AGENTCTL_HOME" && name != "HOME");
}

/// A bridge state naming `helper`, with the keys a deploy must not
/// touch: arguments that name a channel, a deadline, and unknown
/// keys at every level a newer build might have added.
fn write_bridge_json(state: &Path, helper: &Path, arguments: &[String]) {
    fs::create_dir_all(state).unwrap();
    let document = json!({
        "version": 1,
        "newer_top_level": {"kept": true},
        "config": {
            "agent_name": "coordinator",
            "newer_config": [1, 2, 3],
            "outbound_command": {
                "executable": helper,
                "arguments": arguments,
                "environment": ["SLACK_TOKEN"],
                "timeout_millis": 25_000,
                "newer_command": "kept",
            },
        },
    });
    let path = state.join("bridge.json");
    fs::write(&path, serde_json::to_vec_pretty(&document).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
}

fn bridge_document(state: &Path) -> Value {
    serde_json::from_slice(&fs::read(state.join("bridge.json")).unwrap()).unwrap()
}

fn bridge_executable(state: &Path) -> String {
    bridge_document(state)["config"]["outbound_command"]["executable"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Replace the fixture bridge, whose state stands nowhere, with one
/// that has a real `bridge.json` (#3109).
fn add_pinned_bridge(world: &World, state: &Path, transient: bool) {
    world.fake.units.borrow_mut().remove("bridge.service");
    let registry = world.registry.display().to_string();
    if transient {
        world
            .fake
            .systemd_run(&transient_args(
                "bridge.service",
                "chat bridge for the team",
                &[
                    "Restart=on-failure",
                    &format!(
                        "Environment=\"AGENTCTL_HOME=/state/home-old\" \"HOME={}\"",
                        world._temporary.0.display()
                    ),
                ],
                &[
                    "/bin/sh",
                    "-c",
                    &format!(
                        "exec /state/bin/agentctl-old --registry {registry} chat run --bridge-state {} 2>>/state/logs/bridge.log",
                        state.display()
                    ),
                ],
            ))
            .unwrap();
    } else {
        world.fake.add_unit_file(
            "bridge.service",
            &format!(
                "[Service]\nEnvironment=\"AGENTCTL_HOME=/state/home-old\" \"HOME={}\"\nExecStart=/state/bin/agentctl-old --registry {registry} chat run --bridge-state {}\nRestart=on-failure\n",
                world._temporary.0.display(),
                state.display()
            ),
        );
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap()
}

fn other_marker(registry: &Path) -> Hook {
    let path = registry.join("team-pin.json");
    Box::new(move || {
        fs::write(
            &path,
            json!({"schema": "agentctl-team-pin/v1", "superproject": "/other-harness", "submodule": "tools/agent-utils"}).to_string(),
        )
        .unwrap();
    })
}

#[test]
fn the_installed_restore_teams_unit_blocks_and_turnover_holds_it() {
    let (world, checkout, _old, _new, superproject, _destination) = pinned_world();
    let base = world._temporary.0.clone();
    let other = base.join("other/.agentctl");
    fs::create_dir_all(&other).unwrap();
    let teams = base.join("teams.json");
    fs::write(
        &teams,
        json!({"schema": "agentctl-restore-teams/v1", "registries": [world.registry, other]})
            .to_string(),
    )
    .unwrap();
    // Exactly what install-units --teams-config renders: no
    // --registry anywhere, so discovery's default is the home
    // directory's .agentctl, kept in the scratch tree here.
    world.fake.add_unit_file(
        "agent-restore-teams.service",
        &format!(
            "[Unit]\nDescription=Restore every configured agentctl team after boot\n\n[Service]\nType=oneshot\nEnvironment=\"HOME={}\"\nExecStart=/state/bin/agentctl-old restore-teams --config {} --boot\n",
            base.display(),
            teams.display()
        ),
    );
    set_unit_state(&world.fake, "agent-restore-teams.service", "inactive");
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    assert!(
        status.document["uncovered"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["unit"] == "agent-restore-teams.service"
                && row["category"] == "cross-team"),
        "{}",
        status.text
    );
    assert!(
        status.text.contains("this team included"),
        "{}",
        status.text
    );
    let bridge_before = world.fake.service_text("bridge.service");
    let blocked = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(blocked.exit_code, 1, "{}", blocked.text);
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);

    // Turnover reads the listed team's marker, not the default
    // registry the unit is grouped under.
    let report = turnover(
        &world.fake,
        &Tables,
        &turnover_options(&world, checkout.clone()),
    )
    .unwrap();
    let row = report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "agent-restore-teams.service")
        .expect("restore row");
    assert_eq!(row["decision"], "pinned", "{}", report.text);
    assert_eq!(row["pin_path"], json!(world.registry.join("team-pin.json")));

    let mut options = team_pin_options(
        &world,
        superproject.clone(),
        checkout.clone(),
        TeamPinMode::Apply,
    );
    options.allow_uncovered = vec!["agent-restore-teams.service".to_owned()];
    let applied = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);

    // A teams file that cannot be proved blocks both commands by
    // name instead of reading as no teams.
    fs::write(&teams, "not json\n").unwrap();
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout.clone(), TeamPinMode::Status),
    )
    .unwrap();
    assert!(status.text.contains("cannot be proved"), "{}", status.text);
    assert_eq!(status.document["converged"], false);
    let report = turnover(&world.fake, &Tables, &turnover_options(&world, checkout)).unwrap();
    let row = report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "agent-restore-teams.service")
        .unwrap();
    assert_eq!(row["decision"], "unknown", "{}", report.text);
}

#[test]
fn a_stale_or_deleted_process_restarts_instead_of_reading_current() {
    let (world, checkout, old, new, superproject, destination) = pinned_world();
    world.fake.add_unit_file(
        "linked.service",
        &format!(
            "[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir {}\n",
            world.registry.display(),
            world._temporary.0.join("linked-watch").display()
        ),
    );
    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    // The crash gap: the link names the pin, the daemon is old.
    let pid = world.fake.pid("linked.service").unwrap();
    world
        .fake
        .exes
        .borrow_mut()
        .insert(pid, PathBuf::from("/state/bin/agentctl-old"));
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    let row = status.document["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "linked.service")
        .unwrap();
    assert_eq!(row["definition_commit"], new);
    assert_eq!(row["running_commit"], old);
    assert_eq!(row["on_pin"], false);
    // Turnover on its own would also see the old process, but the
    // marker holds this registry, so the pin apply restarts it.
    let restarted = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(restarted.exit_code, 0, "{}", restarted.text);
    assert_ne!(world.fake.pid("linked.service"), Some(pid));
    assert!(
        restarted.document["refresh"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["unit"] == "linked.service"
                && row["action"] == "refreshed"
                && row["stale_process"]["pid"] == pid),
        "{}",
        restarted.text
    );

    // A deleted inode at the pinned path is not the pin either.
    let pid = world.fake.pid("linked.service").unwrap();
    world.fake.exes.borrow_mut().insert(
        pid,
        PathBuf::from(format!(
            "{} (deleted)",
            destination.join(snapshot::AGENTCTL).display()
        )),
    );
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    let restarted = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(restarted.exit_code, 0, "{}", restarted.text);
    assert_ne!(world.fake.pid("linked.service"), Some(pid));
}

#[test]
fn a_reused_snapshot_is_proved_and_a_prune_in_the_gap_blocks() {
    // A lone manifest, a truncated binary, and a helper replaced
    // at the same size: none converges, and the last one is the
    // hash's work rather than the size's.
    for damage in ["missing", "truncated", "same-size"] {
        let (world, checkout, _old, _new, superproject, destination) = pinned_world();
        let binary = destination.join(snapshot::AGENTCTL);
        if damage == "missing" {
            fs::remove_file(&binary).unwrap();
        } else if damage == "same-size" {
            let helper = destination.join(snapshot::OUTBOUND);
            let len = usize::try_from(fs::metadata(&helper).unwrap().len()).unwrap();
            fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(&helper, "x".repeat(len)).unwrap();
        } else {
            fs::set_permissions(&binary, fs::Permissions::from_mode(0o700)).unwrap();
            fs::write(&binary, "x\n").unwrap();
        }
        let status = team_pin(
            &world.fake,
            &Tables,
            &team_pin_options(
                &world,
                superproject.clone(),
                checkout.clone(),
                TeamPinMode::Status,
            ),
        )
        .unwrap();
        assert_eq!(status.exit_code, 74, "{damage}: {}", status.text);
        assert!(
            status.text.contains("not healthy"),
            "{damage}: {}",
            status.text
        );
        assert_eq!(status.document["snapshot"]["proved"], false);
        let error = team_pin(
            &world.fake,
            &Tables,
            &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
        )
        .err()
        .unwrap();
        assert!(error.contains("not healthy"), "{damage}: {error}");
        assert!(!team_dir(&world.root, &world.registry)
            .join("current")
            .exists());
    }
    // Prune deletes the unreferenced snapshot between the build
    // and the refresh lock; the re-proof under the lock catches it.
    let (world, checkout, _old, _new, superproject, destination) = pinned_world();
    *world.fake.binary_commit_hook.borrow_mut() = Some((
        1,
        Box::new(move || {
            for dir in [
                destination.clone(),
                destination.join("bin"),
                destination.join("home"),
                destination.join("home/plugins"),
                destination.join("home/plugins/slack"),
            ] {
                let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
            }
            fs::remove_dir_all(&destination).unwrap();
        }),
    ));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("gone or not healthy after the build"),
        "{}",
        report.text
    );
    assert!(
        !world.registry.join("team-pin.json").exists(),
        "nothing was declared"
    );
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());
    assert!(Path::new(report.document["deploy_record"].as_str().unwrap()).exists());
}

#[test]
fn ownership_and_the_pin_are_reproved_under_the_lock() {
    // Declare: another run declares a different superproject first.
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    *world.fake.binary_commit_hook.borrow_mut() = Some((0, other_marker(&world.registry)));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Declare),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("another superproject"),
        "{}",
        report.text
    );
    assert_eq!(report.document["marker"]["written"], false);

    // Apply: the marker lands during the build.
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    let bridge_before = world.fake.service_text("bridge.service");
    *world.fake.binary_commit_hook.borrow_mut() = Some((1, other_marker(&world.registry)));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("another superproject"),
        "{}",
        report.text
    );
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());

    // Declare: the gitlink itself moves before the lock.
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let harness = superproject.clone();
    *world.fake.binary_commit_hook.borrow_mut() = Some((
        0,
        Box::new(move || {
            team_git(
                &harness,
                &[
                    "update-index",
                    "--cacheinfo",
                    &format!("160000,{old},tools/agent-utils"),
                ],
            );
            team_git(&harness, &["commit", "-q", "-m", "move pin"]);
        }),
    ));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Declare),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("pin moved or broke"),
        "{}",
        report.text
    );
    assert!(!world.registry.join("team-pin.json").exists());
}

#[test]
fn repository_config_and_replace_refs_do_not_rewrite_the_pin() {
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    // Dirty and untracked submodule content, hidden by both
    // ignore settings the review probed.
    fs::write(
        superproject.join(".gitmodules"),
        "[submodule \"tools/agent-utils\"]\n\tpath = tools/agent-utils\n\turl = ../checkout\n",
    )
    .unwrap();
    team_git(&superproject, &["add", ".gitmodules"]);
    team_git(&superproject, &["commit", "-q", "-m", "modules"]);
    fs::remove_dir(superproject.join("tools/agent-utils")).unwrap();
    team_git(
        &world._temporary.0,
        &[
            "clone",
            "-q",
            checkout.to_str().unwrap(),
            superproject.join("tools/agent-utils").to_str().unwrap(),
        ],
    );
    fs::write(
        superproject.join("tools/agent-utils/rs/agentctl/code.rs"),
        "dirty\n",
    )
    .unwrap();
    fs::write(superproject.join("tools/agent-utils/untracked.txt"), "x\n").unwrap();
    team_git(
        &superproject,
        &["config", "submodule.tools/agent-utils.ignore", "all"],
    );
    team_git(&superproject, &["config", "diff.ignoreSubmodules", "all"]);
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert!(
        !status.document["pin_problems"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{}",
        status.text
    );
    let refused = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Declare,
        ),
    )
    .unwrap();
    assert_eq!(refused.exit_code, 1, "{}", refused.text);

    // A replace ref on the superproject head names another gitlink.
    let (world, checkout, old, new, superproject, _d) = pinned_world();
    let branch = team_git(&superproject, &["rev-parse", "--abbrev-ref", "HEAD"]);
    team_git(&superproject, &["checkout", "-q", "-b", "other"]);
    team_git(
        &superproject,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{old},tools/agent-utils"),
        ],
    );
    team_git(&superproject, &["commit", "-q", "-m", "other pin"]);
    let other = team_git(&superproject, &["rev-parse", "HEAD"]);
    team_git(&superproject, &["checkout", "-q", &branch]);
    team_git(&superproject, &["replace", "HEAD", &other]);
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Status),
    )
    .unwrap();
    assert_eq!(status.document["pinned_commit"], new, "{}", status.text);
}

#[test]
fn team_links_block_before_units_move_and_a_late_failure_keeps_its_record() {
    // A current directory holding a manifest, a previous file,
    // and an unwritable team directory all block in the census.
    let (world, checkout, _old, _new, superproject, destination) = pinned_world();
    let team = team_dir(&world.root, &world.registry);
    fs::create_dir_all(team.join("current")).unwrap();
    fs::copy(
        destination.join("snapshot.json"),
        team.join("current/snapshot.json"),
    )
    .unwrap();
    fs::write(team.join("previous"), "x\n").unwrap();
    let bridge_before = world.fake.service_text("bridge.service");
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("current") && report.text.contains("not a symbolic link"),
        "{}",
        report.text
    );
    assert!(report.text.contains("previous"), "{}", report.text);
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);
    fs::remove_dir_all(team.join("current")).unwrap();
    fs::remove_file(team.join("previous")).unwrap();
    fs::set_permissions(&team, fs::Permissions::from_mode(0o500)).unwrap();
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    fs::set_permissions(&team, fs::Permissions::from_mode(0o700)).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(report.text.contains("not writable"), "{}", report.text);
    assert_eq!(world.fake.service_text("bridge.service"), bridge_before);

    // The same damage landing mid-refresh still keeps the report
    // and the deploy record naming what moved.
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    let team = team_dir(&world.root, &world.registry);
    let current = team.join("current");
    *world.fake.stop_hook.borrow_mut() = Some(Box::new(move || {
        fs::create_dir_all(&current).unwrap();
    }));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(report.document["converged"], false);
    assert!(
        report.document["refresh"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["action"] == "refreshed"),
        "{}",
        report.text
    );
    assert!(Path::new(report.document["deploy_record"].as_str().unwrap()).exists());
    assert!(
        report.text.contains("not a symbolic link"),
        "{}",
        report.text
    );
}

#[test]
fn host_lines_cover_asserts_unknowns_and_unreadable_units() {
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    let registry = world.registry.display().to_string();
    world.fake.add_unit_file("restore-assert.service", &format!("[Unit]\nAssertHost=host-two*\n\n[Service]\nType=oneshot\nExecStart=/state/bin/agentctl-old --registry {registry} restore\n"));
    set_unit_state(&world.fake, "restore-assert.service", "inactive");
    world.fake.add_unit_file("turnover-other.service", &format!("[Unit]\nConditionHost=host-two*\n\n[Service]\nType=oneshot\nExecStart=/state/bin/agentctl-old --registry {registry} services turnover --from /mirror.git\n"));
    set_unit_state(&world.fake, "turnover-other.service", "inactive");
    world.fake.add_unit_file("broken-other.service", &format!("[Unit]\nConditionHost=host-two*\n\n[Service]\nExecStart=/bin/sh -c \"exec /state/bin/agentctl-old --registry {registry} watch-agents; echo more\"\n"));
    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    for unit in [
        "restore-assert.service",
        "turnover-other.service",
        "broken-other.service",
    ] {
        assert!(
            applied.document["other_host_units"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["unit"] == unit),
            "{unit}: {}",
            applied.text
        );
    }
    // An unjudgeable unknown cannot be allowed away.
    world.fake.add_unit_file("turnover-machine.service", &format!("[Unit]\nConditionHost=01234567-89ab-cdef-0123-456789abcdef\n\n[Service]\nType=oneshot\nExecStart=/state/bin/agentctl-old --registry {registry} services turnover --from /mirror.git\n"));
    set_unit_state(&world.fake, "turnover-machine.service", "inactive");
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Apply);
    options.allow_uncovered = vec!["turnover-machine.service".to_owned()];
    let report = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(report.text.contains("machine ID"), "{}", report.text);
}

#[test]
fn inactive_unreadable_and_outbound_drift_block_by_name() {
    let (world, checkout, _old, _new, superproject, destination) = pinned_world();
    let registry = world.registry.display().to_string();
    world.fake.add_unit_file("idle-watch.service", &format!("[Service]\nExecStart=/state/bin/agentctl-old --registry {registry} watch-agents --state-dir /state/idle\n"));
    set_unit_state(&world.fake, "idle-watch.service", "inactive");
    world.fake.add_unit_file("broken.service", &format!("[Service]\nExecStart=/bin/sh -c \"exec /state/bin/agentctl-old --registry {registry} watch-agents; echo more\"\n"));
    let state = world._temporary.0.join("bridge-two");
    fs::create_dir_all(&state).unwrap();
    fs::write(state.join("bridge.json"), json!({"config": {"outbound_command": {"executable": "/elsewhere/agentctl-slack-outbound"}}}).to_string()).unwrap();
    world.fake.add_unit_file("bridge-two.service", &format!("[Service]\nEnvironment=\"AGENTCTL_HOME=/state/home-old\" \"HOME={}\"\nExecStart=/state/bin/agentctl-old --registry {registry} chat run --bridge-state {}\n", world._temporary.0.display(), state.display()));
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    for category in ["inactive", "unreadable", "outbound-drift"] {
        assert!(
            status.document["uncovered"]
                .as_array()
                .unwrap()
                .iter()
                .any(|row| row["category"] == category),
            "{category}: {}",
            status.text
        );
    }
    let blocked = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(blocked.exit_code, 1, "{}", blocked.text);
    // #3109: a helper the snapshots do not own is never rewritten,
    // and the hint names the pinned snapshot's canonical file. It
    // used to name the team's current link, which the bridge
    // runtime refuses at startup.
    assert!(
        status.text.contains(
            &canonical(&destination.join(snapshot::OUTBOUND))
                .display()
                .to_string()
        ),
        "{}",
        status.text
    );
    assert!(
        !status.text.contains("current/bin/agentctl-slack-outbound"),
        "{}",
        status.text
    );
    assert_eq!(
        bridge_executable(&state),
        "/elsewhere/agentctl-slack-outbound"
    );
    // An unreadable bridge.json is drift, not no helper.
    fs::write(state.join("bridge.json"), "not json\n").unwrap();
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Status),
    )
    .unwrap();
    assert!(
        status.text.contains("outbound helper cannot be proved"),
        "{}",
        status.text
    );
}

#[test]
fn a_pin_moves_the_outbound_helper_with_the_bridge() {
    // #3109: the census and the guide used to point bridge.json at
    // the team's current link once, on the theory that later pins
    // would carry it. The bridge runtime seals its helper at
    // startup and refuses a path with a symlink in it, and current
    // flips after the bridge restarts anyway, so that bridge read
    // converged and could not restart. The helper is the pinned
    // snapshot's canonical file, and the deploy moves it.
    let (world, checkout, old, _new, superproject, destination) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    let arguments = vec![
        "--channel=C0TESTONLY".to_owned(),
        format!("--warm-socket={}", state.join("warm.sock").display()),
    ];
    write_bridge_json(
        &state,
        &canonical(&old_destination.join(snapshot::OUTBOUND)),
        &arguments,
    );
    add_pinned_bridge(&world, &state, false);
    let pinned = canonical(&destination.join(snapshot::OUTBOUND));

    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    assert_eq!(status.document["outbound_drift"], json!(["bridge.service"]));
    assert!(
        !status.document["uncovered"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["category"] == "outbound-drift"),
        "snapshot-owned drift is the apply's work, not the operator's: {}",
        status.text
    );
    assert!(status.text.contains("warm worker"), "{}", status.text);
    assert!(
        !status.text.contains("C0TESTONLY") && !status.document.to_string().contains("C0TESTONLY"),
        "helper arguments name channels and stay out of reports"
    );

    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    assert_eq!(bridge_executable(&state), pinned.display().to_string());
    let document = bridge_document(&state);
    assert_eq!(document["newer_top_level"]["kept"], true);
    assert_eq!(document["config"]["newer_config"], json!([1, 2, 3]));
    assert_eq!(
        document["config"]["outbound_command"]["arguments"],
        json!(arguments)
    );
    assert_eq!(
        document["config"]["outbound_command"]["newer_command"],
        "kept"
    );
    assert_eq!(
        document["config"]["outbound_command"]["timeout_millis"],
        25_000
    );
    let row = applied.document["refresh"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap()
        .clone();
    assert_eq!(row["action"], "refreshed", "{row}");
    assert_eq!(row["outbound_helper"]["new"], json!(pinned));
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 0, "{}", status.text);

    // The defect itself: bridge.json names the current link, which
    // resolves to exactly the pinned helper. Same file, wrong
    // spelling, and the runtime refuses it, so the census must not
    // call it converged. A scrubbed plugin home rides along,
    // because the helper move is a restart already due.
    let team = team_dir(&world.root, &world.registry);
    let before_pid = world.fake.pid("bridge.service").unwrap();
    scrub_plugin_home(&world.fake, before_pid);
    write_bridge_json(
        &state,
        &team.join("current").join(snapshot::OUTBOUND),
        &arguments,
    );
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    assert_eq!(status.document["converged"], false);
    let row = status.document["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(row["outbound_on_pin"], false, "{row}");
    assert_eq!(row["outbound_managed_drift"], true, "{row}");
    assert_eq!(row["outbound_target"], json!(pinned), "{row}");

    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    assert_eq!(bridge_executable(&state), pinned.display().to_string());
    assert_ne!(
        world.fake.pid("bridge.service"),
        Some(before_pid),
        "a helper-only move restarts the bridge that sealed the old one"
    );
    // The run kept the exact bytes and a rollback document naming a
    // file a bridge can start from, not the link it found.
    let run = PathBuf::from(
        applied.document["refresh"]["run_directory"]
            .as_str()
            .unwrap(),
    );
    assert!(
        fs::read_to_string(run.join("bridge.service.bridge.json.before"))
            .unwrap()
            .contains("current/bin/agentctl-slack-outbound")
    );
    let rollback: Value =
        serde_json::from_slice(&fs::read(run.join("bridge.service.bridge.json.rollback")).unwrap())
            .unwrap();
    assert_eq!(
        rollback["config"]["outbound_command"]["executable"],
        json!(pinned)
    );
    assert!(fs::read_to_string(run.join("ROLLBACK.sh"))
        .unwrap()
        .contains("bridge.service.bridge.json.rollback"));

    // A committed revert is a deploy in the other direction, helper
    // included: this is what lets a timer carry the helper at all.
    team_git(
        &superproject,
        &[
            "update-index",
            "--cacheinfo",
            &format!("160000,{old},tools/agent-utils"),
        ],
    );
    team_git(&superproject, &["commit", "-q", "-m", "revert pin"]);
    let reverted = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(reverted.exit_code, 0, "{}", reverted.text);
    assert_eq!(
        bridge_executable(&state),
        canonical(&old_destination.join(snapshot::OUTBOUND))
            .display()
            .to_string()
    );
    assert_eq!(
        fs::read_link(team.join("current")).unwrap(),
        old_destination
    );
    assert_eq!(fs::read_link(team.join("previous")).unwrap(), destination);
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Status),
    )
    .unwrap();
    assert_eq!(status.exit_code, 0, "{}", status.text);
}

#[test]
fn a_failed_bridge_rolls_its_helper_back_to_a_real_file() {
    // #3109, the transient path: the bridge stands on the current
    // link the old census recommended, and the pinned binary
    // crashes. Rolling bridge.json back to the spelling the run
    // found would leave a bridge that cannot start, so the rollback
    // names the real file that link resolved to at the census.
    let (world, checkout, old, _new, superproject, destination) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    world.fake.units.borrow_mut().remove("watch.service");
    let team = team_dir(&world.root, &world.registry);
    fs::create_dir_all(&team).unwrap();
    std::os::unix::fs::symlink(&old_destination, team.join("current")).unwrap();
    let state = world._temporary.0.join("bridge-state");
    write_bridge_json(&state, &team.join("current").join(snapshot::OUTBOUND), &[]);
    add_pinned_bridge(&world, &state, true);
    *world.fake.crashing.borrow_mut() = Some(destination.join(snapshot::AGENTCTL));

    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    let row = report.document["refresh"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(row["action"], "rolled-back", "{row}");
    assert_eq!(
        bridge_executable(&state),
        canonical(&old_destination.join(snapshot::OUTBOUND))
            .display()
            .to_string()
    );
    assert_eq!(
        fs::read_link(team.join("current")).unwrap(),
        old_destination
    );
    assert!(
        world.fake.pid("bridge.service").is_some(),
        "the old bridge runs again"
    );
    let run = PathBuf::from(
        report.document["refresh"]["run_directory"]
            .as_str()
            .unwrap(),
    );
    let script = fs::read_to_string(run.join("ROLLBACK.sh")).unwrap();
    assert!(
        script.find("bridge.json.rollback").unwrap() < script.rfind("systemd-run").unwrap(),
        "the emergency path restores the helper before it starts the bridge: {script}"
    );

    // A root reached through a symlink still yields the canonical
    // spelling, because that is the only one the runtime accepts.
    let linked_root = world._temporary.0.join("root-link");
    std::os::unix::fs::symlink(&world.root, &linked_root).unwrap();
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Status);
    options.root = linked_root;
    let status = team_pin(&world.fake, &Tables, &options).unwrap();
    let row = status.document["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(
        row["outbound_target"],
        json!(canonical(&destination.join(snapshot::OUTBOUND))),
        "{row}"
    );
}

#[test]
fn a_pin_carries_the_helper_through_a_linked_bridge_state() {
    // #3158: `chat migrate-state` leaves a link at a bridge's old
    // path, and its unit may keep naming that path, because the
    // bridge's own command line follows a link this user owns.
    // Discovery kept the unit's spelling, so the helper write
    // renamed `bridge.json` into place and then failed with
    // `Not a directory` when the durable writer opened the link
    // itself without following it to sync it. The deploy rolled
    // the bridge back for a state the bridge opens perfectly well.
    let (world, checkout, old, _new, superproject, destination) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("registry/bridges/coordinator");
    write_bridge_json(
        &state,
        &canonical(&old_destination.join(snapshot::OUTBOUND)),
        &[],
    );
    let linked = world._temporary.0.join("bridge");
    std::os::unix::fs::symlink(&state, &linked).unwrap();
    add_pinned_bridge(&world, &linked, false);
    let pinned = canonical(&destination.join(snapshot::OUTBOUND));

    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    assert_eq!(bridge_executable(&state), pinned.display().to_string());
    assert!(
        fs::symlink_metadata(&linked)
            .unwrap()
            .file_type()
            .is_symlink(),
        "the operator's link stands; the deploy didn't rewrite the unit around it"
    );
    assert!(
        world
            .fake
            .service_text("bridge.service")
            .contains(&linked.display().to_string()),
        "the unit still names the old path: {}",
        world.fake.service_text("bridge.service")
    );
    let row = applied.document["refresh"]["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(row["action"], "refreshed", "{row}");
    assert_eq!(
        row["outbound_helper"]["bridge_state"],
        json!(canonical(&state)),
        "every service read and write names the real directory: {row}"
    );
    let run = PathBuf::from(
        applied.document["refresh"]["run_directory"]
            .as_str()
            .unwrap(),
    );
    let script = fs::read_to_string(run.join("ROLLBACK.sh")).unwrap();
    assert!(
        script.contains("cp --remove-destination")
            && script.contains(&canonical(&state).join("bridge.json").display().to_string()),
        "the emergency path replaces the leaf in the real state: {script}"
    );
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Status),
    )
    .unwrap();
    assert_eq!(status.exit_code, 0, "{}", status.text);

    // The directory link is the bridge's own contract; a linked
    // `bridge.json` isn't. The runtime opens that leaf without
    // following links, so a census that read through one would
    // judge and back up a document outside the proved state.
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    let outside = world._temporary.0.join("outside");
    write_bridge_json(
        &outside,
        &canonical(&old_destination.join(snapshot::OUTBOUND)),
        &[],
    );
    fs::create_dir_all(&state).unwrap();
    std::os::unix::fs::symlink(outside.join("bridge.json"), state.join("bridge.json")).unwrap();
    let outside_before = fs::read(outside.join("bridge.json")).unwrap();
    add_pinned_bridge(&world, &state, false);
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("not a regular file"),
        "{}",
        report.text
    );
    assert_eq!(
        fs::read(outside.join("bridge.json")).unwrap(),
        outside_before
    );
    assert!(fs::symlink_metadata(state.join("bridge.json"))
        .unwrap()
        .file_type()
        .is_symlink());

    // A leaf swapped for a link after the census doesn't escape
    // either: the write path reads `bridge.json` again under the
    // state lock without following links, so the bridge stops
    // untouched and the outside document keeps its bytes.
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    let old_helper = canonical(&old_destination.join(snapshot::OUTBOUND));
    write_bridge_json(&state, &old_helper, &[]);
    let outside = world._temporary.0.join("outside");
    write_bridge_json(&outside, &old_helper, &[]);
    let outside_before = fs::read(outside.join("bridge.json")).unwrap();
    add_pinned_bridge(&world, &state, false);
    let bridge_pid = world.fake.pid("bridge.service");
    let swapped = state.clone();
    let target = outside.join("bridge.json");
    *world.fake.stop_hook.borrow_mut() = Some(Box::new(move || {
        fs::remove_file(swapped.join("bridge.json")).unwrap();
        std::os::unix::fs::symlink(&target, swapped.join("bridge.json")).unwrap();
    }));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(
        fs::read(outside.join("bridge.json")).unwrap(),
        outside_before
    );
    assert_eq!(world.fake.pid("bridge.service"), bridge_pid);
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());

    // The link is resolved before the digest-authority check,
    // not only before the write. The live bridge held neither
    // record directory, so its run reached the write; a migrated
    // bridge holding gap-retry records would have blocked in the
    // census instead, because the runtime refuses a linked root
    // outright. This fixture's state is incomplete inside, and
    // the blocker has to say so: reaching the missing request
    // directory proves the inspection ran in the real state.
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("registry/bridges/coordinator");
    let old_helper = canonical(&old_destination.join(snapshot::OUTBOUND));
    write_bridge_json(&state, &old_helper, &[]);
    fs::set_permissions(&state, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(state.join("gap-retries")).unwrap();
    let linked = world._temporary.0.join("bridge");
    std::os::unix::fs::symlink(&state, &linked).unwrap();
    add_pinned_bridge(&world, &linked, false);
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("pinned by digest cannot be proved")
            && report.text.contains("chat request directory"),
        "{}",
        report.text
    );
    assert!(
        !report.text.contains("unsafe chat state directory"),
        "the census judged the link itself: {}",
        report.text
    );
    assert_eq!(bridge_executable(&state), old_helper.display().to_string());
}

#[test]
fn a_helper_move_waits_for_its_bridge_and_its_census() {
    // A needs-reload skip leaves bridge.json exactly as it stood:
    // the helper rides the unit's transaction, so nothing writes a
    // helper for a restart that never happens (#3109).
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    let old_helper = canonical(&old_destination.join(snapshot::OUTBOUND));
    write_bridge_json(&state, &old_helper, &[]);
    add_pinned_bridge(&world, &state, false);
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Apply);
    options.allow_reload = false;
    let report = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("needs-daemon-reload"),
        "{}",
        report.text
    );
    assert_eq!(bridge_executable(&state), old_helper.display().to_string());
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());

    // An edit between the census and the bridge's turn stops the
    // bridge untouched. The census is the only proof of what this
    // deploy owns, and a newer helper is somebody else's decision.
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    write_bridge_json(
        &state,
        &canonical(&old_destination.join(snapshot::OUTBOUND)),
        &[],
    );
    add_pinned_bridge(&world, &state, false);
    let bridge_pid = world.fake.pid("bridge.service");
    let edited = state.clone();
    *world.fake.stop_hook.borrow_mut() = Some(Box::new(move || {
        write_bridge_json(
            &edited,
            Path::new("/elsewhere/agentctl-slack-outbound"),
            &[],
        );
    }));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(report.text.contains("left alone"), "{}", report.text);
    assert_eq!(
        bridge_executable(&state),
        "/elsewhere/agentctl-slack-outbound"
    );
    assert_eq!(world.fake.pid("bridge.service"), bridge_pid);
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());

    // A pinned helper the runtime would refuse blocks before any
    // unit moves, and no --allow-uncovered accepts it.
    let (world, checkout, old, _new, superproject, destination) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    let old_helper = canonical(&old_destination.join(snapshot::OUTBOUND));
    write_bridge_json(&state, &old_helper, &[]);
    add_pinned_bridge(&world, &state, false);
    fs::set_permissions(
        destination.join(snapshot::OUTBOUND),
        fs::Permissions::from_mode(0o520),
    )
    .unwrap();
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Apply);
    options.allow_uncovered = vec!["bridge.service".to_owned()];
    let report = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("group or world writable"),
        "{}",
        report.text
    );
    assert_eq!(bridge_executable(&state), old_helper.display().to_string());

    // Standing authority pins bridge.json by digest, so a state
    // holding gap-retry records this census cannot judge blocks
    // the move instead of rewriting on a guess. The runtime's own
    // test proves which records count.
    let (world, checkout, old, _new, superproject, _d) = pinned_world();
    let old_destination = fabricate_candidate_snapshot(&world, &old);
    let state = world._temporary.0.join("bridge-state");
    let old_helper = canonical(&old_destination.join(snapshot::OUTBOUND));
    write_bridge_json(&state, &old_helper, &[]);
    fs::create_dir(state.join("gap-retries")).unwrap();
    add_pinned_bridge(&world, &state, false);
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(report.text.contains("pinned by digest"), "{}", report.text);
    assert_eq!(bridge_executable(&state), old_helper.display().to_string());
}

#[test]
fn prune_keeps_the_snapshot_a_bridge_helper_names() {
    // #3109: the helper is a real snapshot path, so prune has to
    // read bridge.json. The bridge's binary stands outside the
    // snapshots and the bridge is the only evidence for this one.
    let world = prune_world();
    let base = world._temporary.0.clone();
    let registry = base.join("team/.agentctl");
    let state = base.join("bridge-state");
    write_bridge_json(
        &state,
        &world.directories["stale"].join(snapshot::OUTBOUND),
        &[],
    );
    world.fake.add_unit_file(
        "bridge.service",
        &format!(
            "[Service]\nEnvironment=\"HOME={}\"\nExecStart=/state/bin/agentctl-old --registry {} chat run --bridge-state {}\n",
            base.display(),
            registry.display(),
            state.display()
        ),
    );
    let report = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert!(world.directories["stale"].exists(), "{}", report.text);
    assert!(
        report.text.contains("outbound helper of bridge.service"),
        "{}",
        report.text
    );

    // An unreadable bridge.json blocks the run instead of deleting
    // on evidence nobody read.
    fs::write(state.join("bridge.json"), "not json\n").unwrap();
    let blocked = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(blocked.exit_code, 1, "{}", blocked.text);
    assert!(world.directories["stale"].exists());
}

#[test]
fn a_needs_reload_or_busy_headless_skip_holds_current() {
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    world.fake.add_unit_file("linked.service", &format!("[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir {}\n", world.registry.display(), world._temporary.0.join("linked-watch").display()));
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Apply);
    options.allow_reload = false;
    let report = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("needs-daemon-reload"),
        "{}",
        report.text
    );
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());
    assert!(Path::new(report.document["deploy_record"].as_str().unwrap()).exists());

    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    world
        .fake
        .systemd_run(&transient_args(
            "headless.service",
            "headless wrapper",
            &[&format!(
                "WorkingDirectory={}",
                world._temporary.0.join("team").display()
            )],
            &[
                "/state/bin/agentctl-old",
                "--registry",
                &world.registry.to_string_lossy(),
                "run-headless",
                "coordinator",
            ],
        ))
        .unwrap();
    world.fake.headless_busy.set(true);
    let mut options = team_pin_options(&world, superproject, checkout, TeamPinMode::Apply);
    options.headless_wait = Duration::ZERO;
    let report = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(report.text.contains("still in a turn"), "{}", report.text);
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());
    assert!(
        report.document["refresh"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["unit"] == "bridge.service" && row["action"] == "refreshed"),
        "what moved is named: {}",
        report.text
    );
}

#[test]
fn status_leaves_the_whole_tree_untouched_and_direct_refresh_refuses() {
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    fn inventory(path: &Path, out: &mut Vec<(PathBuf, bool, Vec<u8>, SystemTime)>) {
        let mut entries: Vec<_> = fs::read_dir(path)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        entries.sort();
        for entry in entries {
            let metadata = fs::symlink_metadata(&entry).unwrap();
            if metadata.file_type().is_symlink() {
                out.push((
                    entry.clone(),
                    true,
                    fs::read_link(&entry)
                        .unwrap()
                        .to_string_lossy()
                        .into_owned()
                        .into_bytes(),
                    metadata.modified().unwrap(),
                ));
            } else if metadata.is_dir() {
                out.push((
                    entry.clone(),
                    false,
                    Vec::new(),
                    metadata.modified().unwrap(),
                ));
                inventory(&entry, out);
            } else {
                out.push((
                    entry.clone(),
                    false,
                    fs::read(&entry).unwrap(),
                    metadata.modified().unwrap(),
                ));
            }
        }
    }
    let mut before = Vec::new();
    inventory(&world._temporary.0, &mut before);
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    let mut after = Vec::new();
    inventory(&world._temporary.0, &mut after);
    assert_eq!(before, after, "status wrote something of its own");

    let declared = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Declare),
    )
    .unwrap();
    assert_eq!(declared.exit_code, 0, "{}", declared.text);
    let error = super::refresh(
        &world.fake,
        &Tables,
        &world.registry,
        &world.root,
        &options(&world),
    )
    .err()
    .unwrap();
    assert!(error.contains("services team-pin --apply"), "{error}");
}

#[test]
fn a_unit_installed_mid_apply_holds_the_flip_by_name() {
    let (world, checkout, _old, _new, superproject, _d) = pinned_world();
    *world.fake.unit_on_stop.borrow_mut() = Some((
        "late-watch.service".to_owned(),
        format!("[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir {}\n", world.registry.display(), world._temporary.0.join("late-watch").display()),
        true,
    ));
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(
        report.text.contains("late-watch.service") && report.text.contains("during the apply"),
        "{}",
        report.text
    );
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());
    assert!(report.document["final_census"].is_object());
    assert!(Path::new(report.document["deploy_record"].as_str().unwrap()).exists());
}

#[test]
fn prune_blocks_on_team_state_it_cannot_read() {
    // A malformed marker beside a unit that maps to no snapshot.
    let world = prune_world();
    let other = world._temporary.0.join("other/.agentctl");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("team-pin.json"), "not json\n").unwrap();
    world.fake.add_unit_file("other-watch.service", &format!("[Service]\nExecStart=/state/bin/agentctl-old --registry {} watch-agents --state-dir /state/other\n", other.display()));
    let report = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert!(world.directories["stale"].exists());

    // Dangling and non-snapshot team links.
    for kind in ["dangling", "directory"] {
        let world = prune_world();
        let team = world.root.join("teams/0123456789abcdef");
        fs::create_dir_all(&team).unwrap();
        if kind == "dangling" {
            std::os::unix::fs::symlink(world.root.join("snapshots/gone"), team.join("current"))
                .unwrap();
        } else {
            fs::create_dir_all(world._temporary.0.join("elsewhere")).unwrap();
            std::os::unix::fs::symlink(world._temporary.0.join("elsewhere"), team.join("current"))
                .unwrap();
        }
        let report = prune(&world.fake, &Tables, &prune_options(&world, true)).unwrap();
        assert_eq!(report.exit_code, 1, "{kind}: {}", report.text);
        assert!(world.directories["stale"].exists(), "{kind}");
    }
}

#[test]
fn a_bare_mirror_builds_the_pin_end_to_end_under_a_replace_ref() {
    let world = world();
    let base = world._temporary.0.clone();
    let source = base.join("source");
    fs::create_dir_all(source.join("rs/agentctl")).unwrap();
    fs::create_dir_all(source.join("rs/chat-subscription-slack")).unwrap();
    team_git(&source, &["init", "--quiet"]);
    fs::write(source.join("rs/Cargo.toml"), "[workspace]\n").unwrap();
    fs::write(source.join("rs/agentctl/code.rs"), "old\n").unwrap();
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../chat-subscription-slack/manifest.json"),
        source.join("rs/chat-subscription-slack/manifest.json"),
    )
    .unwrap();
    team_git(&source, &["add", "-A"]);
    team_git(&source, &["commit", "-q", "-m", "one"]);
    let old = team_git(&source, &["rev-parse", "HEAD"]);
    fs::write(source.join("rs/agentctl/code.rs"), "new\n").unwrap();
    team_git(&source, &["commit", "-q", "-am", "two"]);
    let new = team_git(&source, &["rev-parse", "HEAD"]);
    // A replacement tree with no manifest: an archive that honoured
    // the replace ref could not build a snapshot at all.
    let branch = team_git(&source, &["rev-parse", "--abbrev-ref", "HEAD"]);
    team_git(&source, &["checkout", "-q", "-b", "other"]);
    team_git(
        &source,
        &["rm", "-q", "rs/chat-subscription-slack/manifest.json"],
    );
    team_git(&source, &["commit", "-q", "-am", "no manifest"]);
    let other = team_git(&source, &["rev-parse", "HEAD"]);
    team_git(&source, &["checkout", "-q", &branch]);
    let mirror = base.join("mirror.git");
    team_git(
        &base,
        &[
            "clone",
            "-q",
            "--bare",
            source.to_str().unwrap(),
            mirror.to_str().unwrap(),
        ],
    );
    team_git(&mirror, &["replace", &new, &other]);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    let superproject = team_pin_superproject(&base, &new);
    let destination = world.root.join("snapshots").join(&new[..12]);
    // A lone manifest stands where the snapshot goes; the build
    // must replace it soundly rather than reuse it.
    fs::create_dir_all(&destination).unwrap();
    fs::write(
        destination.join("snapshot.json"),
        json!({"schema": snapshot::SNAPSHOT_SCHEMA, "commit": new, "built_at": 1, "files": {}})
            .to_string(),
    )
    .unwrap();
    world
        .fake
        .commits
        .borrow_mut()
        .insert(destination.join(snapshot::AGENTCTL), new.clone());
    let cargo = base.join("fake-cargo");
    fs::write(&cargo, "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'cargo 1.0'; exit 0; fi\ngrep -q '^new$' agentctl/code.rs || exit 9\ntest -f chat-subscription-slack/manifest.json || exit 10\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"--target-dir\" ]; then shift; target=\"$1\"; fi; shift; done\nmkdir -p \"$target/release\"\nfor b in agentctl agentctl-slack-outbound agentctl-slack-plugin; do printf '#!/bin/sh\\necho %s\\n' \"$b\" > \"$target/release/$b\"; chmod +x \"$target/release/$b\"; done\n").unwrap();
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o700)).unwrap();
    let mut options = team_pin_options(&world, superproject, mirror, TeamPinMode::Apply);
    options.cargo = Some(cargo);
    let report = team_pin(&world.fake, &Tables, &options).unwrap();
    assert_eq!(report.exit_code, 0, "{}", report.text);
    assert_eq!(report.document["snapshot"]["built"], true);
    assert_eq!(
        fs::read_link(team_dir(&world.root, &world.registry).join("current")).unwrap(),
        destination
    );
    assert!(destination.join(snapshot::AGENTCTL).is_file());
}

#[test]
fn turnover_judges_an_active_daemon_by_its_process() {
    let (world, checkout, old, _new, _superproject, destination) = pinned_world();
    world.fake.add_unit_file(
        "linked.service",
        &format!(
            "[Service]\nExecStart={} --registry {} watch-agents --state-dir {}\n",
            destination.join(snapshot::AGENTCTL).display(),
            world.registry.display(),
            world._temporary.0.join("linked-watch").display()
        ),
    );
    let pid = world.fake.pid("linked.service").unwrap();
    world
        .fake
        .exes
        .borrow_mut()
        .insert(pid, PathBuf::from("/state/bin/agentctl-old"));
    let report = turnover(&world.fake, &Tables, &turnover_options(&world, checkout)).unwrap();
    let row = report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "linked.service")
        .unwrap();
    assert_eq!(row["running_commit"], old, "{}", report.text);
    assert_eq!(row["decision"], "refresh", "{}", report.text);
}

#[test]
fn a_bridge_plugin_home_stale_behind_a_current_definition_restarts() {
    let (world, checkout, _old, new, superproject, destination) = pinned_world();
    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    // The definition and the executable name the pin; only the
    // process still carries the old plugin home.
    let pid = world.fake.pid("bridge.service").unwrap();
    drift_plugin_home(&world.fake, pid, "/state/home-old");
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    assert_eq!(status.document["converged"], false);
    let row = status.document["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(row["definition_on_pin"], true, "{}", status.text);
    assert_eq!(row["running_commit"], new);
    assert_eq!(row["running_plugin_home"], "/state/home-old");
    assert_eq!(row["plugin_home_matches"], false);
    assert_eq!(row["process_on_pin"], false);
    assert_eq!(row["on_pin"], false);

    // The apply restarts that process through refresh's gates,
    // health-checking the old bridge as itself first.
    let restarted = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(restarted.exit_code, 0, "{}", restarted.text);
    assert_ne!(world.fake.pid("bridge.service"), Some(pid));
    assert!(
        restarted.document["refresh"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["unit"] == "bridge.service"
                && row["action"] == "refreshed"
                && row["stale_process"]["pid"] == pid
                && row["stale_process"]["plugin_home"] == "/state/home-old"),
        "{}",
        restarted.text
    );
    let pid = world.fake.pid("bridge.service").unwrap();
    assert!(
        world.fake.environs.borrow()[&pid]
            .iter()
            .any(|(name, value)| name == "AGENTCTL_HOME"
                && Path::new(value) == destination.join(snapshot::HOME)),
        "the new process must carry the pinned plugin home"
    );

    // Without AGENTCTL_HOME the process resolves $HOME/.agentctl,
    // as plugin discovery does, and that isn't the pin either.
    world
        .fake
        .environs
        .borrow_mut()
        .get_mut(&pid)
        .unwrap()
        .retain(|(name, _)| name != "AGENTCTL_HOME");
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    let row = status.document["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(row["running_plugin_home"], "/home/u/.agentctl");
    assert_eq!(status.document["converged"], false);

    // An unreadable environment blocks by name instead. The apply
    // moves nothing, and current keeps the pin it already held.
    world.fake.environs.borrow_mut().remove(&pid);
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(report.document["converged"], false);
    assert!(
        report.text.contains("bridge.service")
            && report.text.contains("environment of process")
            && report.text.contains("cannot be read"),
        "{}",
        report.text
    );
    assert_eq!(world.fake.pid("bridge.service"), Some(pid));
    assert_eq!(
        fs::read_link(team_dir(&world.root, &world.registry).join("current")).unwrap(),
        destination
    );
    assert!(Path::new(report.document["deploy_record"].as_str().unwrap()).exists());
}

#[test]
fn turnover_refreshes_a_bridge_whose_plugin_home_drifted() {
    // The candidate is the running commit, so the executable alone
    // would read unchanged and never reach refresh.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let mut turn = turnover_options(&world, checkout);
    turn.revision = old;
    let pid = world.fake.pid("bridge.service").unwrap();
    drift_plugin_home(&world.fake, pid, "/state/home-older");
    let report = turnover(&world.fake, &Tables, &turn).unwrap();
    let rows = report.document["services"].as_array().unwrap();
    let bridge = rows
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(bridge["decision"], "refresh", "{}", report.text);
    assert!(
        bridge["detail"]
            .as_str()
            .unwrap()
            .contains("/state/home-older"),
        "{}",
        report.text
    );
    let watch = rows
        .iter()
        .find(|row| row["unit"] == "watch.service")
        .unwrap();
    assert_eq!(watch["decision"], "unchanged", "{}", report.text);

    // Refresh can act on that plan even though a move was already
    // due: it health-checks the drifted bridge as itself rather
    // than refusing it against its own definition.
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let refreshed = refresh(&world.fake, &services, &options(&world)).unwrap();
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.text);
    assert_ne!(world.fake.pid("bridge.service"), Some(pid));
    assert!(
        refreshed.document["services"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["unit"] == "bridge.service"
                && row["action"] == "refreshed"
                && row["stale_process"]["plugin_home"] == "/state/home-older"),
        "{}",
        refreshed.text
    );

    // An unreadable environment is unknown to turnover when no
    // move is due, never an unchanged bridge. Refresh's move is
    // due, so the unproved home doesn't refuse it up front; the
    // preflight judges the process against the home its
    // definition names, and that fails honestly instead.
    let world = self::world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old.clone());
    let mut turn = turnover_options(&world, checkout);
    turn.revision = old;
    let pid = world.fake.pid("bridge.service").unwrap();
    world.fake.environs.borrow_mut().remove(&pid);
    let report = turnover(&world.fake, &Tables, &turn).unwrap();
    let bridge = report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(bridge["decision"], "unknown", "{}", report.text);
    assert!(
        bridge["detail"]
            .as_str()
            .unwrap()
            .contains("cannot be read"),
        "{}",
        report.text
    );
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["bridge.service".to_owned()];
    let failed = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(failed.exit_code, 1, "{}", failed.text);
    assert_eq!(failed.document["services"][0]["action"], "failed-unchanged");
    assert!(
        failed.text.contains("not healthy before the refresh")
            && failed.text.contains("(unset or unreadable)")
            && failed.text.contains("/state/home-old"),
        "{}",
        failed.text
    );
    assert_eq!(world.fake.pid("bridge.service"), Some(pid));
}

#[test]
fn a_scrubbed_bridge_environment_blocks_current_but_not_a_move() {
    // #3109 delta review: a readable environment naming neither
    // AGENTCTL_HOME nor HOME is unproved, but the move that's
    // already due sets the home itself. Turnover keeps its
    // refresh decision, and refresh health-checks the old bridge
    // as itself even though its definition names an old home.
    let world = world();
    let (checkout, old, _new) = turnover_checkout(&world._temporary.0);
    world
        .fake
        .commits
        .borrow_mut()
        .insert(PathBuf::from("/state/bin/agentctl-old"), old);
    let pid = world.fake.pid("bridge.service").unwrap();
    scrub_plugin_home(&world.fake, pid);
    let report = turnover(&world.fake, &Tables, &turnover_options(&world, checkout)).unwrap();
    let bridge = report.document["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(bridge["decision"], "refresh", "{}", report.text);
    assert!(
        bridge["detail"]
            .as_str()
            .unwrap()
            .contains("sets neither AGENTCTL_HOME nor HOME"),
        "{}",
        report.text
    );
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let mut only = options(&world);
    only.only = vec!["bridge.service".to_owned()];
    let refreshed = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(refreshed.exit_code, 0, "{}", refreshed.text);
    let row = &refreshed.document["services"][0];
    assert_eq!(row["action"], "refreshed", "{}", refreshed.text);
    assert_eq!(row["stale_process"]["pid"], pid);
    assert!(
        row["stale_process"]["plugin_home_error"]
            .as_str()
            .unwrap()
            .contains("sets neither AGENTCTL_HOME nor HOME"),
        "{row}"
    );
    let pid = world.fake.pid("bridge.service").unwrap();
    assert!(
        world.fake.environs.borrow()[&pid]
            .iter()
            .any(|(name, value)| name == "AGENTCTL_HOME"
                && Path::new(value) == world.snapshot.home()),
        "the new process must prove the snapshot's plugin home"
    );

    // The definition and executable claim the snapshot now, so
    // the same scrubbed environment refuses the current claim.
    scrub_plugin_home(&world.fake, pid);
    let (services, _) = discover(&world.fake, &Tables, &world.registry).unwrap();
    let refused = refresh(&world.fake, &services, &only).unwrap();
    assert_eq!(refused.exit_code, 1, "{}", refused.text);
    assert_eq!(refused.document["services"][0]["action"], "refused");
    assert!(
        refused.text.contains("sets neither AGENTCTL_HOME nor HOME")
            && refused.text.contains("cannot count as current"),
        "{}",
        refused.text
    );
    assert_eq!(world.fake.pid("bridge.service"), Some(pid));

    // Team-pin migration isn't stranded either: status names the
    // unproved home without converging, then the apply moves the
    // bridge and the final census proves its new process.
    let (world, checkout, _old, _new, superproject, destination) = pinned_world();
    let pid = world.fake.pid("bridge.service").unwrap();
    scrub_plugin_home(&world.fake, pid);
    let status = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Status,
        ),
    )
    .unwrap();
    assert_eq!(status.exit_code, 74, "{}", status.text);
    let row = status.document["units"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["unit"] == "bridge.service")
        .unwrap();
    assert_eq!(row["on_pin"], false, "{}", status.text);
    assert!(
        row["plugin_home_error"]
            .as_str()
            .unwrap()
            .contains("sets neither AGENTCTL_HOME nor HOME"),
        "{row}"
    );
    let applied = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(
            &world,
            superproject.clone(),
            checkout.clone(),
            TeamPinMode::Apply,
        ),
    )
    .unwrap();
    assert_eq!(applied.exit_code, 0, "{}", applied.text);
    assert_eq!(applied.document["converged"], true, "{}", applied.text);
    assert_ne!(world.fake.pid("bridge.service"), Some(pid));
    let pid = world.fake.pid("bridge.service").unwrap();
    assert!(
        world.fake.environs.borrow()[&pid]
            .iter()
            .any(|(name, value)| name == "AGENTCTL_HOME"
                && Path::new(value) == destination.join(snapshot::HOME)),
        "the migrated bridge must carry the pinned plugin home"
    );
    assert_eq!(
        fs::read_link(team_dir(&world.root, &world.registry).join("current")).unwrap(),
        destination
    );

    // Scrubbed again behind a current definition and executable,
    // the census blocks by name and nothing moves.
    scrub_plugin_home(&world.fake, pid);
    let blocked = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .unwrap();
    assert_eq!(blocked.exit_code, 1, "{}", blocked.text);
    assert!(
        blocked.text.contains("sets neither AGENTCTL_HOME nor HOME")
            && blocked.text.contains("cannot count as running the pin"),
        "{}",
        blocked.text
    );
    assert_eq!(world.fake.pid("bridge.service"), Some(pid));
    assert_eq!(
        fs::read_link(team_dir(&world.root, &world.registry).join("current")).unwrap(),
        destination
    );
}

#[test]
fn a_final_census_failure_keeps_the_report_and_record() {
    let (world, checkout, _old, _new, superproject, destination) = pinned_world();
    let pid = world.fake.pid("bridge.service").unwrap();
    // Discovery goes away on the first unit stop. The refresh
    // itself doesn't need it, so units move and only the census
    // before the flip fails.
    world.fake.fail_discovery_after_stop.set(true);
    let report = team_pin(
        &world.fake,
        &Tables,
        &team_pin_options(&world, superproject, checkout, TeamPinMode::Apply),
    )
    .expect("units moved, so a report and record must survive");
    assert_eq!(report.exit_code, 1, "{}", report.text);
    assert_eq!(report.document["converged"], false);
    assert!(
        report.document["final_census_error"]
            .as_str()
            .unwrap()
            .contains("bus gone"),
        "{}",
        report.text
    );
    assert!(report.document["final_census"].is_null());
    assert!(
        report.text.contains("the final census failed")
            && report.text.contains("current did not flip"),
        "{}",
        report.text
    );
    // The units really moved, the report names them, and current
    // stayed put because nothing proved them on the pin.
    assert_ne!(world.fake.pid("bridge.service"), Some(pid));
    assert!(
        world
            .fake
            .service_text("bridge.service")
            .contains(&destination.to_string_lossy().into_owned()),
        "the bridge didn't move"
    );
    assert!(
        report.document["refresh"]["services"]
            .as_array()
            .unwrap()
            .iter()
            .all(|row| row["action"] == "refreshed"),
        "{}",
        report.text
    );
    assert!(!team_dir(&world.root, &world.registry)
        .join("current")
        .exists());
    let record = PathBuf::from(report.document["deploy_record"].as_str().unwrap());
    let saved: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert_eq!(saved["converged"], false);
    assert!(
        saved["final_census_error"]
            .as_str()
            .unwrap()
            .contains("bus gone")
            && saved["refresh"]["services"]
                .as_array()
                .is_some_and(|rows| !rows.is_empty()),
        "the record lost the outcome: {saved}"
    );
}
