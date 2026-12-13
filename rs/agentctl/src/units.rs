//! `agentctl install-units`: write the user units that restore a coordinator team at boot.
//!
//! The templates live beside this file in `systemd/`. Installing renders their absolute paths
//! and writes them; it never enables, starts, or reloads anything, so an operator reviews the
//! files and enables them deliberately.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::agent::AgentError;

const HERDR_SERVER: &str = include_str!("systemd/herdr-server.service");
const AGENT_RESTORE: &str = include_str!("systemd/agent-restore.service");
const AGENT_WATCH: &str = include_str!("systemd/agent-watch.service");
const BRIDGE_AFTER_HERDR: &str = include_str!("systemd/bridge-after-herdr.conf");
const HEADLESS: &str = include_str!("systemd/agentctl-headless.service");
const BRIDGE: &str = include_str!("systemd/agentctl-bridge.service");
const SCHEDULED_SERVICE: &str = include_str!("systemd/agentctl-scheduled.service");
const SCHEDULED_TIMER: &str = include_str!("systemd/agentctl-scheduled.timer");
const AGENT_RESTORE_TEAMS: &str = include_str!("systemd/agent-restore-teams.service");
const SHEPHERD: &str = include_str!("systemd/agentctl-shepherd.service");
const TAB_HYGIENE_SERVICE: &str = include_str!("systemd/agentctl-tab-hygiene.service");
const TAB_HYGIENE_TIMER: &str = include_str!("systemd/agentctl-tab-hygiene.timer");

type Result<T> = std::result::Result<T, AgentError>;

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

/// What to render and where.
#[derive(Clone, Debug)]
pub struct InstallOptions {
    /// Destination directory, normally `~/.config/systemd/user`.
    pub dest: PathBuf,
    /// The agentctl executable the units run.
    pub agentctl: PathBuf,
    /// The Herdr executable.
    pub herdr: PathBuf,
    /// The agent registry restore and watch operate on.
    pub registry: PathBuf,
    /// The chat bridge unit to order after the Herdr server, if any.
    pub bridge_unit: Option<String>,
    /// Report what would be written without writing.
    pub dry_run: bool,
    /// Replace existing files that differ, never a unit that provably
    /// names another registry or a file that could not be read.
    pub force: bool,
}

/// A path systemd takes literally in an `ExecStart=` line: absolute, with no white space,
/// quote, backslash, control character, or `$`; `%` is escaped as `%%`.
fn unit_path(label: &str, path: &Path) -> Result<String> {
    let text = path
        .to_str()
        .ok_or_else(|| fail(format!("{label} path is not UTF-8")))?;
    if !path.is_absolute()
        || text.chars().any(|character| {
            character.is_whitespace() || character.is_control() || "\"'\\$;".contains(character)
        })
    {
        return Err(fail(format!(
            "{label} must be an absolute path without white space, quotes, backslashes, `$`, or `;`: {text}"
        )));
    }
    Ok(text.replace('%', "%%"))
}

/// The files `install` writes, rendered, as `(relative path, contents)`.
pub fn rendered(options: &InstallOptions) -> Result<Vec<(PathBuf, String)>> {
    let agentctl = unit_path("agentctl", &options.agentctl)?;
    let herdr = unit_path("herdr", &options.herdr)?;
    let registry = unit_path("registry", &options.registry)?;
    let render = |template: &str| {
        template
            .replace("@AGENTCTL@", &agentctl)
            .replace("@HERDR@", &herdr)
            .replace("@REGISTRY@", &registry)
    };
    let mut files = vec![
        (PathBuf::from("herdr-server.service"), render(HERDR_SERVER)),
        (
            PathBuf::from("agent-restore.service"),
            render(AGENT_RESTORE),
        ),
        (PathBuf::from("agent-watch.service"), render(AGENT_WATCH)),
    ];
    if let Some(unit) = options.bridge_unit.as_deref() {
        if !crate::restore::unit_name(unit) || !unit.ends_with(".service") {
            return Err(fail(format!(
                "--bridge-unit must be a .service unit name: {unit}"
            )));
        }
        // Drop-ins apply in file-name order, so the name sorts after the usual numbered ones; the
        // drop-in sets no start limit, which stays with the bridge's own policy.
        files.push((
            PathBuf::from(format!("{unit}.d")).join("zz-agentctl-after-herdr.conf"),
            BRIDGE_AFTER_HERDR.to_owned(),
        ));
    }
    Ok(files)
}

/// Write the rendered units; refuse to replace a different existing file without `force`.
pub fn install(options: &InstallOptions) -> Result<Value> {
    let files = rendered(options)?;
    let (written, unchanged) = write_files(options, &files)?;
    let enable = [
        "herdr-server.service",
        "agent-restore.service",
        "agent-watch.service",
    ];
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the files",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable {}", enable.join(" ")),
            "loginctl enable-linger \"$USER\"   # once, so the units start at boot without a login",
        ],
    }))
}

/// What the headless unit takes from the installing shell.
#[derive(Clone, Debug, Default)]
pub struct HeadlessUnit {
    /// The Claude Code executable, passed as `run-headless --claude-bin`.
    pub claude: Option<PathBuf>,
    /// `(name, value)` pairs written as `Environment=` lines, such as PATH.
    pub environment: Vec<(String, String)>,
}

/// One `Environment=` line, quoted for systemd, or `None` for a value it cannot carry.
fn environment_line(name: &str, value: &str) -> Option<String> {
    let valid_name = !name.is_empty()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
    if !valid_name
        || value
            .chars()
            .any(|c| c.is_control() || c == '"' || c == '\\')
    {
        return None;
    }
    Some(format!(
        "Environment=\"{name}={}\"\n",
        value.replace('%', "%%").replace('$', "$$")
    ))
}

/// The unit that runs the headless agent `name`, rendered, as `(file name, contents)`.
pub fn rendered_headless(
    options: &InstallOptions,
    name: &str,
    unit: &HeadlessUnit,
) -> Result<(PathBuf, String)> {
    if name.is_empty()
        || name.len() > 32
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(fail(format!(
            "--headless takes an agent name (1-32 lowercase letters, digits, and hyphens), not {name:?}"
        )));
    }
    let agentctl = unit_path("agentctl", &options.agentctl)?;
    let registry = unit_path("registry", &options.registry)?;
    // Write the launcher path as given (#1221 follow-up): it stays in the
    // spawn path so its environment setup runs, and the wrapper pins the
    // post-exec identity. The resolved real binary is a comment only.
    let claude = match unit.claude.as_deref() {
        Some(path) => format!(" --claude-bin {}", unit_path("claude", path)?),
        None => String::new(),
    };
    let claude_note = match unit.claude.as_deref() {
        Some(given) => match crate::headless::claude::real_binary_of_launcher(given) {
            Some(resolved) => format!(
                "# --claude-bin {} is kept as given; it execs {}, the real harness binary. The launcher stays in the spawn path so its environment setup runs; the wrapper pins the post-exec identity (#1221).\n",
                given.display(),
                resolved.display()
            ),
            None => String::new(),
        },
        None => String::new(),
    };
    let environment: String = unit
        .environment
        .iter()
        .filter_map(|(key, value)| environment_line(key, value))
        .collect();
    Ok((
        PathBuf::from(format!("agentctl-headless-{name}.service")),
        HEADLESS
            .replace("@AGENTCTL@", &agentctl)
            .replace("@REGISTRY@", &registry)
            .replace("@ENVIRONMENT@", &environment)
            .replace("@CLAUDE_BIN@", &claude)
            .replace("@NAME@", name)
            .replace("[Unit]", &format!("{claude_note}[Unit]")),
    ))
}

/// A bridge name and unit name take the same shape as an agent name.
fn bridge_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 32
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    {
        return Err(fail(format!(
            "--bridge takes a bridge name (1-32 lowercase letters, digits, and hyphens), not {name:?}"
        )));
    }
    Ok(())
}

/// The persistent unit that runs the chat bridge `name`, rendered, as `(file name,
/// contents)`. Its state directory is `REGISTRY/bridges/NAME`, where `chat run` keeps it.
pub fn rendered_bridge(options: &InstallOptions, name: &str) -> Result<(PathBuf, String)> {
    bridge_name(name)?;
    let agentctl = unit_path("agentctl", &options.agentctl)?;
    let registry = unit_path("registry", &options.registry)?;
    let state = options.registry.join("bridges").join(name);
    let state = unit_path("bridge state", &state)?;
    Ok((
        PathBuf::from(format!("agentctl-bridge-{name}.service")),
        BRIDGE
            .replace("@AGENTCTL@", &agentctl)
            .replace("@REGISTRY@", &registry)
            .replace("@BRIDGE_STATE@", &state)
            .replace("@NAME@", name),
    ))
}

/// Write only the unit of the chat bridge `name`; refuse to replace a different existing
/// file without `force`. Enables and starts nothing.
pub fn install_bridge(options: &InstallOptions, name: &str) -> Result<Value> {
    let file = rendered_bridge(options, name)?;
    let unit = file.0.display().to_string();
    let (written, unchanged) = write_files(options, &[file])?;
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the file",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable --now {unit}"),
        ],
    }))
}

/// One argument of a scheduled command as systemd takes it literally in an
/// `ExecStart=` line: no white space, quotes, backslash, control character, `$`, `;`,
/// or backtick; `%` is escaped as `%%`.
fn scheduled_argument(argument: &str) -> Result<String> {
    if argument.is_empty()
        || argument.chars().any(|character| {
            character.is_whitespace() || character.is_control() || "\"'\\$;`".contains(character)
        })
    {
        return Err(fail(format!(
            "scheduled command argument cannot be rendered literally: {argument:?}"
        )));
    }
    Ok(argument.replace('%', "%%"))
}

/// The `ConditionHost=` value: this host's name, taken literally.
fn scheduled_host(host: &str) -> Result<String> {
    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
    {
        return Err(fail(format!(
            "host name cannot be rendered in ConditionHost: {host:?}"
        )));
    }
    Ok(host.to_owned())
}

/// The persistent timer/service pair one `scheduled` spec entry renders as, on the
/// host named `host`: `(relative path, contents)` for the service, then the timer.
pub fn rendered_scheduled(
    entry: &crate::restore::ScheduledUnit,
    host: &str,
) -> Result<Vec<(PathBuf, String)>> {
    bridge_name(&entry.name)?;
    let host = scheduled_host(host)?;
    if !crate::restore::calendar_schedule(&entry.on_calendar) {
        return Err(fail(format!(
            "scheduled {:?} on_calendar is not a plain calendar schedule: {:?}",
            entry.name, entry.on_calendar
        )));
    }
    let Some(program) = entry.command.first() else {
        return Err(fail(format!(
            "scheduled {:?} command must not be empty",
            entry.name
        )));
    };
    let mut rendered = unit_path("scheduled program", Path::new(program))?;
    for argument in &entry.command[1..] {
        rendered.push(' ');
        rendered.push_str(&scheduled_argument(argument)?);
    }
    let after = if entry.after.is_empty() {
        String::new()
    } else {
        format!("After={}\n", entry.after.join(" "))
    };
    let timeout = entry
        .timeout_start_seconds
        .map(|seconds| format!("TimeoutStartSec={seconds}\n"))
        .unwrap_or_default();
    let mut environment = String::new();
    for (name, value) in &entry.environment {
        environment.push_str(&environment_line(name, value).ok_or_else(|| {
            fail(format!(
                "scheduled {:?} environment {name} cannot be rendered",
                entry.name
            ))
        })?);
    }
    let success_exit = if entry.success_exit_status.is_empty() {
        String::new()
    } else {
        format!(
            "SuccessExitStatus={}\n",
            entry
                .success_exit_status
                .iter()
                .map(i32::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        )
    };
    let base = format!("agentctl-scheduled-{}", entry.name);
    Ok(vec![
        (
            PathBuf::from(format!("{base}.service")),
            SCHEDULED_SERVICE
                .replace("@HOST@", &host)
                .replace("@COMMAND@", &rendered)
                .replace("@AFTER@", &after)
                .replace("@TIMEOUT@", &timeout)
                .replace("@ENVIRONMENT@", &environment)
                .replace("@SUCCESS_EXIT@", &success_exit)
                .replace("@NAME@", &entry.name),
        ),
        (
            PathBuf::from(format!("{base}.timer")),
            SCHEDULED_TIMER
                .replace("@HOST@", &host)
                .replace("@SCHEDULE@", &entry.on_calendar.replace('%', "%%"))
                .replace("@NAME@", &entry.name),
        ),
    ])
}

/// Write every `scheduled` entry of the registry's team spec as a persistent
/// timer/service pair for this host; refuse to replace a different existing file
/// without `force`. Enables and starts nothing.
pub fn install_scheduled(options: &InstallOptions) -> Result<Value> {
    let config = crate::restore::RestoreConfig::load(&options.registry)?;
    if config.scheduled.is_empty() {
        return Err(fail(
            "the team spec (restore.json) names no scheduled entries; add a \
             \"scheduled\" list of {name, on_calendar, command} first",
        ));
    }
    let host = crate::subagents::local_hostname()
        .ok_or_else(|| fail("cannot determine this host's name for the units' ConditionHost"))?;
    let mut files = Vec::new();
    let mut timers = Vec::new();
    for entry in &config.scheduled {
        files.extend(rendered_scheduled(entry, &host)?);
        timers.push(format!("agentctl-scheduled-{}.timer", entry.name));
    }
    let (written, unchanged) = write_files(options, &files)?;
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the files",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable --now {}", timers.join(" ")),
        ],
    }))
}

/// The boot unit that restores every team the teams file at
/// `teams_config` names (#1128), rendered, as `(file name, contents)`.
/// It runs the same `restore-teams --config PATH --boot` an operator
/// runs by hand; the Herdr executable each registry uses resolves
/// per registry at restore time, so the unit names none.
pub fn rendered_restore_teams(
    options: &InstallOptions,
    teams_config: &Path,
) -> Result<(PathBuf, String)> {
    let agentctl = unit_path("agentctl", &options.agentctl)?;
    let teams_config = unit_path("teams config", teams_config)?;
    Ok((
        PathBuf::from("agent-restore-teams.service"),
        AGENT_RESTORE_TEAMS
            .replace("@AGENTCTL@", &agentctl)
            .replace("@TEAMS_CONFIG@", &teams_config),
    ))
}

/// Write only `agent-restore-teams.service`; refuse to replace a
/// different existing file without `force`. Enables and starts nothing.
pub fn install_restore_teams(options: &InstallOptions, teams_config: &Path) -> Result<Value> {
    let file = rendered_restore_teams(options, teams_config)?;
    let unit = file.0.display().to_string();
    let (written, unchanged) = write_files(options, &[file])?;
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the file",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable {unit}"),
            "loginctl enable-linger \"$USER\"   # once, so the units start at boot without a login",
        ],
    }))
}

/// The boot unit of the recovery shepherd for this registry (#1559
/// Phase 2), rendered, as `(file name, contents)`. It runs
/// `agentctl team shepherd` for the install registry, with
/// `--config PATH` (judged read-only teams) when a teams file is
/// given. The unit deliberately has no ordering on restore or Herdr:
/// it starts in parallel and monitors them.
pub fn rendered_shepherd(
    options: &InstallOptions,
    wrapper: Option<&Path>,
    state_dir: Option<&Path>,
) -> Result<(PathBuf, String)> {
    let agentctl = unit_path("agentctl", &options.agentctl)?;
    let registry = unit_path("registry", &options.registry)?;
    let herdr = unit_path("herdr", &options.herdr)?;
    // Per-registry unit name (like the tab-hygiene pair), so two
    // teams on one host never overwrite each other's unit.
    let key = crate::restore::team_key(&options.registry);
    let name = format!("agentctl-shepherd-{}.service", &key[..12]);
    // The unit names the exact wrapper the install smoked, so boot
    // judgement never silently uses a different one (S9).
    let wrapper_arg = match wrapper {
        Some(path) => format!(
            " --run-agent-prompt {}",
            unit_path("run-agent-prompt", path)?
        ),
        None => String::new(),
    };
    let state_arg = match state_dir {
        Some(path) => format!(" --state-dir {}", unit_path("state dir", path)?),
        None => String::new(),
    };
    Ok((
        PathBuf::from(name),
        SHEPHERD
            .replace("@AGENTCTL@", &agentctl)
            .replace("@REGISTRY@", &registry)
            .replace("@HERDR@", &herdr)
            .replace("@WRAPPER_ARG@", &wrapper_arg)
            .replace("@STATE_ARG@", &state_arg),
    ))
}

/// Write only this registry's `agentctl-shepherd-<key>.service`;
/// refuse to replace a different existing file without `force`.
/// Enables and starts nothing: the operator enables it deliberately.
pub fn install_shepherd(
    options: &InstallOptions,
    wrapper: Option<&Path>,
    state_dir: Option<&Path>,
) -> Result<Value> {
    let file = rendered_shepherd(options, wrapper, state_dir)?;
    let unit = file.0.display().to_string();
    let (written, unchanged) = write_files(options, &[file])?;
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the file",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable {unit}"),
            "loginctl enable-linger \"$USER\"   # once, so the units start at boot without a login",
        ],
    }))
}

/// The unit base name for one registry's tab-hygiene pair (#1971 cold
/// review): named per registry, so two registries on one host never
/// collide on one pair. The suffix is the first twelve hex digits of
/// the SHA-256 of the registry's canonicalised path, so the same
/// registry reached through a symlink gets the same pair, and distinct
/// registries get distinct pairs.
pub(crate) fn tab_hygiene_unit_base(registry: &Path) -> String {
    use sha2::{Digest, Sha256};
    let canonical = fs::canonicalize(registry).unwrap_or_else(|_| registry.to_path_buf());
    let digest = Sha256::digest(canonical.display().to_string().as_bytes());
    let suffix: String = digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("agentctl-tab-hygiene-{suffix}")
}

/// The tab-hygiene timer/service pair (#1971), rendered on the host named
/// `host`, as `(relative path, contents)` for the service, then the timer.
/// The service runs `agentctl tabs --apply` for this registry; the timer
/// fires it shortly after boot and then every five minutes.
pub fn rendered_tab_hygiene(
    options: &InstallOptions,
    host: &str,
) -> Result<Vec<(PathBuf, String)>> {
    let host = scheduled_host(host)?;
    let agentctl = unit_path("agentctl", &options.agentctl)?;
    let herdr = unit_path("herdr", &options.herdr)?;
    let registry = unit_path("registry", &options.registry)?;
    let base = tab_hygiene_unit_base(&options.registry);
    let render = |template: &str| {
        template
            .replace("@AGENTCTL@", &agentctl)
            .replace("@HERDR@", &herdr)
            .replace("@REGISTRY@", &registry)
            .replace("@HOST@", &host)
            .replace("@UNIT@", &base)
    };
    Ok(vec![
        (
            PathBuf::from(format!("{base}.service")),
            render(TAB_HYGIENE_SERVICE),
        ),
        (
            PathBuf::from(format!("{base}.timer")),
            render(TAB_HYGIENE_TIMER),
        ),
    ])
}

/// Write only the tab-hygiene timer/service pair for this registry;
/// refuse to replace a different existing file without `force`. Enables
/// and starts nothing: the operator enables the timer deliberately, so
/// scheduled closes start only on an opted-in team (#1971).
pub fn install_tab_hygiene(options: &InstallOptions) -> Result<Value> {
    let host = crate::subagents::local_hostname()
        .ok_or_else(|| fail("cannot determine this host's name for the units' ConditionHost"))?;
    let files = rendered_tab_hygiene(options, &host)?;
    let timer = files[1].0.display().to_string();
    let (written, unchanged) = write_files(options, &files)?;
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the files",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable --now {timer}"),
        ],
    }))
}

/// Write only the unit of the headless agent `name`; refuse to replace a different existing
/// file without `force`. Enables and starts nothing.
pub fn install_headless(
    options: &InstallOptions,
    name: &str,
    unit: &HeadlessUnit,
) -> Result<Value> {
    let file = rendered_headless(options, name, unit)?;
    let unit = file.0.display().to_string();
    let (written, unchanged) = write_files(options, &[file])?;
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review the file",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable --now {unit}"),
            format!("agentctl --registry {} tail {name} --follow", options.registry.display()),
        ],
    }))
}

/// The registry a unit's contents provably name, or `None` when they do
/// not prove one (#2622 agentctl-unit-names-collide-across-registries).
///
/// Only the direct shape every registry template here renders counts:
/// one effective `ExecStart` whose second word is `--registry` (or
/// `--registry=VALUE`), no second `--registry` word, and an absolute
/// value once `%%` is undone, with no lone `%` specifier and no `$`.
/// Argv is never scanned for `--registry` anywhere else, because in a
/// scheduled command a later word can be an option value or positional
/// text; a `sh -c` wrapper, a specifier path, several `ExecStart`
/// lines, and a hand-written order are unproven, never guessed. An
/// `@` prefix is unproven too: systemd passes the second word as
/// argv[0], so it is no option at all.
fn direct_registry(contents: &str) -> Option<PathBuf> {
    let parsed = crate::services::unit::UnitText::parse(contents);
    let commands = parsed.effective("Service", "ExecStart");
    let [command] = commands.as_slice() else {
        return None;
    };
    let command = crate::services::unit::ExecCommand::parse(command).ok()?;
    if command.prefix.contains('@') {
        return None;
    }
    let (value, rest) = match command.argv.get(1)?.as_str() {
        "--registry" => (command.argv.get(2)?.as_str(), &command.argv[3..]),
        token => (token.strip_prefix("--registry=")?, &command.argv[2..]),
    };
    if value.contains('$')
        || rest
            .iter()
            .any(|token| token == "--registry" || token.starts_with("--registry="))
    {
        return None;
    }
    // `%%` is the only escape `unit_path` emits; a lone `%` is a
    // specifier this guard does not resolve.
    let mut path = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if character == '%' && characters.next() != Some('%') {
            return None;
        }
        path.push(character);
    }
    let path = PathBuf::from(path);
    path.is_absolute().then_some(path)
}

/// Write `files` under `options.dest`, returning the paths written and those already current.
///
/// Every file is classified before any is written, so a refusal writes
/// none of the set. A file that exists but could not be read is never
/// replaced, and neither is a unit whose contents provably name a
/// different registry than the new contents name (#2622
/// agentctl-unit-names-collide-across-registries): `force` overrides
/// neither, and a dry run refuses the same way, so it never promises a
/// write the real run refuses. Contents are compared to contents, not
/// to `options.registry`, so a scheduled command may legitimately
/// name a registry and a file naming none (herdr-server,
/// restore-teams, a drop-in, a timer) stays under the ordinary
/// conflict rule — `force` remains the recovery tool for a corrupted
/// unit of unproven ownership.
pub(crate) fn write_files(
    options: &InstallOptions,
    files: &[(PathBuf, String)],
) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
    if !options.dest.is_absolute() {
        return Err(fail(format!(
            "unit destination must be an absolute directory: {}",
            options.dest.display()
        )));
    }
    let mut written = Vec::new();
    let mut unchanged = Vec::new();
    let mut conflicts = Vec::new();
    let mut refusals = Vec::new();
    for (relative, contents) in files {
        let path = options.dest.join(relative);
        match fs::read_to_string(&path) {
            Ok(existing) if existing == *contents => unchanged.push(path),
            Ok(existing) => match (direct_registry(&existing), direct_registry(contents)) {
                (Some(existing_registry), Some(new_registry))
                    if crate::services::discover::registry_identity(&existing_registry)
                        != crate::services::discover::registry_identity(&new_registry) =>
                {
                    refusals.push(format!(
                        "{} names registry {}, not {}; --force does not override another \
                             registry's unit: leave it in place, choose another agent or \
                             bridge name where that applies, or remove that team's unit \
                             deliberately",
                        path.display(),
                        existing_registry.display(),
                        new_registry.display()
                    ));
                }
                _ if options.force => written.push(path),
                _ => conflicts.push(path),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => written.push(path),
            Err(error) => refusals.push(format!(
                "{} could not be read ({error}), so it will not be replaced, --force \
                 included; inspect or remove it deliberately",
                path.display()
            )),
        }
    }
    if !refusals.is_empty() {
        return Err(fail(refusals.join("; ")));
    }
    if !conflicts.is_empty() {
        return Err(fail(format!(
            "these files exist with different contents; inspect them, then rerun with --force: {}",
            conflicts
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    if !options.dry_run {
        for (relative, contents) in files {
            let path = options.dest.join(relative);
            if !written.contains(&path) {
                continue;
            }
            let directory = path.parent().expect("unit file has a directory");
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o755)
                .create(directory)
                .map_err(|error| fail(format!("cannot create {}: {error}", directory.display())))?;
            let temporary = directory.join(format!(
                ".{}.agentctl-install",
                path.file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("unit")
            ));
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o644)
                .open(&temporary)
                .map_err(|error| fail(format!("cannot write {}: {error}", temporary.display())))?;
            file.write_all(contents.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|error| fail(format!("cannot write {}: {error}", temporary.display())))?;
            fs::rename(&temporary, &path)
                .map_err(|error| fail(format!("cannot install {}: {error}", path.display())))?;
        }
    }
    Ok((written, unchanged))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(dest: &Path) -> InstallOptions {
        InstallOptions {
            dest: dest.to_owned(),
            agentctl: PathBuf::from("/opt/agentctl/bin/agentctl"),
            herdr: PathBuf::from("/home/owner/bin/herdr"),
            registry: PathBuf::from("/home/owner/project/.agentctl"),
            bridge_unit: Some("chat-bridge.service".to_owned()),
            dry_run: false,
            force: false,
        }
    }

    fn for_registry(dest: &Path, registry: &Path) -> InstallOptions {
        InstallOptions {
            registry: registry.to_owned(),
            ..options(dest)
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let path =
            std::env::temp_dir().join(format!("agentctl-units-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        path
    }

    #[test]
    fn tab_hygiene_pair_runs_tabs_apply_on_a_timer_and_is_written_alone() {
        // #1971: the opt-in pair is the scheduled form of the hygiene
        // pass — it names this registry and no other, fires shortly
        // after boot and every five minutes, and is host-bound.
        let dest = scratch("tab-hygiene");
        let files = rendered_tab_hygiene(&options(&dest), "host-one.example").unwrap();
        let names: Vec<String> = files
            .iter()
            .map(|(name, _)| name.display().to_string())
            .collect();
        // Per-registry names (#1971 cold review): the pair for this
        // registry, and a different pair for another registry.
        assert_eq!(names.len(), 2);
        assert!(
            names[0].starts_with("agentctl-tab-hygiene-") && names[0].ends_with(".service"),
            "{names:?}"
        );
        assert!(
            names[1].starts_with("agentctl-tab-hygiene-") && names[1].ends_with(".timer"),
            "{names:?}"
        );
        let mut other = options(&dest);
        other.registry = PathBuf::from("/home/owner/other/.agentctl");
        let other_files = rendered_tab_hygiene(&other, "host-one.example").unwrap();
        assert_ne!(other_files[0].0, files[0].0);
        let service = &files[0].1;
        assert!(
            service.contains(
                "ExecStart=/opt/agentctl/bin/agentctl --registry /home/owner/project/.agentctl --herdr-bin /home/owner/bin/herdr tabs --apply\n"
            ),
            "{service}"
        );
        assert!(
            service.contains("ConditionHost=host-one.example\n"),
            "{service}"
        );
        assert!(service.contains("TimeoutStartSec=5min\n"), "{service}");
        let timer = &files[1].1;
        assert!(timer.contains("OnBootSec=2min\n"), "{timer}");
        assert!(timer.contains("OnUnitActiveSec=5min\n"), "{timer}");
        assert!(timer.contains(&format!("Unit={}\n", names[0])), "{timer}");
        assert!(!timer.contains("Persistent"), "{timer}");
        assert!(!service.contains('@') && !timer.contains('@'));
        assert!(rendered_tab_hygiene(&options(&dest), "bad host").is_err());
        let report = install_tab_hygiene(&options(&dest)).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 2);
        assert!(dest.join(&names[1]).exists());
        assert!(!dest.join("agent-watch.service").exists());
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn headless_unit_keeps_the_launcher_and_names_the_real_binary_in_a_comment() {
        use std::os::unix::fs::PermissionsExt;
        let dest = scratch("headless-resolve");
        let real = fs::canonicalize("/bin/true").unwrap();
        let launcher = dest.join("claude");
        fs::create_dir_all(&dest).unwrap();
        fs::write(
            &launcher,
            format!("#!/bin/sh\nexec {} \"$@\"\n", real.display()),
        )
        .unwrap();
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755)).unwrap();
        let unit = HeadlessUnit {
            claude: Some(launcher.clone()),
            environment: Vec::new(),
        };
        let (_, contents) = rendered_headless(&options(&dest), "coordinator", &unit).unwrap();
        // The launcher stays in ExecStart so its env setup runs; the real
        // binary appears only in the comment.
        assert!(
            contents.contains(&format!("--claude-bin {}\n", launcher.display())),
            "{contents}"
        );
        assert!(
            contents.contains(&format!("it execs {}", real.display())),
            "{contents}"
        );
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn headless_unit_runs_the_wrapper_and_is_written_alone() {
        let dest = scratch("headless");
        let unit = HeadlessUnit {
            claude: Some(PathBuf::from("/home/owner/bin/claude")),
            environment: vec![
                ("PATH".to_owned(), "/home/owner/bin:/usr/bin".to_owned()),
                ("BAD".to_owned(), "a\"b".to_owned()),
                ("PCT".to_owned(), "50%$x".to_owned()),
            ],
        };
        let (name, contents) = rendered_headless(&options(&dest), "coordinator", &unit).unwrap();
        assert_eq!(name, PathBuf::from("agentctl-headless-coordinator.service"));
        assert!(contents.contains(
            "ExecStart=/opt/agentctl/bin/agentctl --registry /home/owner/project/.agentctl run-headless coordinator --claude-bin /home/owner/bin/claude\n"
        ), "{contents}");
        assert!(
            contents.contains("Environment=\"PATH=/home/owner/bin:/usr/bin\"\n"),
            "{contents}"
        );
        assert!(
            contents.contains("Environment=\"PCT=50%%$$x\"\n"),
            "{contents}"
        );
        assert!(!contents.contains("BAD"), "{contents}");
        assert!(contents.contains("Restart=on-failure"));
        assert!(!contents.contains('@'), "{contents}");
        let bare = rendered_headless(&options(&dest), "coordinator", &HeadlessUnit::default())
            .unwrap()
            .1;
        assert!(bare.contains("run-headless coordinator\n"), "{bare}");
        assert!(!bare.contains("Environment="), "{bare}");
        assert!(rendered_headless(&options(&dest), "../x", &unit).is_err());
        let report = install_headless(&options(&dest), "coordinator", &unit).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);
        assert!(!dest.join("agent-watch.service").exists());
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn bridge_unit_is_persistent_and_written_alone() {
        let dest = scratch("bridge");
        let (name, contents) = rendered_bridge(&options(&dest), "coordinator").unwrap();
        assert_eq!(name, PathBuf::from("agentctl-bridge-coordinator.service"));
        assert!(
            contents.contains(
                "ExecStart=/opt/agentctl/bin/agentctl --registry /home/owner/project/.agentctl \
             chat run --bridge-state /home/owner/project/.agentctl/bridges/coordinator\n"
            ),
            "{contents}"
        );
        assert!(
            contents.contains("After=herdr-server.service"),
            "{contents}"
        );
        assert!(contents.contains("Restart=on-failure"), "{contents}");
        assert!(contents.contains("WantedBy=default.target"), "{contents}");
        assert!(!contents.contains('@'), "{contents}");
        assert!(rendered_bridge(&options(&dest), "../x").is_err());
        let report = install_bridge(&options(&dest), "coordinator").unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);
        assert!(dest.join("agentctl-bridge-coordinator.service").is_file());
        assert!(!dest.join("agent-watch.service").exists());
        let _ = fs::remove_dir_all(&dest);
    }

    fn scheduled(name: &str, on_calendar: &str, command: &[&str]) -> crate::restore::ScheduledUnit {
        crate::restore::ScheduledUnit {
            unknown: Default::default(),
            name: name.to_owned(),
            on_calendar: on_calendar.to_owned(),
            command: command.iter().map(|item| item.to_string()).collect(),
            timeout_start_seconds: None,
            environment: Default::default(),
            after: Vec::new(),
            success_exit_status: Vec::new(),
        }
    }

    #[test]
    fn scheduled_pair_is_persistent_host_bound_and_fully_rendered() {
        let entry = scheduled(
            "nightly-backup",
            "Mon 06:00",
            &["/home/owner/bin/backup", "--quiet", "50%"],
        );
        let files = rendered_scheduled(&entry, "host-one.example").unwrap();
        let names = files
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "agentctl-scheduled-nightly-backup.service",
                "agentctl-scheduled-nightly-backup.timer"
            ]
        );
        let (service, timer) = (&files[0].1, &files[1].1);
        assert!(
            service.contains("ConditionHost=host-one.example\n"),
            "{service}"
        );
        assert!(
            service.contains("ExecStart=/home/owner/bin/backup --quiet 50%%\n"),
            "{service}"
        );
        assert!(service.contains("Type=oneshot"), "{service}");
        assert!(
            timer.contains("ConditionHost=host-one.example\n"),
            "{timer}"
        );
        assert!(timer.contains("OnCalendar=Mon 06:00\n"), "{timer}");
        assert!(
            timer.contains("Unit=agentctl-scheduled-nightly-backup.service\n"),
            "{timer}"
        );
        assert!(timer.contains("Persistent=true\n"), "{timer}");
        assert!(timer.contains("WantedBy=timers.target\n"), "{timer}");
        for (_, contents) in &files {
            assert!(!contents.contains('@'), "{contents}");
        }
    }

    #[test]
    fn scheduled_turnover_entry_renders_timezone_timeout_environment_and_ordering() {
        // #1220: the 05:30 ET daily turnover entry.
        let mut entry = scheduled(
            "turnover",
            "*-*-* 05:30:00 America/New_York",
            &["/home/owner/bin/agentctl", "services", "turnover"],
        );
        entry.timeout_start_seconds = Some(7200);
        entry.environment = [
            (
                "PATH".to_owned(),
                "/home/owner/bin:/usr/bin:/bin".to_owned(),
            ),
            ("HOME".to_owned(), "/home/owner".to_owned()),
            ("AGENTCTL_AGENT".to_owned(), "turnover-timer".to_owned()),
        ]
        .into_iter()
        .collect();
        entry.after = vec!["au-mirror-sync.service".to_owned()];
        entry.success_exit_status = vec![0, 74];
        let files = rendered_scheduled(&entry, "host-one").unwrap();
        let (service, timer) = (&files[0].1, &files[1].1);
        assert!(
            timer.contains("OnCalendar=*-*-* 05:30:00 America/New_York\n"),
            "{timer}"
        );
        assert!(
            service.contains("After=au-mirror-sync.service\n"),
            "{service}"
        );
        assert!(service.contains("TimeoutStartSec=7200\n"), "{service}");
        assert!(
            service.contains("Environment=\"PATH=/home/owner/bin:/usr/bin:/bin\"\n"),
            "{service}"
        );
        assert!(
            service.contains("Environment=\"HOME=/home/owner\"\n"),
            "{service}"
        );
        assert!(
            service.contains("Environment=\"AGENTCTL_AGENT=turnover-timer\"\n"),
            "{service}"
        );
        assert!(service.contains("SuccessExitStatus=0 74\n"), "{service}");
        for (_, contents) in &files {
            assert!(!contents.contains('@'), "{contents}");
        }
    }

    #[test]
    fn scheduled_rendering_refuses_unrenderable_entries() {
        for entry in [
            scheduled("Bad Name", "daily", &["/bin/true"]),
            scheduled("ok", "daily; rm -rf /", &["/bin/true"]),
            scheduled("ok", "daily", &["true"]),
            scheduled("ok", "daily", &[]),
            scheduled("ok", "daily", &["/bin/echo", "two words"]),
            scheduled("ok", "daily", &["/bin/echo", "$HOME"]),
        ] {
            assert!(rendered_scheduled(&entry, "host-one").is_err(), "{entry:?}");
        }
        assert!(rendered_scheduled(&scheduled("ok", "daily", &["/bin/true"]), "bad host").is_err());
    }

    #[test]
    fn install_scheduled_writes_every_spec_pair_and_nothing_else() {
        let dest = scratch("scheduled");
        let registry = dest.join("registry");
        fs::create_dir_all(&registry).unwrap();
        let mut chosen = options(&dest);
        chosen.registry = registry.clone();
        // Without a spec entry there is nothing to write, and that is said out loud.
        assert!(install_scheduled(&chosen).is_err());
        fs::write(
            registry.join("restore.json"),
            r#"{"schema": "agentctl-restore/v1", "scheduled": [
                {"name": "nightly-backup", "on_calendar": "daily", "command": ["/home/owner/bin/backup"]},
                {"name": "hourly-tick", "on_calendar": "hourly", "command": ["/home/owner/bin/tick"]}
            ]}"#,
        )
        .unwrap();
        let host = crate::subagents::local_hostname().unwrap();
        let report = install_scheduled(&chosen).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 4);
        for name in [
            "agentctl-scheduled-nightly-backup.service",
            "agentctl-scheduled-nightly-backup.timer",
            "agentctl-scheduled-hourly-tick.service",
            "agentctl-scheduled-hourly-tick.timer",
        ] {
            assert!(dest.join(name).is_file(), "{name}");
        }
        assert!(!dest.join("agent-watch.service").exists());
        let timer = fs::read_to_string(dest.join("agentctl-scheduled-hourly-tick.timer")).unwrap();
        assert!(
            timer.contains(&format!("ConditionHost={host}\n")),
            "{timer}"
        );
        assert!(
            report["next_steps"][2]
                .as_str()
                .unwrap()
                .contains("enable --now agentctl-scheduled-nightly-backup.timer"),
            "{report}"
        );
        let again = install_scheduled(&chosen).unwrap();
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 4);
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn rendering_fills_every_placeholder_with_absolute_paths() {
        let files = rendered(&options(Path::new("/unused"))).unwrap();
        let names = files
            .iter()
            .map(|(path, _)| path.display().to_string())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "herdr-server.service",
                "agent-restore.service",
                "agent-watch.service",
                "chat-bridge.service.d/zz-agentctl-after-herdr.conf"
            ]
        );
        for (_, contents) in &files {
            assert!(!contents.contains('@'), "{contents}");
        }
        assert!(files[0]
            .1
            .contains("ExecStart=/bin/bash -lc 'exec \"$$0\" server' /home/owner/bin/herdr"));
        assert!(files[0].1.contains("KillMode=process"));
        assert!(files[1].1.contains(
            "ExecStart=/opt/agentctl/bin/agentctl --registry /home/owner/project/.agentctl --herdr-bin /home/owner/bin/herdr restore --boot"
        ));
        assert!(files[1].1.contains("After=herdr-server.service"));
        // A refused boot restore retries bounded and logs to the journal.
        assert!(files[1].1.contains("Restart=on-failure"));
        assert!(files[1].1.contains("StartLimitBurst=5"));
        assert!(files[1].1.contains("StandardError=journal"));
        // Completed-except-refused-lanes (74) is success, never retried.
        assert!(files[1].1.contains("SuccessExitStatus=74"));
        assert!(files[2].1.contains("watch\n"));
        assert!(!files[2].1.contains("After=herdr-server.service"));
        assert!(files[3].1.contains("After=herdr-server.service"));
        assert!(files[3].1.contains("Restart=on-failure"));
        // A crash-looping bridge must not get a higher start burst than its own policy allows.
        assert!(!files[3]
            .1
            .lines()
            .any(|line| line.starts_with("StartLimit")));
    }

    #[test]
    fn unsafe_paths_and_unit_names_are_refused() {
        for (agentctl, bridge) in [
            ("/opt/agent ctl", None),
            ("relative/agentctl", None),
            ("/opt/$HOME/agentctl", None),
            ("/opt/agentctl", Some("--now")),
            ("/opt/agentctl", Some("bridge.timer")),
        ] {
            let mut chosen = options(Path::new("/unused"));
            chosen.agentctl = PathBuf::from(agentctl);
            chosen.bridge_unit = bridge.map(str::to_owned);
            assert!(rendered(&chosen).is_err(), "{agentctl} {bridge:?}");
        }
        let mut percent = options(Path::new("/unused"));
        percent.registry = PathBuf::from("/home/owner/100%/.agentctl");
        assert!(rendered(&percent).unwrap()[1]
            .1
            .contains("/home/owner/100%%/.agentctl"));
    }

    #[test]
    fn install_writes_once_refuses_a_different_file_and_never_enables() {
        let dest = scratch("install");
        let dry = install(&InstallOptions {
            dry_run: true,
            ..options(&dest)
        })
        .unwrap();
        assert_eq!(dry["written"].as_array().unwrap().len(), 4);
        assert!(!dest.exists());
        let first = install(&options(&dest)).unwrap();
        assert_eq!(first["written"].as_array().unwrap().len(), 4);
        assert!(dest
            .join("chat-bridge.service.d/zz-agentctl-after-herdr.conf")
            .is_file());
        let again = install(&options(&dest)).unwrap();
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 4);
        fs::write(dest.join("agent-watch.service"), "# edited by hand\n").unwrap();
        assert!(install(&options(&dest)).is_err());
        assert_eq!(
            fs::read_to_string(dest.join("agent-watch.service")).unwrap(),
            "# edited by hand\n"
        );
        let forced = install(&InstallOptions {
            force: true,
            ..options(&dest)
        })
        .unwrap();
        assert_eq!(forced["written"].as_array().unwrap().len(), 1);
        assert!(forced["next_steps"][2]
            .as_str()
            .unwrap()
            .starts_with("systemctl --user enable"));
        fs::remove_dir_all(&dest).unwrap();
    }

    #[test]
    fn restore_teams_unit_runs_the_host_command_and_is_written_alone() {
        let dest = scratch("restore-teams");
        let config = PathBuf::from("/home/owner/.config/agentctl/teams.json");
        let (name, contents) = rendered_restore_teams(&options(&dest), &config).unwrap();
        assert_eq!(name, PathBuf::from("agent-restore-teams.service"));
        assert!(
            contents.contains(
                "ExecStart=/opt/agentctl/bin/agentctl restore-teams --config \
                 /home/owner/.config/agentctl/teams.json --boot\n"
            ),
            "{contents}"
        );
        assert!(
            contents.contains("Requires=herdr-server.service"),
            "{contents}"
        );
        assert!(
            contents.contains("After=herdr-server.service"),
            "{contents}"
        );
        assert!(contents.contains("Type=oneshot"), "{contents}");
        assert!(contents.contains("Restart=on-failure"), "{contents}");
        assert!(contents.contains("RestartSec=60"), "{contents}");
        assert!(contents.contains("StartLimitBurst=5"), "{contents}");
        assert!(
            contents.contains("StartLimitIntervalSec=1800"),
            "{contents}"
        );
        assert!(contents.contains("TimeoutStartSec=1800"), "{contents}");
        // A run that finished with refused lanes is a success systemd
        // must not retry; only 75 (retry later) restarts.
        assert!(contents.contains("SuccessExitStatus=74"), "{contents}");
        assert!(contents.contains("StandardOutput=journal"), "{contents}");
        assert!(contents.contains("StandardError=journal"), "{contents}");
        assert!(!contents.contains('@'), "{contents}");
        assert!(rendered_restore_teams(&options(&dest), Path::new("relative.json")).is_err());
        let report = install_restore_teams(&options(&dest), &config).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);
        assert!(dest.join("agent-restore-teams.service").is_file());
        assert!(!dest.join("agent-restore.service").exists());
        assert!(!dest.join("agent-watch.service").exists());
        assert!(report["next_steps"][2]
            .as_str()
            .unwrap()
            .contains("enable agent-restore-teams.service"));
        let again = install_restore_teams(&options(&dest), &config).unwrap();
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 1);
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn another_registrys_rendered_headless_unit_is_refused() {
        // #2622: the second team is refused by name, with or without
        // force and on a dry run too, and the first team's unit keeps
        // its bytes. The automatic headless start writes through this
        // same path with force set.
        let dest = scratch("other-registry-headless");
        let first = dest.join("team-a/.agentctl");
        let second = dest.join("team-b/.agentctl");
        install_headless(
            &for_registry(&dest, &first),
            "coordinator",
            &HeadlessUnit::default(),
        )
        .unwrap();
        let path = dest.join("agentctl-headless-coordinator.service");
        let before = fs::read(&path).unwrap();
        for (force, dry_run) in [(true, false), (false, false), (true, true)] {
            let mut chosen = for_registry(&dest, &second);
            chosen.force = force;
            chosen.dry_run = dry_run;
            let error = install_headless(&chosen, "coordinator", &HeadlessUnit::default())
                .unwrap_err()
                .to_string();
            assert!(error.contains(&path.display().to_string()), "{error}");
            assert!(error.contains(&first.display().to_string()), "{error}");
            assert!(error.contains(&second.display().to_string()), "{error}");
            assert!(
                error.contains("--force does not override another registry's unit"),
                "{error}"
            );
            assert!(!error.contains("rerun with --force"), "{error}");
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn another_registrys_watch_unit_refuses_the_whole_set() {
        // #2622: classification is all-or-nothing, so a refused watch
        // unit leaves neither the server nor the restore unit behind.
        let dest = scratch("other-registry-set");
        let first = dest.join("team-a/.agentctl");
        let second = dest.join("team-b/.agentctl");
        let files = rendered(&for_registry(&dest, &first)).unwrap();
        let watch = &files
            .iter()
            .find(|(name, _)| name.as_path() == Path::new("agent-watch.service"))
            .unwrap()
            .1;
        fs::create_dir_all(&dest).unwrap();
        fs::write(dest.join("agent-watch.service"), watch).unwrap();
        let mut chosen = for_registry(&dest, &second);
        chosen.force = true;
        let error = install(&chosen).unwrap_err().to_string();
        assert!(
            error.contains(&dest.join("agent-watch.service").display().to_string()),
            "{error}"
        );
        assert!(error.contains(&first.display().to_string()), "{error}");
        assert!(error.contains(&second.display().to_string()), "{error}");
        assert!(!dest.join("herdr-server.service").exists());
        assert!(!dest.join("agent-restore.service").exists());
        assert!(!dest.join("chat-bridge.service.d").exists());
        assert_eq!(
            fs::read_to_string(dest.join("agent-watch.service")).unwrap(),
            *watch
        );
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn the_same_registry_still_conflicts_and_is_written_with_force() {
        // #2622: a differing unit of the same registry keeps today's
        // rule, a symlinked spelling of it is the same registry, and a
        // `%` in the registry path survives the `%%` round trip.
        let dest = scratch("same-registry");
        let registry = dest.join("real/.agentctl");
        fs::create_dir_all(&registry).unwrap();
        install_headless(
            &for_registry(&dest, &registry),
            "coordinator",
            &HeadlessUnit::default(),
        )
        .unwrap();
        let mut changed = for_registry(&dest, &registry);
        changed.agentctl = PathBuf::from("/opt/agentctl/bin/agentctl-next");
        let error = install_headless(&changed, "coordinator", &HeadlessUnit::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains("rerun with --force"), "{error}");
        changed.force = true;
        let report = install_headless(&changed, "coordinator", &HeadlessUnit::default()).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);
        changed.force = false;
        let again = install_headless(&changed, "coordinator", &HeadlessUnit::default()).unwrap();
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 1);

        std::os::unix::fs::symlink(dest.join("real"), dest.join("link")).unwrap();
        let mut linked = for_registry(&dest, &dest.join("link/.agentctl"));
        linked.agentctl = changed.agentctl.clone();
        let error = install_headless(&linked, "coordinator", &HeadlessUnit::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains("rerun with --force"), "{error}");
        linked.force = true;
        let report = install_headless(&linked, "coordinator", &HeadlessUnit::default()).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);

        let percent = dest.join("100%/.agentctl");
        install_headless(
            &for_registry(&dest, &percent),
            "percent",
            &HeadlessUnit::default(),
        )
        .unwrap();
        let mut changed = for_registry(&dest, &percent);
        changed.agentctl = PathBuf::from("/opt/agentctl/bin/agentctl-next");
        changed.force = true;
        let report = install_headless(&changed, "percent", &HeadlessUnit::default()).unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);
        assert_eq!(
            direct_registry(
                &fs::read_to_string(dest.join("agentctl-headless-percent.service")).unwrap()
            ),
            Some(percent)
        );
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn direct_registry_reads_only_the_rendered_shape() {
        // #2622: quoted words, a continuation, a reset before the real
        // line, the `=` form, and a failure prefix are provable; a
        // wrapper, a specifier, several commands, a later or second
        // `--registry`, and a computed or relative value are not.
        let registry = PathBuf::from("/home/owner/project/.agentctl");
        for contents in [
            "[Service]\nExecStart=/opt/agentctl --registry /home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=\"/opt/agentctl\" \"--registry\" \
             \"/home/owner/project/.agentctl\" watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry \\\n    \
             /home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry /home/owner/other/.agentctl watch\n\
             ExecStart=\n\
             ExecStart=/opt/agentctl --registry /home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry=/home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=-/opt/agentctl --registry /home/owner/project/.agentctl watch\n",
        ] {
            assert_eq!(
                direct_registry(contents),
                Some(registry.clone()),
                "{contents}"
            );
        }
        for contents in [
            "[Service]\nExecStart=/bin/sh -c 'exec /opt/agentctl --registry \
             /home/owner/project/.agentctl watch'\n",
            "[Service]\nExecStart=/opt/agentctl --registry %h/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry /home/owner/project/.agentctl watch\n\
             ExecStart=/opt/agentctl --registry /home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --herdr-bin /home/owner/bin/herdr \
             --registry /home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry /home/owner/project/.agentctl \
             --registry /home/owner/other/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry /home/$USER/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry .agentctl watch\n",
            "[Service]\nExecStart=@/opt/agentctl --registry /home/owner/project/.agentctl watch\n",
            "[Service]\nExecStart=/opt/agentctl --registry\n",
            "[Service]\nExecStart=/opt/agentctl --registry= watch\n",
            "[Timer]\nOnCalendar=daily\n",
        ] {
            assert_eq!(direct_registry(contents), None, "{contents}");
        }
    }

    #[test]
    fn a_unit_that_could_not_be_read_is_not_replaced() {
        // #2622: a non-UTF-8 unit is refused, force included, and its
        // bytes survive; it was "write it" before.
        let dest = scratch("unreadable-unit");
        fs::create_dir_all(&dest).unwrap();
        let path = dest.join("agentctl-headless-coordinator.service");
        let before = b"\xff\xfe not utf-8\n".to_vec();
        fs::write(&path, &before).unwrap();
        let mut chosen = options(&dest);
        chosen.force = true;
        let error = install_headless(&chosen, "coordinator", &HeadlessUnit::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains(&path.display().to_string()), "{error}");
        assert!(error.contains("could not be read"), "{error}");
        assert!(!error.contains("rerun with --force"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        let _ = fs::remove_dir_all(&dest);
    }
}
