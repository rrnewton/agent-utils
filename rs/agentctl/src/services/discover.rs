//! Finding a registry's long-running agentctl services among the user's systemd units.
//!
//! A unit is one of them when its single `ExecStart=` command runs an agentctl binary (directly,
//! or as the command of a `sh -c` script, after an optional `exec`) whose registry, resolved the
//! way the command itself resolves it, is this registry, with a long-running subcommand.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use super::host::{Host, UnitState};
use super::unit::{shell_words, ExecCommand, UnitText};
use super::ReportedError;

/// Which kind of long-running service a unit is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    /// `agentctl chat run`: a chat bridge.
    Bridge,
    /// `agentctl watch-agents`: the agent watcher.
    Watcher,
    /// `agentctl run-headless NAME`: a headless agent's wrapper.
    Headless,
    /// `agentctl watch`: the repair and boot-health daemon (or, from
    /// #1145 Phase 2, the combined repair+notify daemon).
    Watch,
    /// `agentctl restore` / `restore-teams`: a boot oneshot.
    Restore,
}

impl Kind {
    /// The subcommand, as a label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bridge => "chat run",
            Self::Watcher => "watch-agents",
            Self::Headless => "run-headless",
            Self::Watch => "watch",
            Self::Restore => "restore",
        }
    }
}

/// Where the agentctl binary sits in the unit's `ExecStart=` command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BinarySite {
    /// The program itself: `argv[0]`.
    Program,
    /// The command of the `sh -c` script in `argv[script]`, at these byte offsets of the script.
    Script {
        /// Index of the script word in `argv`.
        script: usize,
        /// Byte offset of the binary word in the script.
        start: usize,
        /// Byte offset just past it.
        end: usize,
    },
}

/// The option tables the argument reader needs: for each subcommand path, the long options
/// that take a value (global options included).
pub trait OptionTables {
    /// Long option names (without `--`) that take a value under `path`, such as
    /// `["chat", "run"]`; the empty path is the top level.
    fn value_options(&self, path: &[&str]) -> HashSet<String>;
    /// The canonical long name of an option that may be spelled by an alias (`state` for
    /// `registry`); an unknown name is returned unchanged.
    fn canonical(&self, name: &str) -> String {
        name.to_owned()
    }
}

/// One discovered service.
#[derive(Clone, Debug)]
pub struct Service {
    /// The unit name.
    pub unit: String,
    /// What it runs.
    pub kind: Kind,
    /// What systemd says about it now.
    pub state: UnitState,
    /// `systemctl cat` output: the definition that is backed up and replayed.
    pub text: String,
    /// The parsed definition.
    pub parsed: UnitText,
    /// The one `ExecStart=` command.
    pub exec: ExecCommand,
    /// Where the agentctl binary is in it.
    pub site: BinarySite,
    /// The binary as written in the unit.
    pub binary_word: String,
    /// The binary as an absolute path (looked up on the unit's PATH when written bare).
    pub binary: PathBuf,
    /// The arguments after the binary, up to the first shell operator.
    pub args: Vec<String>,
    /// The unit's environment variables.
    pub environment: Vec<(String, String)>,
    /// The unit's working directory.
    pub working_directory: PathBuf,
    /// Where the command itself runs: the working directory with every
    /// top-level `-C` in its arguments folded in, in order, and made
    /// physical where it stands, because that's the directory a
    /// running process reports. Argument paths and anything a health
    /// check replays name this directory, while the binary word stays
    /// against the working directory, because systemd resolves the
    /// executable before the process changes directory.
    pub directory: PathBuf,
    /// The registry, resolved.
    pub registry: PathBuf,
    /// `chat run --bridge-state`, through a link this user owns,
    /// exactly as the bridge's own command line reads it (#3158).
    /// A state moved by `chat migrate-state` leaves that link at
    /// the old path, and a unit may keep naming it; the unit's
    /// spelling stays in [`Service::args`] and its definition,
    /// while every service read and write names the real
    /// directory the bridge itself opens.
    pub bridge_state: Option<PathBuf>,
    /// The watcher's state directory: `--state-dir`, else its default.
    pub state_dir: Option<PathBuf>,
    /// The headless agent's name.
    pub agent: Option<String>,
    /// The redirection of the script, such as `2>>/state/logs/bridge.log`.
    pub log: Option<String>,
    /// The parsed subcommand path, such as `["restore-teams"]`. An
    /// option value that merely spells a subcommand never lands here.
    pub subcommand: Vec<String>,
    /// The cross-team restore this unit runs, when the parsed
    /// subcommand is `restore-teams` (#3109).
    pub restore_teams: Option<RestoreTeamsUnit>,
}

/// A `restore-teams` unit's own naming of the teams it restores:
/// its `--config` teams file and its repeated `--registry` filters,
/// both resolved against the directory the command runs in. The standard
/// installed unit (`install-units --teams-config`) names no registry
/// at all, so [`Service::registry`] for it is only the `.agentctl`
/// default under that directory and proves nothing about
/// whose boot it owns; [`RestoreTeamsUnit::registries`] is the proof.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RestoreTeamsUnit {
    /// Every `--config` the command names; more than one cannot be
    /// proved, because the real command refuses it.
    pub configs: Vec<PathBuf>,
    /// The `--registry` filters, in order. With a config they only
    /// limit its list; without one they are the list.
    pub filters: Vec<PathBuf>,
}

impl RestoreTeamsUnit {
    /// The registries this unit restores, proved now from its teams
    /// file and filters through the restore command's own parser
    /// and resolution. Reading the file at call time matters: a
    /// teams file edited while a turnover waits on another unit
    /// must decide this unit's turn, not the planning snapshot.
    /// Anything unproved — no config and no filter, a missing or
    /// malformed teams file, a filter the file does not name — is
    /// an error naming it, never an empty list.
    pub fn registries(&self, host: &dyn Host) -> Result<Vec<PathBuf>, String> {
        let config = match self.configs.as_slice() {
            [] => None,
            [path] => {
                let bytes = host
                    .read_file(path)
                    .ok_or_else(|| format!("its teams file {} cannot be read", path.display()))?;
                let text = String::from_utf8(bytes)
                    .map_err(|_| format!("its teams file {} is not UTF-8", path.display()))?;
                Some(
                    crate::restore_teams::TeamsConfig::parse(&text, path)
                        .map_err(|error| error.to_string())?,
                )
            }
            many => {
                return Err(format!(
                    "it names {} --config teams files, so the teams it restores cannot be proved",
                    many.len()
                ))
            }
        };
        crate::restore_teams::resolve_entries(config.as_ref(), &self.filters)
            .map(|entries| entries.into_iter().map(|entry| entry.registry).collect())
            .map_err(|error| error.to_string())
    }
}

impl Service {
    /// The environment variable's value in the unit.
    #[must_use]
    pub fn env(&self, name: &str) -> Option<&str> {
        self.environment
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    /// The services root of a link-form unit (#2441), whose binary is
    /// `ROOT/links/UNIT/bin/agentctl`; `None` for any other unit.
    #[must_use]
    pub fn link_root(&self) -> Option<PathBuf> {
        let suffix = Path::new(super::snapshot::LINKS)
            .join(&self.unit)
            .join(super::snapshot::AGENTCTL);
        let binary = normalize(&self.binary);
        if !binary.ends_with(&suffix) {
            return None;
        }
        let mut root = binary.as_path();
        for _ in suffix.components() {
            root = root.parent()?;
        }
        Some(root.to_path_buf())
    }

    /// The binary the unit runs: through its services link for a link-form unit (#2441), so
    /// the snapshot it points at is named; otherwise the binary as written.
    #[must_use]
    pub fn run_binary(&self) -> PathBuf {
        match self.link_root() {
            Some(_) => std::fs::canonicalize(&self.binary).unwrap_or_else(|_| self.binary.clone()),
            None => self.binary.clone(),
        }
    }

    /// The plugin home the bridge runs, through a services link when it names one (#2441).
    #[must_use]
    pub fn run_plugin_home(&self) -> Option<PathBuf> {
        let home = self.plugin_home()?;
        Some(match self.link_root() {
            Some(root) if normalize(&home).starts_with(super::snapshot::links_dir(&root)) => {
                std::fs::canonicalize(&home).unwrap_or(home)
            }
            _ => home,
        })
    }

    /// The bridge's plugin home: `AGENTCTL_HOME`, else `$HOME/.agentctl`.
    #[must_use]
    pub fn plugin_home(&self) -> Option<PathBuf> {
        if self.kind != Kind::Bridge {
            return None;
        }
        self.env(crate::plugins::AGENTCTL_HOME_ENV)
            .filter(|home| !home.is_empty())
            .map(|home| resolve_against(&self.directory, home))
            .or_else(|| self.home().map(|home| home.join(".agentctl")))
    }

    fn home(&self) -> Option<PathBuf> {
        self.env("HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }

    /// The directories the service keeps state in.
    #[must_use]
    pub fn state_dirs(&self) -> Vec<PathBuf> {
        match self.kind {
            Kind::Bridge => self.bridge_state.iter().cloned().collect(),
            Kind::Watcher | Kind::Watch => self.state_dir.iter().cloned().collect(),
            Kind::Headless => self.agent_directory().into_iter().collect(),
            Kind::Restore => Vec::new(),
        }
    }

    /// The headless agent's directory in the registry, in whichever layout holds it.
    #[must_use]
    pub fn agent_directory(&self) -> Option<PathBuf> {
        let agent = self.agent.as_deref()?;
        let layout2 = self.registry.join("agents").join(agent);
        let layout1 = self.registry.join(agent);
        Some(if !layout2.exists() && layout1.exists() {
            layout1
        } else {
            layout2
        })
    }
}

/// Whether a program name is an agentctl binary: `agentctl`, or `agentctl-SUFFIX` for a pinned
/// copy, but not the Slack helpers that share the prefix.
#[must_use]
pub fn is_agentctl_name(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name == "agentctl"
        || (name.starts_with("agentctl-")
            && !name.starts_with("agentctl-slack-")
            && !name.starts_with("agentctl-test-"))
}

fn is_shell(path: &str) -> bool {
    matches!(
        path.rsplit('/').next().unwrap_or(path),
        "sh" | "bash" | "dash"
    )
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
            && !name.as_bytes()[0].is_ascii_digit()
    })
}

/// Lexically normalized absolute path: `.` and `..` removed without touching the disk.
#[must_use]
pub fn normalize(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

/// The path a registry argument names, the same file whichever way it was spelled.
/// A registry that doesn't stand still gets the kernel's reading of the
/// links that do, so `link/../named` doesn't collapse to a directory
/// beside the link just because `named` is missing.
#[must_use]
pub fn registry_identity(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| crate::chat_lookup::resolved_lexical(path))
}

/// `value` as an absolute path against `base`, unless it's already one.
pub(super) fn resolve_against(base: &Path, value: &str) -> PathBuf {
    resolve_path_against(base, Path::new(value))
}

/// [`resolve_against`] for a path the registry resolver already chose.
/// A `..` stays as written: the kernel doesn't fold one lexically, so
/// `link/../reg` names a directory beside the link's target, and the
/// command opens it by that spelling. Only a `.` goes, since it names
/// the same directory either way.
fn resolve_path_against(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    joined
        .components()
        .filter(|component| *component != Component::CurDir)
        .collect()
}

/// Read one unit; `Ok(None)` when it is not an agentctl service of `registry`.
pub fn read_service(
    host: &dyn Host,
    tables: &dyn OptionTables,
    state: UnitState,
    registry: &Path,
) -> Result<Option<Service>, ReportedError> {
    read_service_any(host, tables, state, Some(registry))
}

/// Read one unit whatever registry it names (`services turnover` discovery);
/// `Ok(None)` when it is not an agentctl service at all. With a registry
/// filter, only services of that registry are read in full.
pub fn read_service_any(
    host: &dyn Host,
    tables: &dyn OptionTables,
    state: UnitState,
    registry: Option<&Path>,
) -> Result<Option<Service>, ReportedError> {
    if !state.exec_start.contains("agentctl") {
        return Ok(None);
    }
    let text = host.cat(&state.id)?;
    let parsed = UnitText::parse(&text);
    let commands = parsed.effective("Service", "ExecStart");
    if commands.len() != 1 {
        return Ok(None);
    }
    let mut exec = ExecCommand::parse(commands[0])?;
    if state.transient {
        // A transient file escapes `%` as `%%`; the words a manager runs have it once.
        for word in &mut exec.argv {
            *word = super::unit::unescape_transient(word)?;
        }
    }
    let mut environment = parsed.environment()?;
    if state.transient {
        for (_, value) in &mut environment {
            *value = super::unit::unescape_transient(value)?;
        }
    }
    // #1493: a unit file (its drop-ins included, already merged by
    // `UnitText::parse`) keeps systemd specifiers as written; expand them
    // with the user manager's values so the registry, state dirs and
    // binary path are the paths the manager actually runs. A unit that
    // names its own HOME names its own %h. Transient units carry literal
    // words the manager already resolved, so they are not expanded.
    let specifiers = if state.transient {
        None
    } else {
        let manager = host.specifier_context();
        let own_home = environment
            .iter()
            .find(|(name, _)| name == "HOME")
            .map(|(_, value)| manager.expand(value))
            .map(PathBuf::from)
            .filter(|home| home.is_absolute());
        let context = match own_home {
            Some(home) if home != manager.home => manager.with_home(home),
            _ => manager,
        };
        for word in &mut exec.argv {
            *word = context.expand(word);
        }
        for (_, value) in &mut environment {
            *value = context.expand(value);
        }
        Some(context)
    };
    let Some((site, binary_word, args, log, assignments)) = locate(&exec)? else {
        return Ok(None);
    };
    let home = environment
        .iter()
        .find(|(name, _)| name == "HOME")
        .map(|(_, value)| PathBuf::from(value))
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("/"));
    let working_directory = match parsed.last("Service", "WorkingDirectory") {
        Some(directory) => {
            let directory = directory.trim_start_matches('-');
            let directory = match &specifiers {
                Some(context) => context.expand(directory),
                None => directory.to_owned(),
            };
            if directory == "~" {
                home.clone()
            } else {
                PathBuf::from(directory)
            }
        }
        None => home.clone(),
    };
    let reading = read_arguments(&args, tables);
    let Some(kind) = reading.kind else {
        return Ok(None);
    };
    // The cross guard's own move: the `-C` chain folds into the base
    // for argument paths, each directory relative to the one before
    // it. A unit somebody wrote as `agentctl -C /team --registry
    // ./.agentctl chat run --bridge-state state`, with
    // `WorkingDirectory=/`, runs against `/team/.agentctl` and
    // `/team/state`, and discovery has to attribute it there rather
    // than dropping it from a filtered listing or grouping it under a
    // registry it never touches.
    let mut directory = working_directory.clone();
    for value in &reading.chdir {
        let path = PathBuf::from(value);
        directory = if path.is_absolute() {
            path
        } else {
            directory.join(path)
        };
    }
    // A running process reports a physical working directory, so the
    // command's own registry walk starts there too: `-C link -C ..`
    // lands beside the link's target, and a link into another project
    // walks up that project's tree, not the tree holding the link. A
    // directory that doesn't stand can't be entered at all, so its
    // lexical spelling is all discovery can name it by.
    let directory = if directory.is_absolute() {
        std::fs::canonicalize(&directory).unwrap_or_else(|_| normalize(&directory))
    } else {
        // systemd wants an absolute WorkingDirectory, and a relative
        // one can't be made physical without borrowing this process's
        // own directory, which isn't the unit's.
        normalize(&directory)
    };
    let resolve = |value: &str| resolve_against(&directory, value);
    let service_registry = if reading.path == ["restore-teams"] {
        // `restore-teams` deliberately has no registry discovery in the
        // real command either: a bare `.agentctl` there stays "no
        // filter", and the teams it restores come from its teams file
        // and filters below, never from this default.
        resolve(reading.registry.as_deref().unwrap_or(".agentctl"))
    } else {
        // The real entry point's resolution, not the bare default
        // joined onto the directory. A unit nested under its project
        // runs against the registry above it, one carrying
        // `AGENTCTL_REGISTRY` runs against that, and an explicit bare
        // `.agentctl` is the unset spelling in both places. The
        // environment is the unit's own — an assignment in its script
        // over its `Environment=`, with `HOME` falling back to this
        // process's only when the unit names none — because this
        // process's `AGENTCTL_REGISTRY` mustn't steer somebody else's
        // unit. Environment that arrives behind `Environment=`
        // (`EnvironmentFile=`, `UnsetEnvironment=`, `PassEnvironment=`,
        // the manager's own) isn't read here, as it isn't elsewhere in
        // discovery.
        let own = |name: &str| {
            assignments
                .iter()
                .rev()
                .find(|(key, _)| key == name)
                .or_else(|| environment.iter().find(|(key, _)| key == name))
                .map(|(_, value)| value.as_str())
        };
        let registry_home = match own("HOME") {
            Some(home) if !home.is_empty() => Some(resolve(home)),
            Some(_) => None,
            None => std::env::var_os("HOME")
                .filter(|home| !home.is_empty())
                .map(|home| resolve_path_against(&directory, Path::new(&home))),
        };
        let given = Path::new(reading.registry.as_deref().unwrap_or(".agentctl"));
        let carried = own(crate::chat_lookup::REGISTRY_VARIABLE);
        let chosen = crate::chat_lookup::resolve_registry_from(
            &directory,
            given,
            carried,
            registry_home.as_deref(),
        );
        // A registry the walk found is already built from the
        // directory. The resolver leaves an explicit or environment
        // registry as written, and the bare default standing when no
        // ancestor has one; those are relative to where the command
        // runs.
        if given == Path::new(".agentctl")
            && carried.is_none_or(str::is_empty)
            && chosen != Path::new(".agentctl")
        {
            chosen
        } else {
            resolve_path_against(&directory, &chosen)
        }
    };
    if let Some(registry) = registry {
        if registry_identity(&service_registry) != registry_identity(registry) {
            return Ok(None);
        }
    }
    let binary = if binary_word.contains('/') {
        // Systemd resolves the executable before the process changes
        // directory, so the binary word alone stays against the
        // working directory.
        resolve_against(&working_directory, &binary_word)
    } else {
        let path = environment
            .iter()
            .find(|(name, _)| name == "PATH")
            .map(|(_, value)| value.clone())
            .unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".to_owned());
        std::env::split_paths(&path)
            .map(|directory| directory.join(&binary_word))
            .find(|candidate| candidate.is_file())
            .unwrap_or_else(|| PathBuf::from(&binary_word))
    };
    let state_home = || {
        environment
            .iter()
            .find(|(name, value)| name == "XDG_STATE_HOME" && value.starts_with('/'))
            .map(|(_, value)| PathBuf::from(value))
            .unwrap_or_else(|| home.join(".local/state"))
    };
    let state_dir = match kind {
        Kind::Watcher => Some(match &reading.state_dir {
            Some(directory) => resolve(directory),
            None => state_home().join("agentctl/agent-watch"),
        }),
        Kind::Watch => Some(match &reading.state_dir {
            Some(directory) => resolve(directory),
            None => state_home().join("agentctl/watch"),
        }),
        _ => None,
    };
    let restore_teams = (reading.path == ["restore-teams"]).then(|| {
        // The CLI drops a sole bare `.agentctl` as its unset global
        // default, so a unit spelling only that filters nothing.
        let filters: Vec<PathBuf> = if reading.registries == [".agentctl"] {
            Vec::new()
        } else {
            reading
                .registries
                .iter()
                .map(|value| resolve(value))
                .collect()
        };
        RestoreTeamsUnit {
            configs: reading.configs.iter().map(|value| resolve(value)).collect(),
            filters,
        }
    });
    // Resolved before the literal, since `resolve` borrows the directory
    // the literal moves.
    let bridge_state = reading
        .bridge_state
        .as_deref()
        .map(|value| crate::chat_lookup::follow_own_link(&resolve(value)));
    Ok(Some(Service {
        unit: state.id.clone(),
        kind,
        state,
        text,
        parsed,
        exec,
        site,
        binary_word,
        binary,
        args,
        environment,
        working_directory,
        directory,
        registry: service_registry,
        bridge_state,
        state_dir,
        agent: reading.agent,
        log,
        subcommand: reading.path,
        restore_teams,
    }))
}

/// The binary's site, word and arguments, the script's redirection, and
/// the variable assignments a `sh -c` script sets before the command.
/// Those assignments are part of the unit's own environment, so a
/// script that sets `AGENTCTL_REGISTRY` itself steers the command the
/// same way `Environment=` does.
type Located = (
    BinarySite,
    String,
    Vec<String>,
    Option<String>,
    Vec<(String, String)>,
);

/// Find the agentctl binary in a command, its arguments, and a script's redirection.
fn locate(exec: &ExecCommand) -> Result<Option<Located>, ReportedError> {
    let argv = &exec.argv;
    if is_agentctl_name(&argv[0]) {
        return Ok(Some((
            BinarySite::Program,
            argv[0].clone(),
            argv[1..].to_vec(),
            None,
            Vec::new(),
        )));
    }
    if !is_shell(&argv[0]) || argv.len() < 3 {
        return Ok(None);
    }
    let flag = &argv[1];
    if !(flag.starts_with('-') && !flag.starts_with("--") && flag.ends_with('c')) {
        return Ok(None);
    }
    let script = &argv[2];
    let words = match shell_words(script) {
        Ok(words) => words,
        // A script that does not mention agentctl is not ours; one that does but cannot be read
        // safely is reported.
        Err(error) if script.contains("agentctl") => {
            // `shell_words` names only the syntax it refused, never the script.
            return Err(format!("its sh -c script cannot be read safely: {error}").into());
        }
        Err(_) => return Ok(None),
    };
    let mut index = 0;
    let mut assignments = Vec::new();
    while index < words.len()
        && !words[index].operator
        && (words[index].text == "exec" || is_assignment(&words[index].text))
    {
        if is_assignment(&words[index].text) {
            let (name, value) = words[index].text.split_once('=').expect("an assignment");
            assignments.push((name.to_owned(), value.to_owned()));
        }
        index += 1;
    }
    let Some(command) = words.get(index).filter(|word| !word.operator) else {
        return Ok(None);
    };
    if !is_agentctl_name(&command.text) {
        return Ok(None);
    }
    let mut args = Vec::new();
    let mut rest = words[index + 1..].iter();
    let mut log = None;
    for word in rest.by_ref() {
        if word.operator {
            if word.text.starts_with('>') || word.text.contains('>') {
                log = Some(word.text.clone());
            }
            break;
        }
        args.push(word.text.clone());
    }
    // A script that goes on to run something else after the service is not ours to rewrite.
    for word in rest {
        if !word.operator || !word.text.contains('>') {
            return Err(ReportedError::new(
                format!("its sh -c script runs more than the agentctl command: {script:?}"),
                "its sh -c script runs more than the agentctl command (script in the local report)"
                    .to_owned(),
            ));
        }
        log.get_or_insert_with(|| word.text.clone());
    }
    Ok(Some((
        BinarySite::Script {
            script: 2,
            start: command.start,
            end: command.end,
        },
        command.text.clone(),
        args,
        log,
        assignments,
    )))
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Reading {
    chdir: Vec<String>,
    kind: Option<Kind>,
    path: Vec<String>,
    registry: Option<String>,
    registries: Vec<String>,
    configs: Vec<String>,
    bridge_state: Option<String>,
    state_dir: Option<String>,
    agent: Option<String>,
}

/// Read agentctl arguments with the real option tables, so the value of an option is never
/// taken for the subcommand. Rendered units keep the old spellings, and a unit somebody
/// wrote by hand may use the canonical `adv` form, prefixes included, so the tier table
/// canonicalises the line before the option tables see it; the unit's own spelling stays
/// in [`Service::args`], and `adv chat run --state DIR` keeps meaning bridge state because
/// it arrives here as `chat run`. A listing or a usage error ran no service.
fn read_arguments(args: &[String], tables: &dyn OptionTables) -> Reading {
    let Some(args) = crate::cli_tier::canonical_arguments(args) else {
        return Reading::default();
    };
    let args = &args;
    let mut reading = Reading::default();
    let mut path: Vec<String> = Vec::new();
    let mut positionals: Vec<String> = Vec::new();
    let mut values = tables.value_options(&[]);
    let mut index = 0;
    while index < args.len() {
        let word = &args[index];
        index += 1;
        let option = if word == "--" {
            positionals.extend(args[index..].iter().cloned());
            break;
        } else if let Some(long) = word.strip_prefix("--") {
            match long.split_once('=') {
                Some((name, value)) => Some((name.to_owned(), Some(value.to_owned()))),
                None if values.contains(long)
                    || (long == "state"
                        && path.len() == 2
                        && path[0] == "chat"
                        && path[1] == "run") =>
                {
                    let value = args.get(index).cloned();
                    index += 1;
                    Some((long.to_owned(), value))
                }
                None => Some((long.to_owned(), None)),
            }
        } else if path.is_empty() && positionals.is_empty() && word.starts_with("-C") {
            // The one short top-level option, so the real option tables
            // can't name it. Its directory is the next word, or it rides
            // in the token as `-CDIR`/`-C=DIR`, and a unit somebody
            // wrote with `-C` shouldn't lose its subcommand to it. The
            // chain survives into the reading rather than being skipped,
            // because the caller resolves every argument path against
            // where it lands. `--chdir` arrives through the tables like
            // any other long option.
            if word == "-C" {
                if let Some(directory) = args.get(index) {
                    reading.chdir.push(directory.clone());
                }
                index += 1;
            } else {
                reading.chdir.push(
                    word.strip_prefix("-C=")
                        .unwrap_or_else(|| &word[2..])
                        .to_owned(),
                );
            }
            None
        } else if word.starts_with('-') && word.len() > 1 {
            None
        } else {
            // The subcommand path ends where its first positional begins.
            let mut candidate: Vec<String> = path.clone();
            candidate.push(word.clone());
            let candidate: Vec<&str> = candidate.iter().map(String::as_str).collect();
            let known = matches!(
                candidate.as_slice(),
                ["chat"]
                    | ["chat", "run"]
                    | ["watch-agents"]
                    | ["run-headless"]
                    | ["watch"]
                    | ["restore"]
                    | ["restore-teams"]
            );
            if known && positionals.is_empty() {
                values = tables.value_options(&candidate);
                path.push(word.clone());
            } else {
                positionals.push(word.clone());
            }
            None
        };
        if let Some((name, Some(value))) = option {
            // #1220: legacy units run `chat run --state DIR`, where
            // `--state` names the bridge state (the Python form of
            // `--bridge-state`), not the registry. Only inside `chat run`
            // does it mean that; before the subcommand it is the
            // `--registry` alias.
            if name == "chdir" && path.is_empty() && positionals.is_empty() {
                reading.chdir.push(value);
            } else if name == "state" && path.as_slice() == ["chat", "run"] {
                reading.bridge_state = Some(value);
            } else {
                match tables.canonical(&name).as_str() {
                    "registry" => {
                        reading.registries.push(value.clone());
                        reading.registry = Some(value);
                    }
                    "config" if path.as_slice() == ["restore-teams"] => {
                        reading.configs.push(value);
                    }
                    "bridge-state" => reading.bridge_state = Some(value),
                    "state-dir" => reading.state_dir = Some(value),
                    _ => {}
                }
            }
        }
    }
    reading.path = path;
    let path: Vec<&str> = reading.path.iter().map(String::as_str).collect();
    reading.kind = match path.as_slice() {
        ["chat", "run"] if reading.bridge_state.is_some() => Some(Kind::Bridge),
        ["watch-agents"] => Some(Kind::Watcher),
        ["run-headless"] if !positionals.is_empty() => {
            reading.agent = positionals.first().cloned();
            Some(Kind::Headless)
        }
        ["watch"] => Some(Kind::Watch),
        ["restore"] | ["restore-teams"] => Some(Kind::Restore),
        _ => None,
    };
    reading
}

/// Units that run agentctl but could not be read, with the reason.
pub type Unreadable = Vec<(String, ReportedError)>;

/// Every service of `registry`, in unit-name order, and the units that look like agentctl
/// services but could not be read.
pub fn discover(
    host: &dyn Host,
    tables: &dyn OptionTables,
    registry: &Path,
) -> Result<(Vec<Service>, Unreadable), String> {
    discover_any(host, tables, Some(registry))
}

/// Every agentctl service on the host, whatever registry it names, in
/// unit-name order (`services turnover` host discovery).
pub fn discover_all(
    host: &dyn Host,
    tables: &dyn OptionTables,
) -> Result<(Vec<Service>, Unreadable), String> {
    discover_any(host, tables, None)
}

fn discover_any(
    host: &dyn Host,
    tables: &dyn OptionTables,
    registry: Option<&Path>,
) -> Result<(Vec<Service>, Unreadable), String> {
    let units = host.service_units()?;
    let states = host.show(&units)?;
    let mut services = Vec::new();
    let mut unreadable = Vec::new();
    for state in states {
        let unit = state.id.clone();
        match read_service_any(host, tables, state, registry) {
            Ok(Some(service)) => services.push(service),
            Ok(None) => {}
            Err(error) => unreadable.push((unit, error)),
        }
    }
    services.sort_by(|left, right| left.unit.cmp(&right.unit));
    Ok((services, unreadable))
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) struct Tables;

    impl OptionTables for Tables {
        fn value_options(&self, path: &[&str]) -> HashSet<String> {
            let mut names: HashSet<String> =
                ["registry", "state", "herdr-bin", "term-backend", "chdir"]
                    .into_iter()
                    .map(str::to_owned)
                    .collect();
            let extra: &[&str] = match path {
                ["chat", "run"] | ["chat"] => &["bridge-state", "config"],
                ["watch-agents"] => &["state-dir", "interval", "stall-minutes", "coordinator"],
                ["run-headless"] => &["claude-bin", "approval-timeout"],
                ["restore-teams"] => &["config", "startup-timeout", "cert-wait-seconds"],
                _ => &[],
            };
            names.extend(extra.iter().map(|name| (*name).to_owned()));
            names
        }

        fn canonical(&self, name: &str) -> String {
            if name == "state" { "registry" } else { name }.to_owned()
        }
    }

    fn words(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_owned).collect()
    }

    #[test]
    fn reads_each_kind() {
        let bridge = read_arguments(
            &words("--registry /r chat run --bridge-state /s --offer-reply-command"),
            &Tables,
        );
        assert_eq!(bridge.kind, Some(Kind::Bridge));
        assert_eq!(bridge.registry.as_deref(), Some("/r"));
        assert_eq!(bridge.bridge_state.as_deref(), Some("/s"));
        let watcher = read_arguments(
            &words("--registry=/r watch-agents --state-dir /w --stall-minutes 60"),
            &Tables,
        );
        assert_eq!(watcher.kind, Some(Kind::Watcher));
        assert_eq!(watcher.state_dir.as_deref(), Some("/w"));
        let headless = read_arguments(
            &words("--registry /r run-headless --approval-timeout 600 coordinator"),
            &Tables,
        );
        assert_eq!(headless.kind, Some(Kind::Headless));
        assert_eq!(headless.agent.as_deref(), Some("coordinator"));
    }

    #[test]
    fn a_chdir_before_the_subcommand_does_not_hide_the_service() {
        // The chain survives in order, in every spelling, because an
        // absolute registry is the one shape that can't show what
        // skipping it does to the relative paths after it.
        for (prefix, chdir) in [
            ("-C /team", vec!["/team"]),
            ("-C/team", vec!["/team"]),
            ("-C=/team", vec!["/team"]),
            ("--chdir /team", vec!["/team"]),
            ("--chdir=/team", vec!["/team"]),
            ("-C /team -C sub", vec!["/team", "sub"]),
            ("--registry ./.agentctl -C /team", vec!["/team"]),
        ] {
            let reading = read_arguments(
                &words(&format!(
                    "{prefix} --registry ./.agentctl chat run --bridge-state state"
                )),
                &Tables,
            );
            assert_eq!(reading.kind, Some(Kind::Bridge), "{prefix}");
            assert_eq!(reading.chdir, chdir, "{prefix}");
            assert_eq!(reading.registry.as_deref(), Some("./.agentctl"), "{prefix}");
            assert_eq!(reading.bridge_state.as_deref(), Some("state"), "{prefix}");
        }
        // The directory itself is never the subcommand, and one after
        // the subcommand isn't a directory change at all, since the real
        // command refuses it there.
        let spelled = read_arguments(&words("-C watch-agents chat run"), &Tables);
        assert_eq!(spelled.kind, None);
        let late = read_arguments(
            &words("chat run -C /other --chdir=/other --bridge-state /s"),
            &Tables,
        );
        assert!(late.chdir.is_empty(), "{late:?}");
    }

    #[test]
    fn chat_run_state_is_a_bridge_state_not_the_registry() {
        // #1220: legacy `chat run --state DIR` units are bridges.
        let reading = read_arguments(
            &words("--registry /r chat run --state /s --offer-reply-command"),
            &Tables,
        );
        assert_eq!(reading.kind, Some(Kind::Bridge));
        assert_eq!(reading.registry.as_deref(), Some("/r"));
        assert_eq!(reading.bridge_state.as_deref(), Some("/s"));
        let equals = read_arguments(&words("chat run --state=/s2"), &Tables);
        assert_eq!(equals.kind, Some(Kind::Bridge));
        assert_eq!(equals.bridge_state.as_deref(), Some("/s2"));
    }

    #[test]
    fn an_alias_of_registry_counts_as_the_registry() {
        let reading = read_arguments(&words("--state=/other watch-agents"), &Tables);
        assert_eq!(reading.registry.as_deref(), Some("/other"));
        let spaced = read_arguments(&words("--state /other watch-agents"), &Tables);
        assert_eq!(spaced.registry.as_deref(), Some("/other"));
        assert_eq!(spaced.kind, Some(Kind::Watcher));
    }

    #[test]
    fn an_option_value_is_never_the_subcommand() {
        let reading = read_arguments(&words("--herdr-bin watch-agents chat run"), &Tables);
        assert_eq!(reading.kind, None);
        let other = read_arguments(&words("--registry /r send coordinator hello"), &Tables);
        assert_eq!(other.kind, None);
    }

    #[test]
    fn restore_teams_is_the_parsed_subcommand_with_its_teams() {
        // The installed form names no registry; the filters form
        // names several. A value that spells restore-teams is
        // neither.
        let installed =
            read_arguments(&words("restore-teams --config /teams.json --boot"), &Tables);
        assert_eq!(installed.kind, Some(Kind::Restore));
        assert_eq!(installed.path, ["restore-teams"]);
        assert_eq!(installed.configs, ["/teams.json"]);
        assert!(installed.registries.is_empty());
        let filtered = read_arguments(
            &words("restore-teams --registry /a/.agentctl --registry=/b/.agentctl"),
            &Tables,
        );
        assert_eq!(filtered.registries, ["/a/.agentctl", "/b/.agentctl"]);
        let spelled = read_arguments(
            &words("--registry /r --herdr-bin restore-teams watch-agents"),
            &Tables,
        );
        assert_eq!(spelled.path, ["watch-agents"]);
        assert!(spelled.configs.is_empty());
    }

    #[test]
    fn a_hand_written_adv_unit_classifies_beside_the_rendered_form() {
        // Rendered units keep the old spellings, and the reading of
        // each must agree with a unit somebody wrote in the canonical
        // form — option tables, legacy `--state` and all — or turnover
        // would drop a live service from a filtered listing.
        for (rendered, canonical) in [
            (
                "--registry /r watch-agents --state-dir /w --stall-minutes 60",
                "--registry /r adv ops watch-agents --state-dir /w --stall-minutes 60",
            ),
            (
                "--registry /r chat run --bridge-state /s --offer-reply-command",
                "--registry /r adv chat run --bridge-state /s --offer-reply-command",
            ),
            // The legacy bridge state keeps its meaning under `adv`;
            // before the command `--state` is still the registry.
            (
                "--registry /r chat run --state /s",
                "--registry /r adv chat run --state /s",
            ),
            ("chat run --state=/s2", "adv chat run --state=/s2"),
            ("--state /r watch-agents", "--state /r adv ops watch-agents"),
            (
                "restore-teams --config /teams.json --registry /a --registry=/b",
                "adv recovery restore-teams --config /teams.json --registry /a --registry=/b",
            ),
            (
                "-C /team restore --boot",
                "-C /team adv recovery restore --boot",
            ),
            ("--registry /r watch", "--registry /r adv ops watch"),
            (
                "--registry /r run-headless coordinator",
                "--registry /r adv ops run-headless coordinator",
            ),
            // A prefix a person typed runs the same service.
            ("--registry /r watch-agents", "--registry /r adv o watch-a"),
        ] {
            assert_eq!(
                read_arguments(&words(canonical), &Tables),
                read_arguments(&words(rendered), &Tables),
                "{canonical}"
            );
            assert!(
                read_arguments(&words(canonical), &Tables).kind.is_some(),
                "{canonical}"
            );
        }
        // A listing, a usage error and a value spelling the tier ran
        // no service, and none of them may invent one.
        for text in [
            "adv",
            "adv ops",
            "adv ops w",
            "adv --registry /r ops watch-agents",
            "--registry adv send coordinator hello",
            "adv delivery receipt lane m1",
        ] {
            assert_eq!(read_arguments(&words(text), &Tables).kind, None, "{text}");
        }
    }

    #[test]
    fn locates_a_binary_inside_a_shell_script() {
        let exec = ExecCommand {
            prefix: String::new(),
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "exec /s/bin/agentctl-92f81d81 --registry /r watch-agents 2>>/s/logs/watch.log"
                    .into(),
            ],
        };
        let (site, word, args, log, assignments) = locate(&exec).unwrap().unwrap();
        assert_eq!(word, "/s/bin/agentctl-92f81d81");
        assert_eq!(args, words("--registry /r watch-agents"));
        assert_eq!(log.as_deref(), Some("2>>/s/logs/watch.log"));
        assert!(assignments.is_empty());
        let BinarySite::Script { start, end, .. } = site else {
            panic!("expected a script site");
        };
        assert_eq!(&exec.argv[2][start..end], "/s/bin/agentctl-92f81d81");
    }

    #[test]
    fn refuses_a_script_that_runs_more_afterwards() {
        let exec = ExecCommand {
            prefix: String::new(),
            argv: vec![
                "/bin/sh".into(),
                "-c".into(),
                "/s/agentctl watch-agents; rm -rf /tmp/x".into(),
            ],
        };
        assert!(locate(&exec).is_err());
    }

    #[test]
    fn helper_names_are_not_agentctl() {
        assert!(is_agentctl_name("/x/agentctl"));
        assert!(is_agentctl_name("/x/agentctl-92f81d81"));
        assert!(!is_agentctl_name("/x/agentctl-slack-plugin"));
        assert!(!is_agentctl_name("/x/agentctl-slack-outbound"));
        assert!(!is_agentctl_name("/x/myagentctl"));
    }
}
