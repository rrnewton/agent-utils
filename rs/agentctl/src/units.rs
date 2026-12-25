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

/// `path` made absolute from `cwd`, with `.` dropped and nothing else
/// folded.
///
/// A `..` stays, because the kernel doesn't fold it lexically either:
/// through `link -> /elsewhere/sub`, `link/../bin/tool` is
/// `/elsewhere/bin/tool`, and popping the link would name a tool the
/// caller never pointed at. The path is never canonicalised for the
/// same reason, and for a sharper one: the engine resolvers these tools
/// ship dispatch on the name they were invoked under, so resolving a
/// symlink here would run the resolver under its own name instead of
/// the tool's. `cwd` is a parameter rather than the process directory,
/// so a test can name one without moving every other test with it.
pub(crate) fn absolute_from(cwd: &Path, path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    if out.as_os_str().is_empty() {
        PathBuf::from("/")
    } else {
        out
    }
}

/// [`absolute_from`] the directory this process stands in, or `None`
/// when `path` is relative and that directory can't be read (it was
/// deleted under the process). An absolute path needs no directory,
/// so it still answers there.
pub(crate) fn absolute_from_current_dir(path: &Path) -> Option<PathBuf> {
    if path.is_absolute() {
        // `cwd` goes unused for an absolute path.
        return Some(absolute_from(Path::new("/"), path));
    }
    std::env::current_dir()
        .ok()
        .map(|cwd| absolute_from(&cwd, path))
}

/// A `PATH` value with every entry made absolute from `cwd`.
///
/// A unit doesn't run where the installing shell stood, and neither
/// does a child agentctl starts in a project directory, so a relative
/// entry copied verbatim names a different directory there — or
/// nothing at all. An empty entry means the current directory, as it
/// does to the shell that wrote it, so it becomes `cwd` itself rather
/// than travelling as a hole the reader fills in.
pub(crate) fn absolute_path_value(cwd: &Path, value: &str) -> String {
    value
        .split(':')
        .map(|entry| absolute_from(cwd, Path::new(entry)).display().to_string())
        .collect::<Vec<_>>()
        .join(":")
}

/// The environment a headless unit takes from the shell that installs
/// or relaunches it, with every path in it made absolute from `cwd`.
///
/// `wrkslots` is the slot manager as agentctl resolved it, never the
/// raw `AGENTCTL_WRKSLOTS_BIN`: the variable may hold a path relative
/// to where this command stands (after any `-C`), and a bare name
/// resolves to nothing at all, since PATH is never consulted for the
/// slot manager. Copying either verbatim would box a detached lane
/// and refuse the same lane under its unit, or quietly run whatever
/// the unit's PATH found. An empty value writes no line, because an
/// empty path made absolute is `cwd`, which is not what an unset
/// variable means.
pub(crate) fn headless_unit_environment(
    cwd: &Path,
    path: Option<&str>,
    claude_config: Option<&str>,
    codex_home: Option<&str>,
    wrkslots: Option<&Path>,
) -> Vec<(String, String)> {
    let mut environment = Vec::new();
    if let Some(path) = path.filter(|path| !path.is_empty()) {
        environment.push(("PATH".to_owned(), absolute_path_value(cwd, path)));
    }
    if let Some(config) = claude_config.filter(|config| !config.is_empty()) {
        environment.push((
            "CLAUDE_CONFIG_DIR".to_owned(),
            absolute_from(cwd, Path::new(config)).display().to_string(),
        ));
    }
    // The rollouts a Codex lane resumes live under CODEX_HOME, so a unit
    // that dropped it would resume from a different home than its start.
    if let Some(home) = codex_home.filter(|home| !home.is_empty()) {
        environment.push((
            "CODEX_HOME".to_owned(),
            absolute_from(cwd, Path::new(home)).display().to_string(),
        ));
    }
    // A unit line is text, so a slot manager whose path isn't UTF-8
    // can't ride along; the variable read this replaces dropped it too.
    if let Some(wrkslots) = wrkslots
        .and_then(Path::to_str)
        .filter(|path| !path.is_empty())
    {
        environment.push(("AGENTCTL_WRKSLOTS_BIN".to_owned(), wrkslots.to_owned()));
    }
    environment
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
    /// Recognised `run-headless` words a relaunch preserved from the
    /// proved unit, in their written form apart from unit escaping.
    pub arguments: Vec<String>,
}

/// Whether a headless launch may keep what a standing unit says
/// (#3328 review).
///
/// A fresh start never may: the name isn't the lane, and a stale unit
/// that pinned Claude Code must not pin the Muse lane somebody starts
/// under that name next. A relaunch is the opposite case, because the
/// caller is often a timer or restore, whose stripped environment
/// knows less about the lane than the unit its start wrote.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum LaunchOrigin {
    /// `start`, which just made the record and rewrites the unit whole.
    Fresh,
    /// A revive, turnover or handback of a record that already stands.
    Relaunch,
}

/// Undo the `%%` and `$$` escaping a rendered unit carries.
///
/// `UnitText::environment` and `ExecCommand::parse` only unquote, so
/// rendering their words as they stand would double both escapes on
/// every relaunch. A lone `%` is a systemd specifier and a lone `$` a
/// variable reference, and agentctl resolves neither here: the caller
/// drops the one unproven environment value, or gives up on a tail it
/// can't account for, rather than rendering a guess.
fn unescape_unit_value(value: &str) -> Option<String> {
    let mut text = String::with_capacity(value.len());
    let mut characters = value.chars();
    while let Some(character) = characters.next() {
        if matches!(character, '%' | '$') && characters.next() != Some(character) {
            return None;
        }
        text.push(character);
    }
    Some(text)
}

/// The harness pin and recognised tail of a proved `run-headless`
/// command, or `None` when the tail isn't clean.
///
/// Only the flags `run-headless` takes count, each singleton once,
/// with `--masked-paths` repeatable as the CLI has it. An unknown
/// flag, a missing or empty value, a computed value, or a harness pin
/// the template can't render makes the whole unit unproven, since
/// dropping one word from a command nobody here understands could
/// change what the rest of it means.
fn preserved_headless_tail(words: &[String]) -> Option<(Option<PathBuf>, Vec<String>)> {
    let mut claude = None;
    let mut arguments = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    let mut at = 0;
    while at < words.len() {
        let word = &words[at];
        let (flag, inline) = match word.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
            _ => (word.as_str(), None),
        };
        match flag {
            "--no-approvals" | "--approval-shared-cgroup" if inline.is_none() => {
                arguments.push(flag.to_owned());
                at += 1;
            }
            "--claude-bin"
            | "--effort"
            | "--reasoning-effort"
            | "--masked-paths"
            | "--tool-preview-lines"
            | "--approval-timeout" => {
                // `--effort` and its alias set the same thing, so the
                // pair of them is as unclean as either one twice.
                let singleton = if flag == "--reasoning-effort" {
                    "--effort"
                } else {
                    flag
                };
                if flag != "--masked-paths" {
                    if seen.contains(&singleton) {
                        return None;
                    }
                    seen.push(singleton);
                }
                let (value, consumed) = match inline {
                    Some(value) => (value, 1),
                    None => (words.get(at + 1)?.as_str(), 2),
                };
                let value = unescape_unit_value(value)?;
                if value.is_empty() || value.chars().any(char::is_control) {
                    return None;
                }
                if flag == "--claude-bin" {
                    let path = PathBuf::from(&value);
                    unit_path("claude", &path).ok()?;
                    claude = Some(path);
                } else if inline.is_some() {
                    arguments.push(format!("{flag}={value}"));
                } else {
                    arguments.push(flag.to_owned());
                    arguments.push(value);
                }
                at += consumed;
            }
            _ => return None,
        }
    }
    Some((claude, arguments))
}

/// What a standing base unit proves for `name` in `registry`: its
/// effective environment, harness pin and recognised tail.
///
/// [`direct_registry`] proves the registry and the one direct
/// `ExecStart`, under the same identity comparison the writer makes,
/// so a symlinked spelling still counts and another registry's unit
/// never does. On top of that the command has to run exactly
/// `run-headless NAME`, with no systemd prefix and an absolute
/// program. The tier table canonicalises the words first, as services
/// discovery does, because a unit somebody wrote by hand may spell the
/// verb `adv ops run-headless` (prefixes included) where a rendered
/// one keeps the old form; a listing or a usage error ran no wrapper,
/// so neither proves anything. A `sh -c` wrapper, a hand-written
/// order, another lane's command or an unreadable environment is
/// unproven rather than guessed at. Drop-ins aren't read at all,
/// which is what leaves them untouched however this comes out.
/// A proved unit's environment, harness pin, and recognised tail.
type PreservedHeadlessUnit = (Vec<(String, String)>, Option<PathBuf>, Vec<String>);

fn preserved_headless_unit(
    contents: &str,
    registry: &Path,
    name: &str,
) -> Option<PreservedHeadlessUnit> {
    if crate::services::discover::registry_identity(&direct_registry(contents)?)
        != crate::services::discover::registry_identity(registry)
    {
        return None;
    }
    let parsed = crate::services::unit::UnitText::parse(contents);
    let commands = parsed.effective("Service", "ExecStart");
    let [command] = commands.as_slice() else {
        return None;
    };
    let command = crate::services::unit::ExecCommand::parse(command).ok()?;
    if !command.prefix.is_empty() || !Path::new(command.argv.first()?).is_absolute() {
        return None;
    }
    let words = crate::cli_tier::canonical_arguments(command.argv.get(1..)?)?;
    let word = |at: usize| words.get(at).map(String::as_str);
    let tail = match word(0) {
        Some("--registry") if word(2) == Some("run-headless") && word(3) == Some(name) => 4,
        Some(token)
            if token.starts_with("--registry=")
                && word(1) == Some("run-headless")
                && word(2) == Some(name) =>
        {
            3
        }
        _ => return None,
    };
    let (claude, arguments) = preserved_headless_tail(words.get(tail..)?)?;
    // One computed value doesn't poison the rest: a `PATH=%h/bin` the
    // operator wrote by hand is dropped, and the caller's PATH then
    // fills the hole below.
    let environment = parsed
        .environment()
        .ok()?
        .into_iter()
        .filter_map(|(key, value)| unescape_unit_value(&value).map(|value| (key, value)))
        .collect();
    Some((environment, claude, arguments))
}

/// The headless unit a launch writes, from `caller` (what
/// [`headless_unit_environment`] took from this process) and, on a
/// relaunch, from the proved base unit at `existing` (#3328 review).
///
/// Relaunches used to force-write the caller's environment with no
/// harness pin, so a revive from a timer erased the `PATH` a start
/// had carried in, along with any manual `--claude-bin`. A proved
/// unit now keeps every environment pair it holds, its pin and its
/// recognised `run-headless` words; the agentctl binary, the registry
/// and the template still come from the current build, which is why
/// this merges into a render rather than leaving the file alone. The
/// caller fills `PATH`, `CLAUDE_CONFIG_DIR` and `CODEX_HOME` only where the unit
/// hasn't got a nonempty one.
///
/// `AGENTCTL_WRKSLOTS_BIN` is the one exception, because a stale copy
/// in the unit would outrank the record and the project's config,
/// which are where the slot manager is supposed to be decided. A
/// manager this caller named explicitly renders; otherwise the line
/// goes, and `run-headless` resolves the recorded pin or the
/// configuration for itself. An unproven unit renders fresh, and the
/// writer still refuses one that names another registry, so a fresh
/// render here can never become a takeover of somebody else's unit.
pub(crate) fn headless_unit_for_launch(
    origin: LaunchOrigin,
    existing: Option<&str>,
    registry: &Path,
    name: &str,
    caller: Vec<(String, String)>,
) -> HeadlessUnit {
    let fresh = |caller: Vec<(String, String)>| HeadlessUnit {
        claude: None,
        environment: caller,
        arguments: Vec::new(),
    };
    if origin == LaunchOrigin::Fresh {
        return fresh(caller);
    }
    let Some((mut environment, claude, arguments)) =
        existing.and_then(|contents| preserved_headless_unit(contents, registry, name))
    else {
        return fresh(caller);
    };
    environment.retain(|(key, _)| key != "AGENTCTL_WRKSLOTS_BIN");
    for key in ["PATH", "CLAUDE_CONFIG_DIR", "CODEX_HOME"] {
        if environment
            .iter()
            .any(|(held, value)| held == key && !value.is_empty())
        {
            continue;
        }
        if let Some((_, value)) = caller
            .iter()
            .find(|(held, value)| held == key && !value.is_empty())
        {
            environment.retain(|(held, _)| held != key);
            environment.push((key.to_owned(), value.clone()));
        }
    }
    environment.extend(
        caller
            .into_iter()
            .filter(|(key, _)| key == "AGENTCTL_WRKSLOTS_BIN"),
    );
    HeadlessUnit {
        claude,
        environment,
        arguments,
    }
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
    // Preserved words go back quoted, with the escapes the reader took
    // out put back in, so a masked path holding a space, a `%` or a
    // `$` reads to systemd exactly as it did before the relaunch.
    let arguments: String = unit
        .arguments
        .iter()
        .map(|word| {
            format!(
                " {}",
                crate::services::unit::quote_word(&word.replace('%', "%%").replace('$', "$$"))
            )
        })
        .collect();
    Ok((
        PathBuf::from(format!("agentctl-headless-{name}.service")),
        HEADLESS
            .replace("@AGENTCTL@", &agentctl)
            .replace("@REGISTRY@", &registry)
            .replace("@ENVIRONMENT@", &environment)
            .replace("@CLAUDE_BIN@", &format!("{claude}{arguments}"))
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
    // The Herdr binary the installer already resolved (#3094
    // bridge-herdr-path): every sibling unit pins it, and the bridge
    // was the one long-running unit left to the user manager's PATH.
    // `--registry` stays the second word, which is the only direct
    // shape `direct_registry` proves.
    let herdr = unit_path("herdr", &options.herdr)?;
    let registry = unit_path("registry", &options.registry)?;
    let state = options.registry.join("bridges").join(name);
    let state = unit_path("bridge state", &state)?;
    Ok((
        PathBuf::from(format!("agentctl-bridge-{name}.service")),
        BRIDGE
            .replace("@AGENTCTL@", &agentctl)
            .replace("@REGISTRY@", &registry)
            .replace("@HERDR@", &herdr)
            .replace("@BRIDGE_STATE@", &state)
            .replace("@NAME@", name),
    ))
}

/// Why a bridge install's report must not stay silent about the
/// destination's services drop-in, when one is there (#3094
/// bridge-herdr-path).
///
/// A refreshed unit runs the command its `zz-agentctl-services.conf`
/// drop-in resets `ExecStart=` to, so writing a fixed base under it
/// changes the restart policy but not the command, and later refreshes
/// keep reading the effective command. Any `ExecStart=` assignment
/// shadows, a bare reset included, though that one leaves the unit
/// with no command at all rather than an old one. The fixed base is
/// still what an apply run writes, because it is what a later drop-in
/// removal should find, while the drop-in itself is never edited here:
/// removing it would drop the services link, the snapshot plugin home
/// and any extra chat flags. A drop-in that cannot be read is named
/// unchecked, never treated as absent. Only the destination directory
/// is looked in, so this warning never claims every systemd drop-in
/// location was searched.
///
/// The wording claims nothing about what this run did, because the
/// same warning rides on a dry run and beside a refusal, where
/// nothing was reinstalled at all.
fn bridge_drop_in_warning(options: &InstallOptions, unit: &str, herdr: &str) -> Option<String> {
    let path = options
        .dest
        .join(format!("{unit}.d"))
        .join(crate::services::refresh::DROP_IN);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            return Some(format!(
                "{} could not be checked ({error}), so whether a services drop-in there \
                 shadows the base command of {unit} is unknown; inspect it before relying \
                 on the base command, and check systemctl --user cat {unit}",
                path.display()
            ));
        }
    };
    let parsed = crate::services::unit::UnitText::parse(&text);
    let shadows = parsed
        .assignments
        .iter()
        .any(|assignment| assignment.section == "Service" && assignment.key == "ExecStart");
    if !shadows {
        return None;
    }
    // A bare reset with nothing after it shadows just as completely,
    // and it is the worse case: systemd has no command for the unit at
    // all. Saying the bridge keeps running the drop-in command there
    // would send an operator looking for a command that does not exist.
    if parsed.effective("Service", "ExecStart").is_empty() {
        return Some(format!(
            "{} resets ExecStart= and puts no command after it, so it shadows the base \
             command of {unit} and leaves the unit with no command to run. A fixed base \
             carries RestartPreventExitStatus=78, but it alone cannot supply the command \
             this drop-in cleared, whatever this run wrote. Restore the drop-in's \
             ExecStart= command with --herdr-bin {herdr} after --registry, or remove that \
             reset line alone, then systemctl --user daemon-reload, systemctl --user \
             restart {unit}, and check systemctl --user cat {unit} plus chat health. Do \
             not remove the drop-in itself, because the base would lose the services link, \
             the snapshot plugin home and any extra chat flags",
            path.display()
        ));
    }
    Some(format!(
        "{} sets ExecStart=, so it shadows the base command of {unit}. A fixed base \
         carries RestartPreventExitStatus=78, but it alone does not change the command \
         that runs, whatever this run wrote: the bridge keeps running the drop-in \
         command, and refresh preserves that command rather than inventing arguments. \
         Migrate the one command that runs: make sure its ExecStart= carries --herdr-bin \
         {herdr} after --registry (insert it when it is missing), then systemctl --user \
         daemon-reload, systemctl --user restart {unit}, and check systemctl --user cat \
         {unit} plus chat health. Do not remove the drop-in, because the base would lose \
         the services link, the snapshot plugin home and any extra chat flags",
        path.display()
    ))
}

/// Write only the unit of the chat bridge `name`; refuse to replace a different existing
/// file without `force`. Enables and starts nothing. A services
/// drop-in in the destination that shadows the base command, or one
/// that could not be checked, is named under `warnings` on a dry run
/// too (#3094 bridge-herdr-path), and beside a refusal, so no run
/// leaves the operator believing the base alone migrated the bridge.
pub fn install_bridge(options: &InstallOptions, name: &str) -> Result<Value> {
    let file = rendered_bridge(options, name)?;
    let unit = file.0.display().to_string();
    let herdr = unit_path("herdr", &options.herdr)?;
    let warning = bridge_drop_in_warning(options, &unit, &herdr);
    let (written, unchanged) = match write_files(options, &[file]) {
        Ok(written) => written,
        Err(error) => {
            return Err(match &warning {
                Some(warning) => fail(format!("{error}; warning: {warning}")),
                None => error,
            });
        }
    };
    Ok(json!({
        "dry_run": options.dry_run,
        "written": written,
        "unchanged": unchanged,
        "warnings": warning.into_iter().collect::<Vec<_>>(),
        "next_steps": [
            "review the file",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable --now {unit}"),
        ],
    }))
}

/// One argument of a scheduled command as systemd takes it literally in an
/// `ExecStart=` line: no quotes, backslash, control character, `$`, `;`, or
/// backtick, and no white space but a plain space, which double quotes group
/// (#3072: turnover's `--notify` value is one argument holding a command, so
/// refusing its spaces made the designed notify unrenderable and left a host
/// script as the only way to name it); `%` is escaped as `%%`.
fn scheduled_argument(argument: &str) -> Result<String> {
    if argument.is_empty()
        || argument.chars().any(|character| {
            (character.is_whitespace() && character != ' ')
                || character.is_control()
                || "\"'\\$;`".contains(character)
        })
    {
        return Err(fail(format!(
            "scheduled command argument cannot be rendered literally: {argument:?}"
        )));
    }
    let rendered = argument.replace('%', "%%");
    Ok(if rendered.contains(' ') {
        format!("\"{rendered}\"")
    } else {
        rendered
    })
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
            "the team spec (restore.json) names no scheduled entries; for the \
             daily turnover run install-units --daily-turnover --from CHECKOUT, \
             which writes its entry, and for another job add a \"scheduled\" list \
             of {name, on_calendar, command} first",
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

/// The `scheduled` name the daily turnover owns (#3072), and the pair it
/// renders as. The watch guards the same three names, so they live once.
pub(crate) const DAILY_TURNOVER_NAME: &str = "turnover";
pub(crate) const DAILY_TURNOVER_SERVICE: &str = "agentctl-scheduled-turnover.service";
pub(crate) const DAILY_TURNOVER_TIMER: &str = "agentctl-scheduled-turnover.timer";
/// When the daily turnover fires unless `--on-calendar` says otherwise:
/// a named timezone, so the hour is the same one year-round (#1220).
pub const DAILY_TURNOVER_SCHEDULE: &str = "*-*-* 05:30:00 America/New_York";

/// What `install-units --daily-turnover` was told (#3072). Nothing about
/// the source is guessed: `source` is the checkout or mirror the operator
/// names, and keeping it current (a mirror feed, a pull) stays the host's
/// step, named in the guide rather than invented here.
#[derive(Clone, Debug)]
pub struct DailyTurnover {
    /// The Git checkout or bare mirror turnover resolves and builds from.
    pub source: PathBuf,
    /// The revision it turns over to (default `main` in the CLI).
    pub revision: String,
    /// The `OnCalendar=` value (default [`DAILY_TURNOVER_SCHEDULE`]).
    pub on_calendar: String,
    /// Units the service is ordered after, such as a mirror feed.
    pub after: Vec<String>,
    /// A wall-clock window the installed turnover defers inside
    /// (#3075), written into its command only when the operator names
    /// one; `None` writes the entry every earlier install wrote.
    pub exclude_window: Option<crate::services::turnover::ExclusionWindow>,
    /// The installing user's home, for `HOME` and the rendered `PATH`.
    pub home: PathBuf,
    /// Extra `Environment=` pairs the installing shell had set (the XDG
    /// roots, so the timer finds the services root the operator uses);
    /// the fixed pairs below win over one of the same name.
    pub environment: Vec<(String, String)>,
}

/// The `scheduled` entry the daily turnover is, as raw JSON: the shape
/// #1220 designed and a successor host had no command to write (#3072).
/// `PATH` is built, not copied from the installing shell, so a rerun from
/// another shell writes the same entry: the user's own bin and cargo, the
/// directories the agentctl and Herdr binaries live in (the notify send
/// finds Herdr by name), then the system directories.
fn daily_turnover_entry(options: &InstallOptions, daily: &DailyTurnover) -> Result<Value> {
    let text = |label: &str, path: &Path| -> Result<String> {
        if !path.is_absolute() {
            return Err(fail(format!(
                "{label} must be an absolute path: {}",
                path.display()
            )));
        }
        path.to_str()
            .map(str::to_owned)
            .ok_or_else(|| fail(format!("{label} path is not UTF-8")))
    };
    let agentctl = text("agentctl", &options.agentctl)?;
    let mut directories: Vec<String> = Vec::new();
    for directory in [
        Some(daily.home.join(".local/bin")),
        Some(daily.home.join(".cargo/bin")),
        options.agentctl.parent().map(Path::to_owned),
        options.herdr.parent().map(Path::to_owned),
        Some(PathBuf::from("/usr/local/bin")),
        Some(PathBuf::from("/usr/bin")),
        Some(PathBuf::from("/bin")),
    ]
    .into_iter()
    .flatten()
    {
        if let Some(directory) = directory.to_str() {
            if !directories.iter().any(|held| held == directory) {
                directories.push(directory.to_owned());
            }
        }
    }
    let mut environment = serde_json::Map::new();
    for (name, value) in &daily.environment {
        environment.insert(name.clone(), json!(value));
    }
    environment.insert(
        "AGENTCTL_AGENT".to_owned(),
        json!(crate::services::turnover::TIMER_NOTIFY_AGENT),
    );
    environment.insert("HOME".to_owned(), json!(text("home", &daily.home)?));
    environment.insert("PATH".to_owned(), json!(directories.join(":")));
    let mut command = vec![
        agentctl.clone(),
        "--registry".to_owned(),
        text("registry", &options.registry)?,
        "services".to_owned(),
        "turnover".to_owned(),
        "--from".to_owned(),
        text("--from", &daily.source)?,
        "--revision".to_owned(),
        daily.revision.clone(),
    ];
    // #3075: in the command itself, so the watch's exact drift check
    // guards it with the rest of the pair, and only when named. Its
    // plain space renders double-quoted, as the notify value does.
    if let Some(window) = &daily.exclude_window {
        command.extend(["--exclude-window".to_owned(), window.canonical()]);
    }
    command.extend([
        "--notify".to_owned(),
        format!("{agentctl} services turnover-notify"),
    ]);
    let mut entry = json!({
        "name": DAILY_TURNOVER_NAME,
        "on_calendar": daily.on_calendar,
        "command": command,
        // A cold snapshot build plus one health window per unit (#1220).
        "timeout_start_seconds": 7200,
        "environment": environment,
        // 0 current or refreshed; 74 some behind, or an exclusion
        // window deferred the run (#3075), and nothing failed.
        "success_exit_status": [0, 74],
    });
    if !daily.after.is_empty() {
        entry["after"] = json!(daily.after);
    }
    Ok(entry)
}

/// Write the daily turnover's `scheduled` entry into `restore.json` and
/// its timer pair under `options.dest` (#3072
/// daily-turnover-enablement): the supported route a successor host
/// lacked, where the old host's `ConditionHost` pair stood inert, no
/// entry stood in the registry, and nothing said so.
///
/// The source is proved first (the revision must resolve to a commit
/// there), the file standing there and the file this would leave are
/// both judged as a load judges them, and the unit pair is classified
/// before either write, so a refusal writes neither. Another
/// `scheduled` entry and every other key, unknown keys included, keep
/// their values; a differing `turnover` entry is refused unless
/// `force`, which replaces that entry whole, and an identical one
/// writes no configuration at all. A dry run writes nothing. An apply
/// writes `restore.json` atomically, proved unchanged since it was
/// judged and reloaded after, then the pair, so a crash between them
/// leaves an entry whose units the watch names rather than units no
/// entry explains. Only this pair is written, never another entry's,
/// and nothing is enabled, started, or reloaded: the report's
/// `next_steps` name the operator's commands, as every install here
/// does. Keeping the source current is not this command's: name a
/// mirror a host feed updates, or a checkout something pulls.
pub fn install_daily_turnover(options: &InstallOptions, daily: &DailyTurnover) -> Result<Value> {
    if !options.registry.is_dir() {
        return Err(fail(format!(
            "the registry is not a directory: {}",
            options.registry.display()
        )));
    }
    {
        use std::os::unix::fs::PermissionsExt;
        if !options
            .agentctl
            .metadata()
            .is_ok_and(|held| held.is_file() && held.permissions().mode() & 0o111 != 0)
        {
            return Err(fail(format!(
                "the agentctl the timer would run is not an executable file: {}; pass \
                 --agentctl with the global binary turnover moves, never a snapshot \
                 it leaves behind",
                options.agentctl.display()
            )));
        }
    }
    if daily.revision.is_empty() || daily.revision.starts_with('-') {
        return Err(fail(format!(
            "--revision must name a revision, not {:?}",
            daily.revision
        )));
    }
    let source_commit = crate::services::snapshot::resolve_commit(&daily.source, &daily.revision)
        .map_err(|error| {
        fail(format!(
            "--from {} at --revision {} names no commit ({error}); name a \
                     checkout or mirror kept current, at a revision it holds",
            daily.source.display(),
            daily.revision
        ))
    })?;
    let entry = daily_turnover_entry(options, daily)?;
    let path = options.registry.join(crate::restore::CONFIG_FILE);
    // The config reader's terms (#3437 review): a pipe refuses
    // by name, and a dangling link can't become a fresh
    // document that drops everything the link stood for.
    let original = crate::restore::read_config_bytes(&path)?;
    let mut document = match &original {
        Some(bytes) => {
            let text = String::from_utf8(bytes.clone())
                .map_err(|error| fail(format!("invalid {}: {error}", path.display())))?;
            crate::restore::RestoreConfig::parse(&text, &path, true)?;
            serde_json::from_str::<Value>(&text)
                .ok()
                .and_then(|document| document.as_object().cloned())
                .ok_or_else(|| fail(format!("invalid {} (not a JSON object)", path.display())))?
        }
        None => json!({"schema": crate::restore::CONFIG_SCHEMA})
            .as_object()
            .expect("an object")
            .clone(),
    };
    let scheduled = document
        .entry("scheduled".to_owned())
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| {
            fail(format!(
                "invalid {} (scheduled is not a list)",
                path.display()
            ))
        })?;
    let changed = match scheduled
        .iter()
        .position(|held| held["name"] == DAILY_TURNOVER_NAME)
    {
        Some(index) if scheduled[index] == entry => false,
        Some(_) if !options.force => {
            return Err(fail(format!(
                "{} already names a different scheduled {DAILY_TURNOVER_NAME:?} entry; \
                 inspect it, then rerun with --force to replace that entry whole",
                path.display()
            )))
        }
        Some(index) => {
            scheduled[index] = entry.clone();
            true
        }
        None => {
            scheduled.push(entry.clone());
            true
        }
    };
    let document = Value::Object(document);
    let judged = crate::restore::RestoreConfig::parse(&document.to_string(), &path, false)?;
    let typed = judged
        .scheduled
        .iter()
        .find(|held| held.name == DAILY_TURNOVER_NAME)
        .expect("the entry just written into the document")
        .clone();
    let host = crate::subagents::local_hostname()
        .ok_or_else(|| fail("cannot determine this host's name for the units' ConditionHost"))?;
    let files = rendered_scheduled(&typed, &host)?;
    // Classified before either write, so the old host's pair standing
    // in the way refuses with the registry untouched too.
    let mut probe = options.clone();
    probe.dry_run = true;
    let classified = write_files(&probe, &files)?;
    let (written, unchanged) = if options.dry_run {
        classified
    } else {
        if changed {
            let standing = crate::restore::read_config_bytes(&path)?;
            if standing != original {
                return Err(fail(format!(
                    "{} changed while the daily turnover was being installed; \
                     nothing was written; rerun install-units --daily-turnover",
                    path.display()
                )));
            }
            crate::agent::atomic_json(&path, &document)?;
            if crate::restore::RestoreConfig::load(&options.registry)?
                .scheduled
                .iter()
                .find(|held| held.name == DAILY_TURNOVER_NAME)
                != Some(&typed)
            {
                return Err(fail(format!(
                    "{} did not reload with the daily turnover entry",
                    path.display()
                )));
            }
        }
        write_files(options, &files).map_err(|error| {
            fail(format!(
                "{error}; {} names the daily turnover entry, so rerun \
                 install-units --daily-turnover with the same arguments",
                path.display()
            ))
        })?
    };
    Ok(json!({
        "dry_run": options.dry_run,
        "restore_json": path.display().to_string(),
        "restore_json_changed": changed,
        "entry": entry,
        "source_commit": source_commit,
        "written": written,
        "unchanged": unchanged,
        "next_steps": [
            "review restore.json and the files",
            "systemctl --user daemon-reload",
            format!("systemctl --user enable --now {DAILY_TURNOVER_TIMER}"),
            format!("systemctl --user list-timers {DAILY_TURNOVER_TIMER}"),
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
pub(crate) fn direct_registry(contents: &str) -> Option<PathBuf> {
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
            arguments: Vec::new(),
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
            arguments: Vec::new(),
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
    fn paths_are_made_absolute_lexically_and_units_carry_no_relative_one() {
        let cwd = Path::new("/work/project");
        // `.` goes and `..` stays: the kernel follows a link before it
        // climbs, so folding one would name a directory nobody pointed
        // at. Nothing is canonicalised either, which is what keeps a
        // tool symlink dispatching under the tool's own name.
        assert_eq!(
            absolute_from(cwd, Path::new("./bin/../bin/wrkslots")),
            PathBuf::from("/work/project/bin/../bin/wrkslots")
        );
        assert_eq!(
            absolute_from(cwd, Path::new("/opt/./bin/../bin/wrkslots")),
            PathBuf::from("/opt/bin/../bin/wrkslots")
        );
        assert_eq!(absolute_from(cwd, Path::new(".")), PathBuf::from(cwd));
        assert_eq!(absolute_from(cwd, Path::new("")), PathBuf::from(cwd));
        assert_eq!(absolute_from(cwd, Path::new("/")), PathBuf::from("/"));
        // A PATH entry that's relative, or empty, means what it meant
        // to the shell that wrote it, wherever the unit then runs.
        assert_eq!(
            absolute_path_value(cwd, "bin:/usr/bin::./tools/../bin:"),
            "/work/project/bin:/usr/bin:/work/project:/work/project/tools/../bin:/work/project"
        );
        assert_eq!(absolute_path_value(cwd, "/usr/bin:/bin"), "/usr/bin:/bin");

        // The unit environment both copy sites write: PATH and the
        // Claude config made absolute, the slot manager as agentctl
        // resolved it, and no line at all for a value that wasn't set.
        assert_eq!(
            headless_unit_environment(
                cwd,
                Some("bin:/usr/bin"),
                Some(".claude"),
                Some(".codex"),
                Some(Path::new("/work/project/bin/../bin/wrkslots")),
            ),
            vec![
                ("PATH".to_owned(), "/work/project/bin:/usr/bin".to_owned()),
                (
                    "CLAUDE_CONFIG_DIR".to_owned(),
                    "/work/project/.claude".to_owned()
                ),
                ("CODEX_HOME".to_owned(), "/work/project/.codex".to_owned()),
                (
                    "AGENTCTL_WRKSLOTS_BIN".to_owned(),
                    "/work/project/bin/../bin/wrkslots".to_owned()
                ),
            ]
        );
        // A bare AGENTCTL_WRKSLOTS_BIN resolves to nothing, so the unit
        // carries no slot manager rather than a name its PATH would
        // fill in. An empty value isn't the current directory either.
        assert_eq!(
            headless_unit_environment(cwd, Some(""), Some(""), Some(""), None),
            Vec::new()
        );
        assert_eq!(
            headless_unit_environment(cwd, None, Some("/home/owner/.claude"), None, None),
            vec![(
                "CLAUDE_CONFIG_DIR".to_owned(),
                "/home/owner/.claude".to_owned()
            )]
        );
    }

    #[test]
    fn bridge_unit_is_persistent_and_written_alone() {
        let dest = scratch("bridge");
        let (name, contents) = rendered_bridge(&options(&dest), "coordinator").unwrap();
        assert_eq!(name, PathBuf::from("agentctl-bridge-coordinator.service"));
        assert!(
            contents.contains(
                "ExecStart=/opt/agentctl/bin/agentctl --registry /home/owner/project/.agentctl \
             --herdr-bin /home/owner/bin/herdr chat run --bridge-state \
             /home/owner/project/.agentctl/bridges/coordinator\n"
            ),
            "{contents}"
        );
        assert!(
            contents.contains("After=herdr-server.service"),
            "{contents}"
        );
        assert!(contents.contains("Restart=on-failure"), "{contents}");
        // #3094 bridge-herdr-path: a permanent configuration failure
        // is never restarted, and the pin went through the same
        // validation as every other template.
        assert!(
            contents.contains("RestartPreventExitStatus=78\n"),
            "{contents}"
        );
        assert_eq!(
            direct_registry(&contents),
            Some(PathBuf::from("/home/owner/project/.agentctl")),
            "--registry stays the second word: {contents}"
        );
        let mut unrenderable = options(&dest);
        unrenderable.herdr = PathBuf::from("/home/owner/my bin/herdr");
        assert!(rendered_bridge(&unrenderable, "coordinator").is_err());
        let mut dollar = options(&dest);
        dollar.herdr = PathBuf::from("/home/$USER/bin/herdr");
        assert!(rendered_bridge(&dollar, "coordinator").is_err());
        let mut percent = options(&dest);
        percent.herdr = PathBuf::from("/home/owner/100%/bin/herdr");
        assert!(
            rendered_bridge(&percent, "coordinator")
                .unwrap()
                .1
                .contains("--herdr-bin /home/owner/100%%/bin/herdr"),
            "a percent sign in the Herdr path escapes"
        );
        assert!(contents.contains("WantedBy=default.target"), "{contents}");
        assert!(!contents.contains('@'), "{contents}");
        assert!(rendered_bridge(&options(&dest), "../x").is_err());
        let report = install_bridge(&options(&dest), "coordinator").unwrap();
        assert_eq!(report["written"].as_array().unwrap().len(), 1);
        assert!(dest.join("agentctl-bridge-coordinator.service").is_file());
        assert!(!dest.join("agent-watch.service").exists());
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn a_bridge_install_names_a_services_drop_in_that_shadows_its_base() {
        // #3094 bridge-herdr-path: refresh preserves the effective
        // command, so a reinstalled base alone leaves a refreshed
        // bridge running its old command. The report names the
        // drop-in edit on a dry run and an apply run, writes the
        // fixed base anyway, and leaves the drop-in alone.
        let dest = scratch("bridge-shadowed");
        let drop_in = dest
            .join("agentctl-bridge-coordinator.service.d")
            .join(crate::services::refresh::DROP_IN);
        fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
        let shadow = "[Service]\nExecStart=\nExecStart=/state/links/agentctl \
                      --registry /home/owner/project/.agentctl chat run \
                      --bridge-state /home/owner/project/.agentctl/bridges/coordinator\n";
        fs::write(&drop_in, shadow).unwrap();
        for dry_run in [true, false] {
            let report = install_bridge(
                &InstallOptions {
                    dry_run,
                    ..options(&dest)
                },
                "coordinator",
            )
            .unwrap();
            let warnings = report["warnings"].as_array().unwrap();
            assert_eq!(warnings.len(), 1, "{report}");
            let warning = warnings[0].as_str().unwrap();
            assert!(
                warning.contains(&drop_in.display().to_string())
                    && warning.contains("shadows the base command")
                    && warning.contains("--herdr-bin /home/owner/bin/herdr after --registry")
                    && warning.contains("Do not remove the drop-in")
                    && warning.contains("systemctl --user cat agentctl-bridge-coordinator.service")
                    && !warning.contains("reinstalled"),
                "a dry run reinstalled nothing, so the warning claims no such thing: {warning}"
            );
            assert_eq!(
                dest.join("agentctl-bridge-coordinator.service").exists(),
                !dry_run,
                "a dry run writes nothing and an apply run writes the fixed base"
            );
        }
        assert_eq!(fs::read_to_string(&drop_in).unwrap(), shadow);
        assert!(
            fs::read_to_string(dest.join("agentctl-bridge-coordinator.service"))
                .unwrap()
                .contains("--herdr-bin /home/owner/bin/herdr"),
            "the base a later drop-in removal should find is the fixed one"
        );
        // The warning rides beside a refusal too, and still claims
        // nothing the refused run did not do.
        let base = dest.join("agentctl-bridge-coordinator.service");
        fs::write(&base, "[Unit]\nDescription=hand made\n").unwrap();
        let error = install_bridge(&options(&dest), "coordinator")
            .expect_err("a different base refuses without --force")
            .to_string();
        assert!(
            error.contains("exist with different contents")
                && error.contains("; warning: ")
                && error.contains("shadows the base command")
                && error.contains("--herdr-bin /home/owner/bin/herdr after --registry")
                && !error.contains("reinstalled"),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(&base).unwrap(),
            "[Unit]\nDescription=hand made\n",
            "the refusal wrote nothing"
        );
        fs::remove_file(&base).unwrap();
        // A bare reset shadows completely and leaves no command, which
        // is not an old command still running.
        fs::write(&drop_in, "[Service]\nExecStart=\n").unwrap();
        let report = install_bridge(
            &InstallOptions {
                dry_run: true,
                ..options(&dest)
            },
            "coordinator",
        )
        .unwrap();
        let warning = report["warnings"][0].as_str().unwrap();
        assert!(
            warning.contains("puts no command after it")
                && warning.contains("no command to run")
                && warning.contains("remove that reset line alone")
                && !warning.contains("keeps running the drop-in command")
                && !warning.contains("reinstalled"),
            "{warning}"
        );
        assert!(!base.exists(), "a dry run writes nothing");
        install_bridge(&options(&dest), "coordinator").unwrap();
        // A drop-in that sets no command shadows nothing.
        fs::write(
            &drop_in,
            "[Service]\nEnvironment=AGENTCTL_HOME=/state/home\n",
        )
        .unwrap();
        let report = install_bridge(&options(&dest), "coordinator").unwrap();
        assert_eq!(report["warnings"], json!([]), "{report}");
        // One that cannot be read is unchecked, never absent. A
        // directory where the file belongs fails the read on every
        // host, root included.
        fs::remove_file(&drop_in).unwrap();
        fs::create_dir(&drop_in).unwrap();
        let report = install_bridge(&options(&dest), "coordinator").unwrap();
        let warning = report["warnings"][0].as_str().unwrap();
        assert!(
            warning.contains("could not be checked")
                && warning.contains(&drop_in.display().to_string()),
            "{warning}"
        );
        // No drop-in in the destination is silence, and the report
        // claims no wider search.
        fs::remove_dir_all(dest.join("agentctl-bridge-coordinator.service.d")).unwrap();
        let report = install_bridge(&options(&dest), "coordinator").unwrap();
        assert_eq!(report["warnings"], json!([]), "{report}");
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
            scheduled("ok", "daily", &["/bin/echo", "two\twords"]),
            scheduled("ok", "daily", &["/bin/echo", "two; words"]),
            scheduled("ok", "daily", &["/bin/echo", "\"two words\""]),
            scheduled("ok", "daily", &["/bin/echo", "$HOME"]),
        ] {
            assert!(rendered_scheduled(&entry, "host-one").is_err(), "{entry:?}");
        }
        assert!(rendered_scheduled(&scheduled("ok", "daily", &["/bin/true"]), "bad host").is_err());
        // #3072: plain spaces group under double quotes, one argument
        // still, which the unit parser reads back as written.
        let files = rendered_scheduled(
            &scheduled(
                "ok",
                "daily",
                &[
                    "/bin/echo",
                    "--notify",
                    "/home/me/bin/agentctl services x",
                    "50% done",
                ],
            ),
            "host-one",
        )
        .unwrap();
        assert!(
            files[0].1.contains(
                "ExecStart=/bin/echo --notify \"/home/me/bin/agentctl services x\" \"50%% done\"\n"
            ),
            "{}",
            files[0].1
        );
        let parsed = crate::services::unit::UnitText::parse(&files[0].1);
        let command =
            crate::services::unit::ExecCommand::parse(parsed.effective("Service", "ExecStart")[0])
                .unwrap();
        assert_eq!(
            command.argv,
            [
                "/bin/echo",
                "--notify",
                "/home/me/bin/agentctl services x",
                "50%% done"
            ]
        );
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

    /// One daily-turnover world (#3072): a registry, a global agentctl
    /// file, and a real Git source holding `main`.
    fn daily_world(name: &str) -> (PathBuf, InstallOptions, DailyTurnover, String) {
        let dest = scratch(name);
        let registry = dest.join("registry");
        let home = dest.join("home");
        let source = dest.join("mirror.git");
        fs::create_dir_all(&registry).unwrap();
        fs::create_dir_all(home.join(".local/bin")).unwrap();
        fs::create_dir_all(&source).unwrap();
        fs::write(home.join(".local/bin/agentctl"), "binary").unwrap();
        fs::set_permissions(
            home.join(".local/bin/agentctl"),
            std::os::unix::fs::PermissionsExt::from_mode(0o755),
        )
        .unwrap();
        let git = |args: &[&str]| {
            let output = std::process::Command::new("git")
                .arg("-C")
                .arg(&source)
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
                "git {args:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            String::from_utf8_lossy(&output.stdout).trim().to_owned()
        };
        git(&["init", "--quiet", "--initial-branch=main"]);
        git(&["commit", "-q", "--allow-empty", "-m", "one"]);
        let commit = git(&["rev-parse", "HEAD"]);
        let mut chosen = options(&dest.join("units"));
        chosen.registry = registry;
        chosen.agentctl = home.join(".local/bin/agentctl");
        chosen.herdr = dest.join("herdr-bin/herdr");
        chosen.bridge_unit = None;
        let daily = DailyTurnover {
            source,
            revision: "main".to_owned(),
            on_calendar: DAILY_TURNOVER_SCHEDULE.to_owned(),
            after: vec!["agent-utils-mirror-feed.service".to_owned()],
            exclude_window: None,
            home,
            environment: vec![(
                "XDG_STATE_HOME".to_owned(),
                dest.join("state").display().to_string(),
            )],
        };
        (dest, chosen, daily, commit)
    }

    #[test]
    fn daily_turnover_writes_its_entry_and_pair_and_nothing_else() {
        // #3072: the supported route, judged whole before either write.
        let (dest, chosen, daily, commit) = daily_world("daily-turnover");
        let restore = chosen.registry.join("restore.json");
        let seeded = r#"{"schema": "agentctl-restore/v1", "coordinator": "coord",
            "future_key": {"kept": true},
            "scheduled": [{"name": "nightly-backup", "on_calendar": "daily",
                           "command": ["/home/owner/bin/backup"], "future": 1}]}"#;
        fs::write(&restore, seeded).unwrap();
        let mut preview = chosen.clone();
        preview.dry_run = true;
        let report = install_daily_turnover(&preview, &daily).unwrap();
        assert_eq!(report["dry_run"], true, "{report}");
        assert_eq!(report["restore_json_changed"], true, "{report}");
        assert_eq!(report["source_commit"], commit, "{report}");
        assert_eq!(fs::read_to_string(&restore).unwrap(), seeded);
        assert!(!chosen.dest.exists(), "a dry run wrote units");

        let report = install_daily_turnover(&chosen, &daily).unwrap();
        let document: Value = serde_json::from_str(&fs::read_to_string(&restore).unwrap()).unwrap();
        assert_eq!(document["coordinator"], "coord");
        assert_eq!(document["future_key"], json!({"kept": true}));
        assert_eq!(document["scheduled"][0]["future"], 1);
        let entry = &document["scheduled"][1];
        assert_eq!(&report["entry"], entry, "{report}");
        assert_eq!(entry["name"], "turnover");
        assert_eq!(entry["on_calendar"], "*-*-* 05:30:00 America/New_York");
        assert_eq!(entry["timeout_start_seconds"], 7200);
        assert_eq!(entry["success_exit_status"], json!([0, 74]));
        assert_eq!(entry["after"], json!(["agent-utils-mirror-feed.service"]));
        assert_eq!(entry["environment"]["AGENTCTL_AGENT"], "turnover-timer");
        assert_eq!(
            entry["environment"]["HOME"],
            daily.home.display().to_string()
        );
        assert_eq!(
            entry["environment"]["XDG_STATE_HOME"],
            dest.join("state").display().to_string()
        );
        let path = entry["environment"]["PATH"].as_str().unwrap();
        assert!(
            path.starts_with(&format!(
                "{}:{}:{}:/usr/local/bin:/usr/bin:/bin",
                daily.home.join(".local/bin").display(),
                daily.home.join(".cargo/bin").display(),
                dest.join("herdr-bin").display()
            )),
            "{path}"
        );
        assert_eq!(
            entry["command"],
            json!([
                chosen.agentctl.display().to_string(),
                "--registry",
                chosen.registry.display().to_string(),
                "services",
                "turnover",
                "--from",
                daily.source.display().to_string(),
                "--revision",
                "main",
                "--notify",
                format!("{} services turnover-notify", chosen.agentctl.display()),
            ])
        );
        let host = crate::subagents::local_hostname().unwrap();
        let service = fs::read_to_string(chosen.dest.join(DAILY_TURNOVER_SERVICE)).unwrap();
        let timer = fs::read_to_string(chosen.dest.join(DAILY_TURNOVER_TIMER)).unwrap();
        assert!(
            service.contains(&format!("ConditionHost={host}\n")),
            "{service}"
        );
        assert!(
            service.contains("After=agent-utils-mirror-feed.service\n"),
            "{service}"
        );
        assert!(
            service.contains(&format!(
                "--notify \"{} services turnover-notify\"\n",
                chosen.agentctl.display()
            )),
            "{service}"
        );
        assert!(
            timer.contains("OnCalendar=*-*-* 05:30:00 America/New_York\n"),
            "{timer}"
        );
        assert!(timer.contains("Persistent=true\n"), "{timer}");
        assert!(
            !chosen
                .dest
                .join("agentctl-scheduled-nightly-backup.timer")
                .exists(),
            "another entry's pair was written"
        );
        assert!(
            report["next_steps"][2]
                .as_str()
                .unwrap()
                .contains("enable --now agentctl-scheduled-turnover.timer"),
            "{report}"
        );
        // An identical rerun changes no configuration, byte for byte.
        let standing = fs::read(&restore).unwrap();
        let again = install_daily_turnover(&chosen, &daily).unwrap();
        assert_eq!(again["restore_json_changed"], false, "{again}");
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 2, "{again}");
        assert_eq!(fs::read(&restore).unwrap(), standing);
        // A differing entry refuses whole unless --force replaces it.
        let mut moved = daily.clone();
        moved.revision = "HEAD".to_owned();
        let error = install_daily_turnover(&chosen, &moved)
            .unwrap_err()
            .to_string();
        assert!(error.contains("different scheduled"), "{error}");
        assert_eq!(fs::read(&restore).unwrap(), standing);
        let mut forced = chosen.clone();
        forced.force = true;
        install_daily_turnover(&forced, &moved).unwrap();
        let document: Value = serde_json::from_str(&fs::read_to_string(&restore).unwrap()).unwrap();
        assert_eq!(document["scheduled"].as_array().unwrap().len(), 2);
        assert!(document["scheduled"][1]["command"]
            .as_array()
            .unwrap()
            .contains(&json!("HEAD")));
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn daily_turnover_refuses_an_unproved_source_and_the_old_hosts_pair() {
        // #3072: nothing is written for a source that names no commit,
        // and the copied pair bound to another host refuses the registry
        // untouched until --force, which renders this host's.
        let (dest, chosen, daily, _) = daily_world("daily-turnover-refusals");
        let restore = chosen.registry.join("restore.json");
        let mut unproved = daily.clone();
        unproved.revision = "no-such-branch".to_owned();
        let error = install_daily_turnover(&chosen, &unproved)
            .unwrap_err()
            .to_string();
        assert!(error.contains("names no commit"), "{error}");
        unproved.revision = "--upload-pack=x".to_owned();
        assert!(install_daily_turnover(&chosen, &unproved).is_err());
        unproved = daily.clone();
        unproved.source = dest.join("absent.git");
        assert!(install_daily_turnover(&chosen, &unproved).is_err());
        assert!(!restore.exists() && !chosen.dest.exists());

        let entry: crate::restore::ScheduledUnit =
            serde_json::from_value(daily_turnover_entry(&chosen, &daily).unwrap()).unwrap();
        fs::create_dir_all(&chosen.dest).unwrap();
        for (name, contents) in rendered_scheduled(&entry, "host-old.example").unwrap() {
            fs::write(chosen.dest.join(name), contents).unwrap();
        }
        let error = install_daily_turnover(&chosen, &daily)
            .unwrap_err()
            .to_string();
        assert!(error.contains("--force"), "{error}");
        assert!(!restore.exists(), "the refusal wrote the registry");
        let mut forced = chosen.clone();
        forced.force = true;
        install_daily_turnover(&forced, &daily).unwrap();
        let host = crate::subagents::local_hostname().unwrap();
        for unit in [DAILY_TURNOVER_SERVICE, DAILY_TURNOVER_TIMER] {
            let text = fs::read_to_string(chosen.dest.join(unit)).unwrap();
            assert!(text.contains(&format!("ConditionHost={host}\n")), "{text}");
        }
        // A corrupt registry and a missing global binary refuse too.
        fs::write(&restore, "{not json").unwrap();
        assert!(install_daily_turnover(&forced, &daily).is_err());
        assert_eq!(fs::read_to_string(&restore).unwrap(), "{not json");
        let mut missing = forced.clone();
        missing.agentctl = dest.join("absent-agentctl");
        let error = install_daily_turnover(&missing, &daily)
            .unwrap_err()
            .to_string();
        assert!(error.contains("global binary"), "{error}");
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn daily_turnover_writes_a_named_exclusion_window_and_only_then() {
        // #3075: the window lives in the command, quoted as one
        // argument, the timer stays persistent so a missed run is
        // caught up and deferred rather than lost, and dropping it
        // again is a differing entry. The default entry above holds
        // no flag at all.
        let (dest, chosen, mut daily, _) = daily_world("daily-turnover-window");
        daily.exclude_window = Some(
            crate::services::turnover::ExclusionWindow::parse("07:00-09:00 America/New_York")
                .unwrap(),
        );
        let report = install_daily_turnover(&chosen, &daily).unwrap();
        let entry = &report["entry"];
        let command: Vec<&str> = entry["command"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let at = command
            .iter()
            .position(|word| *word == "--exclude-window")
            .expect("the flag is in the command");
        assert_eq!(command[at + 1], "07:00-09:00 America/New_York");
        assert_eq!(entry["success_exit_status"], json!([0, 74]));
        let service = fs::read_to_string(chosen.dest.join(DAILY_TURNOVER_SERVICE)).unwrap();
        let timer = fs::read_to_string(chosen.dest.join(DAILY_TURNOVER_TIMER)).unwrap();
        assert!(
            service.contains("--exclude-window \"07:00-09:00 America/New_York\""),
            "{service}"
        );
        assert!(timer.contains("Persistent=true\n"), "{timer}");
        assert!(
            timer.contains("OnCalendar=*-*-* 05:30:00 America/New_York\n"),
            "{timer}"
        );
        let again = install_daily_turnover(&chosen, &daily).unwrap();
        assert_eq!(again["restore_json_changed"], false, "{again}");
        assert_eq!(again["unchanged"].as_array().unwrap().len(), 2, "{again}");
        daily.exclude_window = None;
        let error = install_daily_turnover(&chosen, &daily)
            .unwrap_err()
            .to_string();
        assert!(error.contains("different scheduled"), "{error}");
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
        assert!(
            files[3].1.contains("RestartPreventExitStatus=78\n"),
            "a hand-made bridge may carry no start limit of its own: {}",
            files[3].1
        );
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

    /// A proved base unit as a start and then an operator left it: a
    /// good `PATH`, a manual variable and pin, escaped values, one
    /// computed value, a stale slot manager and a recognised tail.
    const PROVED_HEADLESS: &str = "[Unit]\nDescription=agentctl headless agent coordinator\n\n[Service]\nType=simple\nEnvironment=\"PATH=/home/owner/bin:/usr/bin\"\nEnvironment=\"CLAUDE_CONFIG_DIR=/home/owner/.claude-work\"\nEnvironment=\"FOO=manual\"\nEnvironment=\"PCT=50%%$$x\"\nEnvironment=\"COMPUTED=%h/bin\"\nEnvironment=\"AGENTCTL_WRKSLOTS_BIN=/old/wrkslots\"\nExecStart=/old/agentctl --registry /home/owner/project/.agentctl run-headless coordinator --claude-bin /home/owner/bin/claude \"--effort\" \"high\" --masked-paths \"/a/50%%$$x\" --masked-paths=/b --tool-preview-lines 3 --approval-timeout=600 --no-approvals --approval-shared-cgroup\nRestart=on-failure\n";

    #[test]
    fn a_relaunch_keeps_a_proved_unit_and_a_fresh_start_rewrites_it() {
        // #3328 review: a revive from a timer force-wrote its stripped
        // environment with no harness pin, erasing what the start and
        // the operator had put there.
        let dest = scratch("headless-relaunch");
        let registry = Path::new("/home/owner/project/.agentctl");
        let timer = vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())];
        let unit = headless_unit_for_launch(
            LaunchOrigin::Relaunch,
            Some(PROVED_HEADLESS),
            registry,
            "coordinator",
            timer,
        );
        assert_eq!(
            unit.environment,
            vec![
                ("PATH".to_owned(), "/home/owner/bin:/usr/bin".to_owned()),
                (
                    "CLAUDE_CONFIG_DIR".to_owned(),
                    "/home/owner/.claude-work".to_owned()
                ),
                ("FOO".to_owned(), "manual".to_owned()),
                ("PCT".to_owned(), "50%$x".to_owned()),
            ],
            "every proved pair stays, the computed one and the stale manager go"
        );
        assert_eq!(
            unit.claude.as_deref(),
            Some(Path::new("/home/owner/bin/claude"))
        );
        assert_eq!(
            unit.arguments,
            vec![
                "--effort",
                "high",
                "--masked-paths",
                "/a/50%$x",
                "--masked-paths=/b",
                "--tool-preview-lines",
                "3",
                "--approval-timeout=600",
                "--no-approvals",
                "--approval-shared-cgroup",
            ]
        );
        // The current build still renders the binary, the registry and
        // the template, and the escapes round-trip instead of doubling
        // on every relaunch.
        let (_, contents) = rendered_headless(&options(&dest), "coordinator", &unit).unwrap();
        assert!(
            contents.contains(
                "ExecStart=/opt/agentctl/bin/agentctl --registry /home/owner/project/.agentctl run-headless coordinator --claude-bin /home/owner/bin/claude \"--effort\" \"high\" \"--masked-paths\" \"/a/50%%$$x\""
            ),
            "{contents}"
        );
        assert!(
            contents.contains("Environment=\"PCT=50%%$$x\"\n"),
            "{contents}"
        );
        assert!(
            !contents.contains("%%%%") && !contents.contains("$$$$"),
            "{contents}"
        );
        assert!(!contents.contains("/old/"), "{contents}");
        assert!(!contents.contains("AGENTCTL_WRKSLOTS_BIN"), "{contents}");
        let again = headless_unit_for_launch(
            LaunchOrigin::Relaunch,
            Some(&contents),
            registry,
            "coordinator",
            Vec::new(),
        );
        assert_eq!(again.environment, unit.environment);
        assert_eq!(again.claude, unit.claude);
        assert_eq!(again.arguments, unit.arguments);

        // A unit somebody wrote by hand may spell the verb under
        // `adv`, prefixes included (#3351 agentctl-cli-slice2), and
        // services discovery already classifies it as this lane's
        // wrapper. The relaunch has to prove the same unit, or a
        // timer erases exactly what the proof exists to keep. The
        // render still writes the old form, as `contents` above
        // shows.
        for spelling in [
            "--registry /home/owner/project/.agentctl adv ops run-headless",
            "--registry /home/owner/project/.agentctl adv o run-h",
            "--registry=/home/owner/project/.agentctl adv ops run-headless",
        ] {
            let handwritten = PROVED_HEADLESS.replace(
                "--registry /home/owner/project/.agentctl run-headless",
                spelling,
            );
            assert_ne!(handwritten, PROVED_HEADLESS, "{spelling}");
            let kept = headless_unit_for_launch(
                LaunchOrigin::Relaunch,
                Some(&handwritten),
                registry,
                "coordinator",
                vec![("PATH".to_owned(), "/usr/bin:/bin".to_owned())],
            );
            assert_eq!(kept.environment, unit.environment, "{spelling}");
            assert_eq!(kept.claude, unit.claude, "{spelling}");
            assert_eq!(kept.arguments, unit.arguments, "{spelling}");
        }

        // A manager this caller named explicitly is the one line that
        // does render, since it outranks the record on purpose.
        let explicit = headless_unit_for_launch(
            LaunchOrigin::Relaunch,
            Some(PROVED_HEADLESS),
            registry,
            "coordinator",
            vec![
                ("PATH".to_owned(), "/usr/bin:/bin".to_owned()),
                (
                    "AGENTCTL_WRKSLOTS_BIN".to_owned(),
                    "/work/bin/wrkslots".to_owned(),
                ),
            ],
        );
        assert_eq!(
            explicit.environment.last(),
            Some(&(
                "AGENTCTL_WRKSLOTS_BIN".to_owned(),
                "/work/bin/wrkslots".to_owned()
            ))
        );

        // The caller fills only what the unit hasn't got, an empty
        // value included.
        let bare = "[Service]\nEnvironment=\"PATH=\"\nEnvironment=\"FOO=manual\"\nExecStart=/old/agentctl --registry=/home/owner/project/.agentctl run-headless coordinator\n";
        let filled = headless_unit_for_launch(
            LaunchOrigin::Relaunch,
            Some(bare),
            registry,
            "coordinator",
            vec![
                ("PATH".to_owned(), "/caller/bin".to_owned()),
                ("CLAUDE_CONFIG_DIR".to_owned(), "/caller/.claude".to_owned()),
            ],
        );
        assert_eq!(
            filled.environment,
            vec![
                ("FOO".to_owned(), "manual".to_owned()),
                ("PATH".to_owned(), "/caller/bin".to_owned()),
                ("CLAUDE_CONFIG_DIR".to_owned(), "/caller/.claude".to_owned()),
            ]
        );

        // A fresh start under the same name keeps none of it: the name
        // isn't the lane, and a stale Claude unit must not pin the
        // Muse lane started next.
        let caller = vec![("PATH".to_owned(), "/caller/bin".to_owned())];
        let fresh = headless_unit_for_launch(
            LaunchOrigin::Fresh,
            Some(PROVED_HEADLESS),
            registry,
            "coordinator",
            caller.clone(),
        );
        assert_eq!(fresh.environment, caller);
        assert_eq!(fresh.claude, None);
        assert!(fresh.arguments.is_empty());

        // Drop-ins aren't read and aren't touched, whatever the base
        // render does.
        let mut chosen = options(&dest);
        chosen.force = true;
        let drop_in = dest
            .join("agentctl-headless-coordinator.service.d")
            .join("10-manual.conf");
        fs::create_dir_all(drop_in.parent().unwrap()).unwrap();
        fs::write(&drop_in, "[Service]\nEnvironment=\"KEEP=me\"\n").unwrap();
        fs::write(
            dest.join("agentctl-headless-coordinator.service"),
            PROVED_HEADLESS,
        )
        .unwrap();
        write_files(
            &chosen,
            &[rendered_headless(&chosen, "coordinator", &unit).unwrap()],
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(&drop_in).unwrap(),
            "[Service]\nEnvironment=\"KEEP=me\"\n"
        );
        let _ = fs::remove_dir_all(&dest);
    }

    #[test]
    fn an_unproven_headless_unit_renders_fresh_on_a_relaunch() {
        // #3328 review: only this registry's one direct
        // `run-headless NAME` command, with a clean recognised tail,
        // may carry anything across. The writer still refuses another
        // registry's unit outright, which its own test covers.
        let registry = Path::new("/home/owner/project/.agentctl");
        let caller = vec![("PATH".to_owned(), "/caller/bin".to_owned())];
        let command =
            |exec: &str| format!("[Service]\nEnvironment=\"FOO=manual\"\nExecStart={exec}\n");
        let ours =
            "/old/agentctl --registry /home/owner/project/.agentctl run-headless coordinator";
        for existing in [
            // Another registry, another lane, a wrapper, a prefix and
            // a relative program.
            command("/old/agentctl --registry /home/owner/other/.agentctl run-headless coordinator --claude-bin /bin/claude"),
            command("/old/agentctl --registry /home/owner/project/.agentctl run-headless other"),
            command("/bin/sh -c 'exec /old/agentctl --registry /home/owner/project/.agentctl run-headless coordinator'"),
            command(&format!("-{ours}")),
            command("agentctl --registry /home/owner/project/.agentctl run-headless coordinator"),
            // Under `adv`: another verb, another lane, a listing, a
            // usage error, and a global in the middle. Canonicalising
            // proves the hand-written wrapper and nothing wider.
            command("/old/agentctl --registry /home/owner/project/.agentctl adv ops watch-agents"),
            command("/old/agentctl --registry /home/owner/project/.agentctl adv ops run-headless other"),
            command("/old/agentctl --registry /home/owner/project/.agentctl adv ops"),
            command("/old/agentctl --registry /home/owner/project/.agentctl adv ops bogus coordinator"),
            command("/old/agentctl --registry /home/owner/project/.agentctl adv --show-tokens ops run-headless coordinator"),
            // Tails nobody here can account for.
            command(&format!("{ours} --future-flag x")),
            command(&format!("{ours} --effort high --reasoning-effort low")),
            command(&format!("{ours} --effort")),
            command(&format!("{ours} --masked-paths $HOME/secret")),
            command(&format!("{ours} --claude-bin relative/claude")),
            // Several commands, and an environment that won't parse.
            format!("{}\nExecStart={ours}\n", command(ours)),
            format!("[Service]\nEnvironment=\"BROKEN\"\nExecStart={ours}\n"),
        ] {
            let unit = headless_unit_for_launch(
                LaunchOrigin::Relaunch,
                Some(&existing),
                registry,
                "coordinator",
                caller.clone(),
            );
            assert_eq!(unit.environment, caller, "{existing}");
            assert_eq!(unit.claude, None, "{existing}");
            assert!(unit.arguments.is_empty(), "{existing}");
        }
        // No unit at all is the ordinary first relaunch.
        let unit = headless_unit_for_launch(
            LaunchOrigin::Relaunch,
            None,
            registry,
            "coordinator",
            caller.clone(),
        );
        assert_eq!(unit.environment, caller);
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

    #[test]
    fn daily_turnover_refuses_a_piped_or_dangling_restore_config() {
        // #3437 review: both readings take the config reader's
        // terms. A pipe can't hang the install, and a dangling
        // link can't become a fresh document that drops
        // everything the link stood for.
        use std::os::unix::fs::FileTypeExt;

        let (dest, chosen, daily, _commit) = daily_world("daily-piped-config");
        let path = chosen.registry.join("restore.json");
        crate::restore::pipe_at(&path);
        let read_options = chosen.clone();
        let read_daily = daily.clone();
        let error = crate::restore::without_hanging(
            "install_daily_turnover",
            std::slice::from_ref(&path),
            move || {
                install_daily_turnover(&read_options, &read_daily)
                    .unwrap_err()
                    .to_string()
            },
        );
        assert!(error.contains("not a regular file"), "{error}");
        assert!(fs::symlink_metadata(&path).unwrap().file_type().is_fifo());
        assert!(!chosen.dest.exists(), "a refused install wrote units");
        fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(chosen.registry.join("gone"), &path).unwrap();
        assert!(install_daily_turnover(&chosen, &daily).is_err());
        assert!(fs::symlink_metadata(&path)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!chosen.dest.exists());
        let _ = fs::remove_dir_all(&dest);
    }
}
