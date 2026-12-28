//! Coordinator-lean launches (#2322 agentctl-coordinator-lean-headless-profile).
//!
//! A lean coordinator answers the owner and steers its lanes. It never runs long or writing
//! commands itself: those go to a helper lane, its "hands". A launch profile with
//! `coordinator_lean` makes agentctl start Claude Code with an agentctl-owned settings file:
//!
//! - a Bash time ceiling that Claude Code enforces itself (`BASH_MAX_TIMEOUT_MS`, with background
//!   Bash off so a call that reaches the ceiling is killed rather than moved to the background);
//! - deny rules that remove the file-writing, web, scheduling and subagent tools;
//! - a PreToolUse hook, `agentctl lean-hook`, that lets through only short read-only commands,
//!   `agentctl send` and `interrupt` to the agent's own lanes, and agent-teams messaging, and
//!   refuses everything else with a reason that names the hands lane.
//!
//! Allow-lists are deliberately not used. Installed plugin hooks can answer `allow` and so
//! bypass them, while a hook's `deny` and a settings `deny` rule hold, also under
//! `--dangerously-skip-permissions` (measured with Claude Code 2.1.319). The hook command ends in
//! `|| exit 2`, so a hook that cannot run blocks the call instead of letting it through.
//!
//! The classifier here is conservative on purpose: it understands a small, safe subset of shell
//! (words, quotes, pipes, `&&`, `||`, `;`, and redirection to `/dev/null`) and refuses anything
//! it does not understand. It is an opt-in guard for a cooperative coordinator, not a security
//! boundary (#3052 lean-hook-shell-escapes, under #2994's bound): it stops the plainly spelled
//! long, writing and other-team commands a coordinator reaches for by habit -- a GNU abbreviation
//! read as the option it names, a registry named after the subcommand, an output operand a glob
//! would supply -- and it does not model what an expansion or a glob becomes, prove which binary
//! a path or a caller-chosen backend option names, or pin configuration the policy does not know
//! (a bridge state, a teams file, repository and tool drivers). The Bash ceiling is the part the
//! harness enforces whatever the words mean.

use std::fs;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Map, Value};

/// The Bash time ceiling a lean profile gets when it names none, in seconds.
pub(crate) const DEFAULT_BASH_TIMEOUT_SECONDS: u64 = 30;
/// The shortest Bash time ceiling a lean profile may name, in seconds.
pub(crate) const MIN_BASH_TIMEOUT_SECONDS: u64 = 10;
/// The longest Bash time ceiling a lean profile may name, in seconds.
pub(crate) const MAX_BASH_TIMEOUT_SECONDS: u64 = 60;
/// Seconds Claude Code waits for the hook before it counts as failed.
const HOOK_TIMEOUT_SECONDS: u64 = 10;
/// Most extra commands or lanes one profile may list.
const MAX_LIST: usize = 32;
/// Longest extra command, in bytes.
const MAX_EXTRA_BYTES: usize = 256;
/// Largest operator settings file merged into the lean settings, in bytes.
const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
/// The directory under the registry that holds each lean agent's rendered settings file.
const SETTINGS_DIRECTORY: &str = "lean-settings";

/// Tools a lean coordinator keeps; the hook passes them without a decision.
const PASS_TOOLS: [&str; 6] = [
    "Read",
    "ToolSearch",
    "Skill",
    "CronList",
    "ListAgents",
    "TodoWrite",
];

/// Tools the settings deny outright, so the model never sees them (Claude Code 2.1.319 names).
/// The hook refuses any tool not in [`PASS_TOOLS`] as well, so a tool a later Claude Code adds
/// is refused until it is classified.
const DENIED_TOOLS: [&str; 16] = [
    "Edit",
    "Write",
    "NotebookEdit",
    "Task",
    "Agent",
    "Workflow",
    "Monitor",
    "CronCreate",
    "CronDelete",
    "ScheduleWakeup",
    "WebFetch",
    "WebSearch",
    "EnterWorktree",
    "ExitWorktree",
    "SendMessage",
    "TaskStop",
];

/// Commands the settings deny as well as the hook, as a second line of defence.
const DENIED_BASH: [&str; 12] = [
    "Bash(sudo:*)",
    "Bash(su:*)",
    "Bash(rm:*)",
    "Bash(mv:*)",
    "Bash(dd:*)",
    "Bash(curl:*)",
    "Bash(wget:*)",
    "Bash(ssh:*)",
    "Bash(dnf:*)",
    "Bash(rpm:*)",
    "Bash(pip:*)",
    "Bash(npm:*)",
];

/// One profile's `coordinator_lean` setting.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct LeanPolicy {
    /// Longest a Bash call may run, in seconds.
    pub(crate) bash_timeout_seconds: u64,
    /// Operator-added read-only commands, each a space-separated argv prefix.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) extra_commands: Vec<String>,
    /// Agents `send` and `interrupt` may name besides the agent's own lanes (its hands lane when
    /// no managed_by edge records it).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) lanes: Vec<String>,
}

impl Default for LeanPolicy {
    fn default() -> Self {
        Self {
            bash_timeout_seconds: DEFAULT_BASH_TIMEOUT_SECONDS,
            extra_commands: Vec::new(),
            lanes: Vec::new(),
        }
    }
}

fn valid_agent_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 32
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

fn valid_extra_command(command: &str) -> bool {
    !command.trim().is_empty()
        && command.len() <= MAX_EXTRA_BYTES
        && !command.chars().any(|character| {
            character.is_control() || "'\"\\$`|&;<>(){}*?[]#~!=".contains(character)
        })
}

/// Parse a profile's `coordinator_lean` value: absent, `null` or `false` is off, `true` is the
/// defaults, and an object may set `bash_timeout_seconds`, `extra_commands` and `lanes`.
pub(crate) fn policy_from_value(
    value: Option<&Value>,
    label: &str,
) -> Result<Option<LeanPolicy>, String> {
    let object = match value {
        None | Some(Value::Null | Value::Bool(false)) => return Ok(None),
        Some(Value::Bool(true)) => return Ok(Some(LeanPolicy::default())),
        Some(Value::Object(object)) => object,
        Some(_) => {
            return Err(format!(
                "{label} coordinator_lean must be true, false, or an object"
            ))
        }
    };
    let mut policy = LeanPolicy::default();
    for (key, item) in object {
        match key.as_str() {
            "bash_timeout_seconds" => {
                let seconds = item.as_u64().filter(|seconds| {
                    (MIN_BASH_TIMEOUT_SECONDS..=MAX_BASH_TIMEOUT_SECONDS).contains(seconds)
                });
                policy.bash_timeout_seconds = seconds.ok_or_else(|| {
                    format!(
                        "{label} coordinator_lean.bash_timeout_seconds must be a whole number \
                         from {MIN_BASH_TIMEOUT_SECONDS} to {MAX_BASH_TIMEOUT_SECONDS}"
                    )
                })?;
            }
            "extra_commands" => {
                policy.extra_commands = string_list(item, label, key)?;
                if let Some(bad) = policy
                    .extra_commands
                    .iter()
                    .find(|command| !valid_extra_command(command))
                {
                    return Err(format!(
                        "{label} coordinator_lean.extra_commands entry {bad:?} must be plain words \
                         (no quotes, shell operators, globs or control characters), at most \
                         {MAX_EXTRA_BYTES} bytes"
                    ));
                }
            }
            "lanes" => {
                policy.lanes = string_list(item, label, key)?;
                if let Some(bad) = policy.lanes.iter().find(|name| !valid_agent_name(name)) {
                    return Err(format!(
                        "{label} coordinator_lean.lanes entry {bad:?} must be an agent name \
                         ([a-z][a-z0-9-]{{0,31}})"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "{label} coordinator_lean has unknown key {key:?}; use bash_timeout_seconds, \
                     extra_commands and/or lanes"
                ))
            }
        }
    }
    Ok(Some(policy))
}

fn string_list(value: &Value, label: &str, key: &str) -> Result<Vec<String>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| format!("{label} coordinator_lean.{key} must be an array of strings"))?;
    if items.len() > MAX_LIST {
        return Err(format!(
            "{label} coordinator_lean.{key} lists more than {MAX_LIST} entries"
        ));
    }
    let mut list: Vec<String> = Vec::new();
    for item in items {
        let text = item
            .as_str()
            .ok_or_else(|| format!("{label} coordinator_lean.{key} must be an array of strings"))?;
        if list.iter().any(|existing| existing == text) {
            return Err(format!(
                "{label} coordinator_lean.{key} names {text:?} twice"
            ));
        }
        list.push(text.to_owned());
    }
    Ok(list)
}

/// What a lean launch renders its settings for.
pub(crate) struct LeanLaunch<'a> {
    /// The profile's setting.
    pub(crate) policy: &'a LeanPolicy,
    /// The agentctl executable the hook runs.
    pub(crate) agentctl: &'a Path,
    /// The agent registry the agent belongs to.
    pub(crate) registry: &'a Path,
    /// The lean agent's name.
    pub(crate) agent: &'a str,
}

/// Where the rendered settings of lean agent `agent` live: one file per agent, in a directory of
/// its own under the registry.
pub(crate) fn settings_path(registry: &Path, agent: &str) -> PathBuf {
    registry
        .join(SETTINGS_DIRECTORY)
        .join(format!("{agent}.json"))
}

pub(crate) fn shell_quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The registry as one absolute path (#3052): the hook and the rendered
/// `AGENTCTL_REGISTRY` name the same directory whatever working directory
/// a Bash call stands in, so a bare `agentctl` means the registry the hook
/// checked rather than the nearest ancestor or an ambient value.
fn absolute_registry(registry: &Path) -> PathBuf {
    std::path::absolute(registry).unwrap_or_else(|_| registry.to_path_buf())
}

/// The hook command line the settings run before every tool call. It ends in `|| exit 2`, so a
/// hook that cannot run (a missing binary exits 127, a non-blocking error to Claude Code) blocks
/// the call instead of letting it through.
pub(crate) fn hook_command(launch: &LeanLaunch<'_>) -> String {
    let mut words = vec![
        launch.agentctl.display().to_string(),
        "--registry".to_owned(),
        absolute_registry(launch.registry).display().to_string(),
        "lean-hook".to_owned(),
        "--agent".to_owned(),
        launch.agent.to_owned(),
        "--bash-timeout".to_owned(),
        launch.policy.bash_timeout_seconds.to_string(),
    ];
    for lane in &launch.policy.lanes {
        words.push("--lane".to_owned());
        words.push(lane.clone());
    }
    for command in &launch.policy.extra_commands {
        words.push("--extra-command".to_owned());
        words.push(command.clone());
    }
    let quoted: Vec<String> = words.iter().map(String::as_str).map(shell_quote).collect();
    format!("{} || exit 2", quoted.join(" "))
}

/// The settings a lean launch adds: the Bash ceiling, the deny rules and the hook.
pub(crate) fn lean_settings(launch: &LeanLaunch<'_>) -> Value {
    let milliseconds = (launch.policy.bash_timeout_seconds * 1000).to_string();
    let deny: Vec<&str> = DENIED_TOOLS
        .iter()
        .chain(DENIED_BASH.iter())
        .copied()
        .collect();
    json!({
        "env": {
            "BASH_DEFAULT_TIMEOUT_MS": milliseconds,
            "BASH_MAX_TIMEOUT_MS": milliseconds,
            "CLAUDE_CODE_DISABLE_BACKGROUND_TASKS": "1",
            // #3052: a bare agentctl means this registry, and a git read
            // refreshes no index. The lean environment wins the merge.
            "AGENTCTL_REGISTRY": absolute_registry(launch.registry).display().to_string(),
            "GIT_OPTIONAL_LOCKS": "0",
        },
        "permissions": {"deny": deny},
        "hooks": {"PreToolUse": [{
            "matcher": "*",
            "hooks": [{
                "type": "command",
                "command": hook_command(launch),
                "timeout": HOOK_TIMEOUT_SECONDS,
            }],
        }]},
    })
}

fn object_at<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a mut Map<String, Value>, String> {
    object
        .entry(key.to_owned())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or_else(|| format!("{label} {key} must be an object"))
}

fn array_at<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
    label: &str,
) -> Result<&'a mut Vec<Value>, String> {
    object
        .entry(key.to_owned())
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or_else(|| format!("{label} {key} must be an array"))
}

/// Merge the lean settings into an operator's own settings: the lean environment wins, deny lists
/// are united, and the lean PreToolUse hook is appended to any the operator has.
pub(crate) fn merge_settings(base: Value, lean: &Value) -> Result<Value, String> {
    let label = "the profile's --settings";
    let Value::Object(mut merged) = base else {
        return Err(format!("{label} must be a JSON object"));
    };
    if let Some(environment) = lean["env"].as_object() {
        let target = object_at(&mut merged, "env", label)?;
        for (name, value) in environment {
            target.insert(name.clone(), value.clone());
        }
    }
    if let Some(deny) = lean["permissions"]["deny"].as_array() {
        let permissions = object_at(&mut merged, "permissions", label)?;
        let target = array_at(permissions, "deny", label)?;
        for rule in deny {
            if !target.contains(rule) {
                target.push(rule.clone());
            }
        }
    }
    if let Some(entries) = lean["hooks"]["PreToolUse"].as_array() {
        let hooks = object_at(&mut merged, "hooks", label)?;
        let target = array_at(hooks, "PreToolUse", label)?;
        target.extend(entries.iter().cloned());
    }
    // A solo agent's default; the operator's own word stands.
    if let Some(ultracode) = lean.get("ultracode") {
        merged
            .entry("ultracode")
            .or_insert_with(|| ultracode.clone());
    }
    Ok(Value::Object(merged))
}

fn read_operator_settings(value: &str) -> Result<Value, String> {
    if value.trim_start().starts_with('{') {
        return serde_json::from_str(value)
            .map_err(|error| format!("the profile's inline --settings is not JSON: {error}"));
    }
    let path = Path::new(value);
    let size = fs::metadata(path)
        .map_err(|error| format!("cannot read the profile's --settings {value}: {error}"))?
        .len();
    if size > MAX_SETTINGS_BYTES {
        return Err(format!(
            "the profile's --settings {value} is larger than {MAX_SETTINGS_BYTES} bytes"
        ));
    }
    let text = fs::read_to_string(path)
        .map_err(|error| format!("cannot read the profile's --settings {value}: {error}"))?;
    serde_json::from_str(&text)
        .map_err(|error| format!("the profile's --settings {value} is not JSON: {error}"))
}

/// Every settings file agentctl renders for `agent`: lean, and guard-only
/// (#2994). Re-rendering recognises both, so gaining or losing one policy
/// never merges a rendered file into itself or keeps the other's hooks.
fn rendered_paths(registry: &Path, agent: &str) -> [PathBuf; 2] {
    [
        settings_path(registry, agent),
        crate::command_guard::settings_path(registry, agent),
    ]
}

/// The rest of the arguments, every settings value, and the first unit's place.
type SplitSettings = (Vec<String>, Vec<String>, Option<usize>);

/// Split `--settings` units out of `arguments`: the rest, every settings
/// value in order, and where the first unit sat in the rest.
fn split_settings(arguments: &[String]) -> Result<SplitSettings, String> {
    let mut kept = Vec::with_capacity(arguments.len());
    let mut values = Vec::new();
    let mut position = None;
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        if let Some(value) = argument.strip_prefix("--settings=") {
            position.get_or_insert(kept.len());
            values.push(value.to_owned());
            index += 1;
        } else if argument == "--settings" {
            let value = arguments
                .get(index + 1)
                .cloned()
                .ok_or_else(|| "--settings in the launch arguments has no value".to_owned())?;
            position.get_or_insert(kept.len());
            values.push(value);
            index += 2;
        } else {
            kept.push(argument.clone());
            index += 1;
        }
    }
    Ok((kept, values, position))
}

/// Every `--settings` value in `arguments` (empty when a unit has no value).
pub(crate) fn settings_values(arguments: &[String]) -> Vec<String> {
    split_settings(arguments).map_or_else(|_| Vec::new(), |(_, values, _)| values)
}

/// Whether `value` names either settings file agentctl renders for `agent`.
pub(crate) fn is_rendered_settings(value: &str, registry: &Path, agent: &str) -> bool {
    rendered_paths(registry, agent)
        .iter()
        .any(|path| path.display().to_string() == value)
}

/// The one operator `--settings` in `source`, rendered files aside.
fn operator_settings(
    source: &[String],
    registry: &Path,
    agent: &str,
    label: &str,
) -> Result<Option<String>, String> {
    let mut operator: Vec<String> = split_settings(source)?
        .1
        .into_iter()
        .filter(|value| !is_rendered_settings(value, registry, agent))
        .collect();
    if operator.len() > 1 {
        return Err(format!(
            "the launch arguments carry more than one --settings; a {label} launch \
             merges exactly one"
        ));
    }
    Ok(operator.pop())
}

/// Render agentctl-owned Claude settings: write `ours` (the operator's own
/// `--settings` merged with each of `additions` in order) and return the
/// arguments with that one `--settings`.
///
/// `operator_source` is where the operator's settings are read from when a
/// relaunch has one (#2994): the current profile argv, or the `agentctl set`
/// override replacing it. A recorded vector cannot be that source, since a
/// rendered launch replaced the operator's `--settings` with `ours` --
/// reading it back would render from empty and lose the operator's settings
/// on every same-pane restart and headless relaunch, and would keep a stale
/// value after the profile changed it. `None` (a first start) reads the
/// arguments themselves. Either rendered file in the arguments is
/// re-rendered in the same place, never merged into itself.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_rendered_settings(
    arguments: &[String],
    operator_source: Option<&[String]>,
    registry: &Path,
    agent: &str,
    ours: &Path,
    label: &str,
    additions: &[Value],
) -> Result<Vec<String>, String> {
    let ours_text = ours.display().to_string();
    let (mut kept, values, position) = split_settings(arguments)?;
    // Only a rendered unit pins the place; an operator unit is replaced at
    // the end, as a first start has always rendered it.
    let position = position.filter(|_| {
        values
            .iter()
            .any(|value| is_rendered_settings(value, registry, agent))
    });
    let operator = operator_settings(operator_source.unwrap_or(arguments), registry, agent, label)?;
    let mut merged = match operator.as_deref() {
        Some(value) => read_operator_settings(value)?,
        None => Value::Object(Map::new()),
    };
    for addition in additions {
        merged = merge_settings(merged, addition)?;
    }
    let directory = ours
        .parent()
        .expect("a rendered settings path has a directory");
    crate::agent::create_private_directory(directory, "rendered settings", false, true)
        .map_err(|error| error.to_string())?;
    crate::agent::atomic_json(ours, &merged).map_err(|error| error.to_string())?;
    let at = position.unwrap_or(kept.len());
    kept.splice(at..at, ["--settings".to_owned(), ours_text]);
    Ok(kept)
}

/// `arguments` with a stale rendered `--settings` replaced by the operator's
/// current one from `source`, or dropped when there is none (#2994): a
/// profile that lost lean and the guard must not relaunch with the old
/// rendered hooks, nor lose the operator's settings with them. A vector
/// naming no rendered file is ordinary replay and is left alone.
pub(crate) fn restore_operator_settings(
    arguments: &[String],
    source: &[String],
    registry: &Path,
    agent: &str,
) -> Result<Vec<String>, String> {
    if !settings_values(arguments)
        .iter()
        .any(|value| is_rendered_settings(value, registry, agent))
    {
        return Ok(arguments.to_vec());
    }
    let (mut kept, _, position) = split_settings(arguments)?;
    if let Some(operator) = operator_settings(source, registry, agent, "relaunch")? {
        let at = position.unwrap_or(kept.len());
        kept.splice(at..at, ["--settings".to_owned(), operator]);
    }
    Ok(kept)
}

/// Render a lean launch (#2322), through [`apply_rendered_settings`].
#[cfg(test)]
pub(crate) fn apply_launch(
    arguments: &[String],
    launch: &LeanLaunch<'_>,
) -> Result<Vec<String>, String> {
    apply_rendered_settings(
        arguments,
        None,
        launch.registry,
        launch.agent,
        &settings_path(launch.registry, launch.agent),
        "lean",
        &[lean_settings(launch)],
    )
}

/// `arguments` without any `--settings` unit, and without the agentctl-owned
/// strict-MCP arguments when `lean_mcp` (#2322/#2994).
///
/// A relaunch verification compares the rest. The settings unit itself can
/// never compare across generations: a refreshed spec carries the
/// operator's `--settings`, the candidate launched from it carries the
/// rendered file that merged them, and a recorded spec may carry either.
/// The caller checks the unit separately (the candidate's is a rendered
/// file, or exactly the expected one), so stripping it here does not accept
/// an arbitrary settings file. Guard-only keeps its MCP arguments: the guard
/// renders no MCP configuration, so a strict-MCP pin beside it is the
/// profile's and must still compare.
pub(crate) fn without_settings(
    arguments: &[String],
    registry: &Path,
    lean_mcp: bool,
) -> Vec<String> {
    let (arguments, _, _) =
        split_settings(arguments).unwrap_or_else(|_| (arguments.to_vec(), Vec::new(), None));
    if !lean_mcp {
        return arguments;
    }
    let empty_mcp = registry.join("mcp-empty.json").display().to_string();
    let mut kept = Vec::with_capacity(arguments.len());
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        if argument == "--mcp-config" && arguments.get(index + 1) == Some(&empty_mcp) {
            index += 2;
        } else if argument == "--strict-mcp-config" {
            index += 1;
        } else {
            kept.push(argument.clone());
            index += 1;
        }
    }
    kept
}

/// What the hook knows about the agent it guards, from its command line.
#[derive(Clone, Debug)]
pub(crate) struct HookPolicy {
    /// The lean agent's name.
    pub(crate) agent: String,
    /// The registry the agent belongs to, as the hook was given it.
    pub(crate) registry: String,
    /// Longest a Bash call may run, in seconds.
    pub(crate) bash_timeout_seconds: u64,
    /// Extra agents `send` and `interrupt` may name.
    pub(crate) lanes: Vec<String>,
    /// Operator-added read-only commands, split into words.
    pub(crate) extra_commands: Vec<Vec<String>>,
}

impl HookPolicy {
    fn hands(&self) -> String {
        self.lanes
            .iter()
            .find(|lane| lane.ends_with("-hands"))
            .cloned()
            .unwrap_or_else(|| format!("{}-hands", self.agent))
    }

    fn way_out(&self) -> String {
        format!(
            "Hand long, writing or network work to your hands lane: agentctl send {} \
             --queue-only '<request; reply with agentctl send --to-manager>'",
            self.hands()
        )
    }
}

/// The hook's answer for one tool call.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Decision {
    /// No decision: the call goes on to Claude Code's other checks.
    Pass,
    /// Refused, with the reason the model reads.
    Deny(String),
}

impl Decision {
    /// The PreToolUse output for this decision, or `None` to print nothing.
    pub(crate) fn output(&self) -> Option<Value> {
        match self {
            Self::Pass => None,
            Self::Deny(reason) => Some(json!({"hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": reason,
            }})),
        }
    }
}

/// Decide one PreToolUse call. `own_lane(name)` answers whether agent `name` answers to the lean
/// agent through managed_by edges. An input the hook cannot read is an error, which blocks the
/// call (the hook exits non-zero).
pub(crate) fn decide(
    input: &Value,
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<Decision, String> {
    let tool = input["tool_name"]
        .as_str()
        .ok_or("the hook input has no tool_name")?;
    if tool == "Bash" {
        return decide_bash(&input["tool_input"], policy, own_lane);
    }
    if PASS_TOOLS.contains(&tool) {
        return Ok(Decision::Pass);
    }
    Ok(Decision::Deny(format!(
        "coordinator-lean: the {tool} tool is not available to a lean coordinator. {}",
        policy.way_out()
    )))
}

fn decide_bash(
    input: &Value,
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<Decision, String> {
    let command = input["command"]
        .as_str()
        .ok_or("the Bash call has no command")?;
    let limit = policy.bash_timeout_seconds;
    // A present field of the wrong type is input the hook cannot read
    // (#3052), like a missing command; null stands for the absent field.
    // Claude Code's own ceiling still holds either way, so this is
    // fail-closed hygiene, not a second limit.
    let background = match &input["run_in_background"] {
        Value::Null => false,
        Value::Bool(value) => *value,
        _ => return Err("the Bash call's run_in_background is not a boolean".to_owned()),
    };
    let timeout = match &input["timeout"] {
        Value::Null => None,
        value => Some(
            value
                .as_u64()
                .ok_or("the Bash call's timeout is not a whole number of milliseconds")?,
        ),
    };
    if background {
        return Ok(Decision::Deny(format!(
            "coordinator-lean: background Bash is off for a lean coordinator. {}",
            policy.way_out()
        )));
    }
    if let Some(timeout) = timeout {
        if timeout > limit * 1000 {
            return Ok(Decision::Deny(format!(
                "coordinator-lean: Bash calls are limited to {limit} s (this one asked for {} ms). \
                 {}",
                timeout,
                policy.way_out()
            )));
        }
    }
    match classify(command, policy, own_lane) {
        Ok(()) => Ok(Decision::Pass),
        Err(reason) => Ok(Decision::Deny(format!(
            "coordinator-lean: {reason}. A lean coordinator runs only short read-only commands \
             (each Bash call is cut at {limit} s), agentctl send --queue-only and interrupt to its \
             own lanes, and agent-teams messaging. {}",
            policy.way_out()
        ))),
    }
}

/// What a word's text alone does not say (#3052): an unquoted expansion
/// can become several words and an unquoted glob can become several names,
/// where the quoted forms stay one word. Only a rule whose operand count
/// decides a write (`uniq`) reads it; the classifier does not model what
/// either becomes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct WordShape {
    unquoted_expansion: bool,
    glob: bool,
}

/// One lexical piece of a command line.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Token {
    Word(String, WordShape),
    /// `;`, `&&`, `||` or a newline: the next command starts.
    Separator,
    /// `|`: the next command reads this one's output.
    Pipe,
}

fn is_metacharacter(character: char) -> bool {
    character.is_whitespace() || "|&;<>()'\"\\`$#{}".contains(character)
}

/// Check a `$` at `chars[index]`: a plain `$NAME`, `${NAME}`, `$?`, `$1` and similar expand to
/// a value only; command substitution, ANSI-C quoting and parameter operators are refused.
fn check_dollar(chars: &[char], index: usize) -> Result<usize, String> {
    match chars.get(index + 1) {
        Some('(') => Err("command substitution $( ) is not allowed".to_owned()),
        Some('[') => Err("$[ ] arithmetic is not allowed".to_owned()),
        Some('\'' | '"') => Err("$'...' and $\"...\" quoting is not allowed".to_owned()),
        Some('{') => {
            let mut end = index + 2;
            while end < chars.len() && chars[end] != '}' {
                end += 1;
            }
            let name: String = chars[index + 2..end.min(chars.len())].iter().collect();
            let valid = end < chars.len()
                && !name.is_empty()
                && name
                    .chars()
                    .next()
                    .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
                && name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '_');
            if valid {
                Ok(end + 1)
            } else {
                Err("only plain ${NAME} expansion is allowed".to_owned())
            }
        }
        _ => Ok(index + 1),
    }
}

fn redirect_target(chars: &[char], mut index: usize) -> (String, usize) {
    while index < chars.len() && (chars[index] == ' ' || chars[index] == '\t') {
        index += 1;
    }
    let start = index;
    while index < chars.len() && !is_metacharacter(chars[index]) {
        index += 1;
    }
    (chars[start..index].iter().collect(), index)
}

/// Read a redirection whose operator starts at `chars[index]`, with `descriptor` the digits
/// written just before it (if any). Only writes to /dev/null, duplication between descriptors 1
/// and 2, and reading a file are allowed. Returns the index after it.
fn redirection(chars: &[char], index: usize, descriptor: Option<&str>) -> Result<usize, String> {
    let output = chars[index] == '>';
    let mut next = index + 1;
    if let Some(digits) = descriptor {
        if !matches!(digits, "0" | "1" | "2") {
            return Err(format!("redirection of descriptor {digits} is not allowed"));
        }
    }
    if output {
        match chars.get(next) {
            Some('>' | '|') => next += 1,
            Some('&') => {
                let target = chars.get(next + 1).copied();
                return match target {
                    Some('1' | '2')
                        if chars
                            .get(next + 2)
                            .is_none_or(|character| is_metacharacter(*character)) =>
                    {
                        Ok(next + 2)
                    }
                    _ => Err("only >&1 and >&2 duplication is allowed".to_owned()),
                };
            }
            Some('(') => return Err("process substitution >( ) is not allowed".to_owned()),
            _ => {}
        }
        let (target, after) = redirect_target(chars, next);
        if target != "/dev/null" {
            return Err(format!(
                "writing to {} is not allowed (only /dev/null)",
                if target.is_empty() {
                    "a file"
                } else {
                    target.as_str()
                }
            ));
        }
        Ok(after)
    } else {
        match chars.get(next) {
            Some('<') => Err("here-documents and here-strings are not allowed".to_owned()),
            Some('(') => Err("process substitution <( ) is not allowed".to_owned()),
            Some('>' | '&') => Err("this redirection is not allowed".to_owned()),
            _ => {
                let (target, after) = redirect_target(chars, next);
                if target.is_empty() {
                    return Err("an input redirection needs a plain file name".to_owned());
                }
                // Bash, not the filesystem, owns these two paths (#3052):
                // reading one connects. /dev/stdin stays, since a pipe is
                // an ordinary input.
                if target.starts_with("/dev/tcp/") || target.starts_with("/dev/udp/") {
                    return Err("a /dev/tcp or /dev/udp redirection is a network \
                                command"
                        .to_owned());
                }
                next = after;
                Ok(next)
            }
        }
    }
}

/// Split a command line into words and separators, refusing every construct the classifier does
/// not model.
fn tokenize(command: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = command.chars().collect();
    let mut tokens = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut quoted = false;
    let mut shape = WordShape::default();
    let flush = |tokens: &mut Vec<Token>,
                 word: &mut String,
                 in_word: &mut bool,
                 quoted: &mut bool,
                 shape: &mut WordShape| {
        if *in_word {
            tokens.push(Token::Word(std::mem::take(word), *shape));
        }
        *in_word = false;
        *quoted = false;
        *shape = WordShape::default();
    };
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        match character {
            ' ' | '\t' => {
                flush(
                    &mut tokens,
                    &mut word,
                    &mut in_word,
                    &mut quoted,
                    &mut shape,
                );
                index += 1;
            }
            '\n' => {
                flush(
                    &mut tokens,
                    &mut word,
                    &mut in_word,
                    &mut quoted,
                    &mut shape,
                );
                tokens.push(Token::Separator);
                index += 1;
            }
            '#' if !in_word => {
                while index < chars.len() && chars[index] != '\n' {
                    index += 1;
                }
            }
            '\'' => {
                let end = chars[index + 1..]
                    .iter()
                    .position(|character| *character == '\'')
                    .ok_or("an unterminated ' quote")?;
                word.extend(&chars[index + 1..index + 1 + end]);
                in_word = true;
                quoted = true;
                index += end + 2;
            }
            '"' => {
                in_word = true;
                quoted = true;
                index += 1;
                loop {
                    let Some(&inner) = chars.get(index) else {
                        return Err("an unterminated \" quote".to_owned());
                    };
                    match inner {
                        '"' => {
                            index += 1;
                            break;
                        }
                        '\\' => {
                            match chars.get(index + 1) {
                                Some('\n') => {}
                                Some(next @ ('$' | '`' | '"' | '\\')) => word.push(*next),
                                Some(next) => {
                                    word.push('\\');
                                    word.push(*next);
                                }
                                None => return Err("an unterminated \" quote".to_owned()),
                            }
                            index += 2;
                        }
                        '`' => return Err("command substitution ` ` is not allowed".to_owned()),
                        '$' => {
                            let end = check_dollar(&chars, index)?;
                            word.extend(&chars[index..end]);
                            index = end;
                        }
                        _ => {
                            word.push(inner);
                            index += 1;
                        }
                    }
                }
            }
            '\\' => {
                match chars.get(index + 1) {
                    // A line continuation joins the lines and adds nothing to the word.
                    Some('\n') => {}
                    Some(next) => {
                        word.push(*next);
                        in_word = true;
                        quoted = true;
                    }
                    None => return Err("a trailing backslash".to_owned()),
                }
                index += 2;
            }
            '`' => return Err("command substitution ` ` is not allowed".to_owned()),
            '$' => {
                let end = check_dollar(&chars, index)?;
                word.extend(&chars[index..end]);
                in_word = true;
                shape.unquoted_expansion = true;
                index = end;
            }
            '|' => {
                flush(
                    &mut tokens,
                    &mut word,
                    &mut in_word,
                    &mut quoted,
                    &mut shape,
                );
                match chars.get(index + 1) {
                    Some('|') => {
                        tokens.push(Token::Separator);
                        index += 2;
                    }
                    Some('&') => return Err("|& is not allowed".to_owned()),
                    _ => {
                        tokens.push(Token::Pipe);
                        index += 1;
                    }
                }
            }
            '&' => {
                flush(
                    &mut tokens,
                    &mut word,
                    &mut in_word,
                    &mut quoted,
                    &mut shape,
                );
                if chars.get(index + 1) == Some(&'&') {
                    tokens.push(Token::Separator);
                    index += 2;
                } else {
                    return Err("running a command in the background (&) is not allowed".to_owned());
                }
            }
            ';' => {
                flush(
                    &mut tokens,
                    &mut word,
                    &mut in_word,
                    &mut quoted,
                    &mut shape,
                );
                if chars.get(index + 1) == Some(&';') {
                    return Err(";; is not allowed".to_owned());
                }
                tokens.push(Token::Separator);
                index += 1;
            }
            '>' | '<' => {
                let descriptor = if in_word
                    && !quoted
                    && !word.is_empty()
                    && word.chars().all(|digit| digit.is_ascii_digit())
                {
                    let digits = std::mem::take(&mut word);
                    in_word = false;
                    Some(digits)
                } else {
                    flush(
                        &mut tokens,
                        &mut word,
                        &mut in_word,
                        &mut quoted,
                        &mut shape,
                    );
                    None
                };
                index = redirection(&chars, index, descriptor.as_deref())?;
            }
            '(' | ')' => return Err("subshells and ( ) grouping are not allowed".to_owned()),
            '{' | '}' => {
                return Err("unquoted { } (grouping or brace expansion) is not allowed".to_owned())
            }
            '!' if !in_word => {
                return Err("! negation and history expansion are not allowed".to_owned())
            }
            _ => {
                if "*?[".contains(character) {
                    shape.glob = true;
                }
                word.push(character);
                in_word = true;
                index += 1;
            }
        }
    }
    flush(
        &mut tokens,
        &mut word,
        &mut in_word,
        &mut quoted,
        &mut shape,
    );
    Ok(tokens)
}

/// Variables a lean command may set for one command (`TZ=... date`).
fn allowed_assignment(word: &str, policy: &HookPolicy) -> Option<bool> {
    let (name, value) = word.split_once('=')?;
    let identifier = name
        .chars()
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && name
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '_');
    if !identifier {
        return None;
    }
    Some(match name {
        "TZ" | "LANG" | "NO_COLOR" => true,
        "AGENTCTL_AGENT" => value == policy.agent,
        _ => name.starts_with("LC_"),
    })
}

/// Check every command of a command line.
fn classify(
    command: &str,
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let tokens = tokenize(command)?;
    let mut segment: Vec<String> = Vec::new();
    let mut shapes: Vec<WordShape> = Vec::new();
    let mut previous_pipe = false;
    let mut any = false;
    let mut finish = |segment: &mut Vec<String>,
                      shapes: &mut Vec<WordShape>,
                      piped: bool|
     -> Result<(), String> {
        if segment.is_empty() {
            if piped {
                return Err("a pipe with no command on one side".to_owned());
            }
            return Ok(());
        }
        any = true;
        let words = std::mem::take(segment);
        let shapes = std::mem::take(shapes);
        check_command(&words, &shapes, policy, own_lane)
    };
    for token in tokens {
        match token {
            Token::Word(word, shape) => {
                segment.push(word);
                shapes.push(shape);
            }
            Token::Separator => {
                finish(&mut segment, &mut shapes, previous_pipe)?;
                previous_pipe = false;
            }
            Token::Pipe => {
                finish(&mut segment, &mut shapes, true)?;
                previous_pipe = true;
            }
        }
    }
    finish(&mut segment, &mut shapes, previous_pipe)?;
    if any {
        Ok(())
    } else {
        Err("an empty command".to_owned())
    }
}

fn basename(program: &str) -> &str {
    program.rsplit('/').next().unwrap_or(program)
}

/// Programs that only read, accepted with any arguments.
const READ_ONLY_PROGRAMS: [&str; 30] = [
    "cat", "head", "wc", "ls", "stat", "basename", "dirname", "realpath", "readlink", "pwd", "id",
    "whoami", "echo", "true", "false", "nproc", "uptime", "df", "du", "cut", "tr", "comm", "diff",
    "jq", "grep", "egrep", "fgrep", "ps", "pgrep", "column",
];

/// Programs with argument rules of their own.
const RULED_PROGRAMS: [&str; 11] = [
    "tail", "sort", "uniq", "rg", "find", "sed", "date", "file", "printf", "git", "agentctl",
];

/// Whether `word` names the GNU long option `option` (written without its
/// dashes), in full or as an abbreviation of it, with or without `=VALUE`
/// (#3052). GNU getopt accepts any unambiguous abbreviation, so the word
/// is a prefix of the option rather than the other way round. An ambiguous
/// spelling (`sort --c`) refuses too, as the tool itself would, and a safe
/// neighbour (`sort --ch`, `file --ch`) is no prefix of the writing option.
fn gnu_option(word: &str, option: &str) -> bool {
    let Some(name) = word.strip_prefix("--") else {
        return false;
    };
    let name = name.split('=').next().unwrap_or(name);
    !name.is_empty() && option.starts_with(name)
}

/// Whether `word` is `option` exactly, or `option=VALUE`, for a tool that
/// takes no abbreviation (#3052): `rg --pretty` is not `--pre`, and
/// `git log --output-indicator-new=x` is not `--output`.
fn exact_option(word: &str, option: &str) -> bool {
    word == option
        || word
            .strip_prefix(option)
            .is_some_and(|rest| rest.starts_with('='))
}

fn short_cluster_has(word: &str, letters: &str) -> bool {
    word.starts_with('-')
        && !word.starts_with("--")
        && word[1..]
            .chars()
            .any(|character| letters.contains(character))
}

fn check_command(
    words: &[String],
    shapes: &[WordShape],
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let mut start = 0;
    while let Some(word) = words.get(start) {
        match allowed_assignment(word, policy) {
            Some(true) => start += 1,
            Some(false) => {
                return Err(format!(
                    "setting {} for a command is not allowed",
                    word.split('=').next().unwrap_or(word)
                ))
            }
            None => break,
        }
    }
    let words = &words[start..];
    let shapes = &shapes[start..];
    let Some(program) = words.first() else {
        return Err("a variable assignment on its own is not allowed".to_owned());
    };
    // An extra command is the operator's own prefix, spelt as configured
    // (#3052): a program of that name in another directory, bare or under
    // `./`, is not the command the profile listed. Its trailing arguments
    // stay the operator's choice.
    for extra in &policy.extra_commands {
        if !extra.is_empty() && words.len() >= extra.len() && words[..extra.len()] == extra[..] {
            return Ok(());
        }
    }
    let name = basename(program);
    // A name the classifier already judges is judged below, extra or not.
    if !READ_ONLY_PROGRAMS.contains(&name)
        && !RULED_PROGRAMS.contains(&name)
        && name != "agent-teams"
    {
        for extra in &policy.extra_commands {
            if !extra.is_empty()
                && words.len() >= extra.len()
                && basename(&extra[0]) == name
                && words[1..extra.len()] == extra[1..]
            {
                return Err(format!(
                    "the configured extra command is {}; spell it as configured",
                    extra.join(" ")
                ));
            }
        }
    }
    if program.contains('/') {
        let trusted_directory = ["/usr/bin/", "/bin/", "/usr/local/bin/"]
            .iter()
            .any(|directory| {
                program
                    .strip_prefix(directory)
                    .is_some_and(|rest| !rest.contains('/'))
            });
        let suite_tool = matches!(name, "agentctl" | "agent-teams");
        if !(suite_tool || trusted_directory) {
            return Err(format!(
                "{program} is not a lean read-only command (run programs by name, or from \
                 /usr/bin)"
            ));
        }
    }
    let rest = &words[1..];
    if READ_ONLY_PROGRAMS.contains(&name) {
        return Ok(());
    }
    if !RULED_PROGRAMS.contains(&name) && name != "agent-teams" {
        return Err(format!("{name} is not a lean read-only command"));
    }
    match name {
        "tail" => {
            if rest.iter().any(|word| {
                gnu_option(word, "follow")
                    || gnu_option(word, "retry")
                    || short_cluster_has(word, "fF")
            }) {
                return Err("tail -f / --follow is not allowed (it never ends)".to_owned());
            }
            Ok(())
        }
        "sort" => {
            if rest.iter().any(|word| {
                gnu_option(word, "output")
                    || gnu_option(word, "compress-program")
                    || short_cluster_has(word, "o")
            }) {
                return Err("sort -o / --output / --compress-program is not allowed".to_owned());
            }
            Ok(())
        }
        "uniq" => check_uniq(rest, &shapes[1..]),
        "rg" => {
            if rest.iter().any(|word| {
                exact_option(word, "--pre")
                    || word == "--search-zip"
                    || exact_option(word, "--hostname-bin")
                    || short_cluster_has(word, "z")
            }) {
                return Err(
                    "rg --pre, --search-zip (-z) and --hostname-bin run programs".to_owned(),
                );
            }
            Ok(())
        }
        "find" => {
            const ACTIONS: [&str; 9] = [
                "-exec", "-execdir", "-ok", "-okdir", "-delete", "-fprint", "-fprint0", "-fprintf",
                "-fls",
            ];
            if let Some(action) = rest.iter().find(|word| ACTIONS.contains(&word.as_str())) {
                return Err(format!("find {action} is not allowed"));
            }
            Ok(())
        }
        "sed" => check_sed(rest),
        "date" => {
            if rest
                .iter()
                .any(|word| gnu_option(word, "set") || short_cluster_has(word, "s"))
            {
                return Err("date -s / --set is not allowed".to_owned());
            }
            Ok(())
        }
        "file" => {
            if rest
                .iter()
                .any(|word| gnu_option(word, "compile") || short_cluster_has(word, "C"))
            {
                return Err("file -C / --compile writes a magic file".to_owned());
            }
            Ok(())
        }
        "printf" => {
            // The builtin's one assignment spelling (#3052), refused on the
            // terms a plain assignment already is. Only the first word can
            // be it: a format and its arguments are text.
            if rest.first().is_some_and(|word| word.starts_with("-v")) {
                return Err("printf -v sets a variable, which is not allowed".to_owned());
            }
            Ok(())
        }
        "git" => check_git(rest),
        "agentctl" => check_agentctl(rest, policy, own_lane),
        "agent-teams" => check_agent_teams(rest),
        _ => Err(format!("{name} is not a lean read-only command")),
    }
}

/// `uniq [OPTION]... [INPUT [OUTPUT]]` (#3052): its second operand is an
/// output file, so an option's value must not count as one (`uniq -w 5 in`
/// is a read) and a word that can become several must not supply one
/// (`uniq *` in a two-file directory truncates the second file, and an
/// unquoted expansion splits the same way). A quoted expansion or pattern
/// stays one word and stays allowed.
fn check_uniq(rest: &[String], shapes: &[WordShape]) -> Result<(), String> {
    if shapes
        .iter()
        .any(|shape| shape.glob || shape.unquoted_expansion)
    {
        return Err(
            "uniq takes one plain file name: a glob or an unquoted expansion can \
             supply its output file (quote a variable, or read the files with cat)"
                .to_owned(),
        );
    }
    let mut operands = 0;
    let mut options = true;
    let mut index = 0;
    while index < rest.len() {
        let word = rest[index].as_str();
        if options && word == "--" {
            options = false;
        } else if options && word.starts_with("--") {
            // The value options, abbreviations included; an attached
            // `=VALUE` needs no next word.
            if !word.contains('=')
                && ["skip-fields", "skip-chars", "check-chars"]
                    .iter()
                    .any(|option| gnu_option(word, option))
            {
                index += 1;
            }
        } else if options && word.starts_with('-') && word.len() > 1 {
            // A cluster ends at a letter taking a value, attached or next.
            for (offset, letter) in word[1..].char_indices() {
                if "fsw".contains(letter) {
                    if offset + letter.len_utf8() == word.len() - 1 {
                        index += 1;
                    }
                    break;
                }
            }
        } else {
            operands += 1;
        }
        index += 1;
    }
    if operands > 1 {
        return Err("uniq with an output file is not allowed".to_owned());
    }
    Ok(())
}

fn sed_range_script(script: &str) -> bool {
    let address = |text: &str| {
        text == "$" || (!text.is_empty() && text.chars().all(|digit| digit.is_ascii_digit()))
    };
    script
        .split([';', '\n'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .all(|part| {
            let Some(range) = part.strip_suffix('p') else {
                return false;
            };
            let range = range.trim();
            match range.split_once(',') {
                None => address(range),
                Some((first, second)) => {
                    let second = second.trim();
                    address(first.trim())
                        && (address(second)
                            || second.strip_prefix('+').is_some_and(|count| {
                                !count.is_empty() && count.chars().all(|d| d.is_ascii_digit())
                            }))
                }
            }
        })
}

fn check_sed(rest: &[String]) -> Result<(), String> {
    let mut quiet = false;
    let mut scripts: Vec<&str> = Vec::new();
    let mut operands: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        let word = rest[index].as_str();
        if word == "--quiet" || word == "--silent" {
            quiet = true;
        } else if word.starts_with("--in-place") || word.starts_with("--file") {
            return Err("sed -i / --in-place and -f / --file are not allowed".to_owned());
        } else if let Some(script) = word.strip_prefix("--expression=") {
            scripts.push(script);
        } else if word == "--expression" || word == "-e" {
            let script = rest.get(index + 1).ok_or("sed -e needs a script")?;
            scripts.push(script);
            index += 1;
        } else if word.starts_with("--") {
            if !matches!(
                word,
                "--regexp-extended" | "--null-data" | "--separate" | "--posix"
            ) {
                return Err(format!("sed option {word} is not allowed"));
            }
        } else if word.starts_with('-') && word.len() > 1 {
            // A cluster may end in its expression (#3052): `sed -ne 1p f`,
            // or carry the script attached, `sed -n -e1p f`.
            for (offset, letter) in word[1..].char_indices() {
                match letter {
                    'n' => quiet = true,
                    'E' | 'r' | 's' | 'z' | 'u' => {}
                    'e' => {
                        let attached = &word[1 + offset + letter.len_utf8()..];
                        if attached.is_empty() {
                            let script = rest.get(index + 1).ok_or("sed -e needs a script")?;
                            scripts.push(script);
                            index += 1;
                        } else {
                            scripts.push(attached);
                        }
                        break;
                    }
                    _ => return Err(format!("sed option -{letter} is not allowed")),
                }
            }
        } else {
            operands.push(word);
        }
        index += 1;
    }
    if scripts.is_empty() {
        if operands.is_empty() {
            return Err("sed needs a script".to_owned());
        }
        scripts.push(operands.remove(0));
    }
    if !quiet {
        return Err(
            "sed is allowed only with -n and line-range p scripts (sed -n '10,20p' FILE)"
                .to_owned(),
        );
    }
    if let Some(bad) = scripts.iter().find(|script| !sed_range_script(script)) {
        return Err(format!(
            "sed script {bad:?} is not a line-range print (use forms like 10,20p or 5p)"
        ));
    }
    Ok(())
}

/// Whether `word` is a `git grep` short cluster that reaches `-O`, the
/// pager program (#3052): `-nOscript` and `-2Oscript` name it as plainly
/// as `-Oscript`, a digit being a context count Git reads past. A letter
/// taking a value ends the cluster instead, its attached rest the value,
/// so `-eTODO` searches for TODO and `-fTODO` reads patterns from it.
fn git_grep_pager_cluster(word: &str) -> bool {
    let Some(cluster) = word.strip_prefix('-') else {
        return false;
    };
    if cluster.starts_with('-') {
        return false;
    }
    for letter in cluster.chars() {
        match letter {
            'O' => return true,
            // Context counts, a pattern, a pattern file, a match count.
            'A' | 'B' | 'C' | 'e' | 'f' | 'm' => return false,
            _ => {}
        }
    }
    false
}

fn check_git(rest: &[String]) -> Result<(), String> {
    let mut index = 0;
    while let Some(word) = rest.get(index) {
        if !word.starts_with('-') {
            break;
        }
        match word.as_str() {
            "-C" => {
                if rest.get(index + 1).is_none() {
                    return Err("git -C needs a directory".to_owned());
                }
                index += 2;
            }
            "--no-pager" | "-P" | "--no-optional-locks" | "--literal-pathspecs" => index += 1,
            _ => return Err(format!("git option {word} is not allowed")),
        }
    }
    let subcommand = rest
        .get(index)
        .map(String::as_str)
        .ok_or("git needs a subcommand")?;
    let arguments = &rest[index + 1..];
    // The plain options that write or name a program (#3052), exact so a
    // safe neighbour stays a read. `grep -O` takes its program attached as
    // readily as separate and can end a cluster, where a diff `-O` is only
    // an order file. A driver a repository configures and no word names is
    // a residual: no diff here has to spell `--no-textconv`.
    const PROGRAM_OPTIONS: [&str; 8] = [
        "--output",
        "--ext-diff",
        "--upload-pack",
        "--exec",
        "--open-files-in-pager",
        "--textconv",
        "--filters",
        "--show-signature",
    ];
    if let Some(bad) = arguments.iter().find(|word| {
        PROGRAM_OPTIONS
            .iter()
            .any(|option| exact_option(word, option))
            || (subcommand == "grep" && git_grep_pager_cluster(word))
    }) {
        return Err(format!("git {subcommand} {bad} is not allowed"));
    }
    let first = arguments.first().map(String::as_str);
    let allowed = match subcommand {
        "log" | "show" | "status" | "diff" | "rev-parse" | "ls-files" | "ls-tree" | "cat-file"
        | "blame" | "describe" | "merge-base" | "shortlog" | "grep" | "rev-list" | "name-rev"
        | "show-ref" | "for-each-ref" | "count-objects" | "whatchanged" | "cherry" => true,
        "branch" => {
            const WRITES: [&str; 14] = [
                "-d",
                "-D",
                "-m",
                "-M",
                "-c",
                "-C",
                "-f",
                "-u",
                "--delete",
                "--move",
                "--copy",
                "--force",
                "--edit-description",
                "--unset-upstream",
            ];
            let listing = arguments.iter().any(|word| {
                matches!(
                    word.as_str(),
                    "--list"
                        | "-l"
                        | "--contains"
                        | "--no-contains"
                        | "--merged"
                        | "--no-merged"
                        | "--points-at"
                )
            });
            let positional = arguments.iter().any(|word| !word.starts_with('-'));
            !arguments
                .iter()
                .any(|word| WRITES.contains(&word.as_str()) || word.starts_with("--set-upstream"))
                && (listing || !positional)
        }
        "worktree" => first == Some("list"),
        "stash" => matches!(first, Some("list" | "show")),
        "remote" => match first {
            None => true,
            Some("get-url") => true,
            Some(_) => arguments
                .iter()
                .all(|word| matches!(word.as_str(), "-v" | "--verbose")),
        },
        "config" => {
            let reads = arguments.iter().any(|word| {
                matches!(
                    word.as_str(),
                    "--get" | "--get-all" | "--get-regexp" | "--list" | "-l"
                )
            });
            let writes = arguments.iter().any(|word| {
                matches!(
                    word.as_str(),
                    "--add"
                        | "--unset"
                        | "--unset-all"
                        | "--replace-all"
                        | "--edit"
                        | "-e"
                        | "--rename-section"
                        | "--remove-section"
                )
            });
            reads && !writes
        }
        "reflog" => match first {
            None => true,
            Some(word) => word == "show" || word.starts_with('-'),
        },
        _ => false,
    };
    if allowed {
        Ok(())
    } else {
        Err(format!(
            "git {subcommand} is not a read-only git command here"
        ))
    }
}

/// `agentctl send` options that take a value.
const SEND_VALUE_OPTIONS: [&str; 10] = [
    "--file",
    "--message-id",
    "--model",
    "--ttl",
    "--supersede-key",
    "--ready-timeout",
    "--working-timeout",
    "--max-attempts",
    "--boundary-wait",
    "--deadline",
];

fn check_agentctl(
    rest: &[String],
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let mut index = 0;
    while let Some(word) = rest.get(index) {
        if !word.starts_with('-') {
            break;
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (word.as_str(), None),
        };
        match name {
            "--registry" | "--state" => {
                let value = match inline {
                    Some(value) => {
                        index += 1;
                        value
                    }
                    None => {
                        index += 2;
                        rest.get(index - 1)
                            .map(String::as_str)
                            .ok_or("agentctl --registry needs a value")?
                    }
                };
                if value != policy.registry {
                    return Err(
                        "agentctl --registry may name only this agent's own registry \
                         (drop it: the rendered settings already name that one)"
                            .to_owned(),
                    );
                }
            }
            "--show-tokens" => return Err("agentctl --show-tokens is debugging only".to_owned()),
            // The other value globals name a backend or a binary the policy
            // does not know (#3052): a custom Herdr, a tmux socket or a
            // cloud endpoint is an ordinary team, so they parse here rather
            // than passing only by standing after the subcommand. Which
            // binary one names is a residual, not a proof this hook makes.
            "--herdr-bin"
            | "--term-backend"
            | "--tmux-bin"
            | "--tmux-socket"
            | "--agentcloudctl-bin"
            | "--agentterm-bin"
            | "--agentcloud-url"
            | "--from-session" => index += if inline.is_some() { 1 } else { 2 },
            "--help" | "-h" | "--version" | "-V" => return Ok(()),
            _ => return Err(format!("agentctl option {word} is not allowed")),
        }
    }
    let subcommand = rest
        .get(index)
        .map(String::as_str)
        .ok_or("agentctl needs a subcommand")?;
    let arguments = &rest[index + 1..];
    // Every global is clap-global, so the registry check cannot be
    // positional (#3052): `interrupt lane --registry /other` would
    // interrupt, in another team, a lane proved in this one. The registry
    // may stand only before the subcommand, on the terms above; words
    // after `--` are text, as clap reads them. `-C` needs no check here,
    // and that depends on it staying top level only: the loop above refuses
    // it before the subcommand as an option it doesn't know, and clap
    // refuses it after one, so a lean coordinator can't change into another
    // team's directory and interrupt a lane it was never proved in.
    for word in arguments {
        if word == "--" {
            break;
        }
        match word.split('=').next().unwrap_or(word) {
            "--registry" | "--state" => {
                return Err(
                    "agentctl --registry may stand only before the subcommand and \
                     name only this agent's own registry (drop it: the rendered \
                     settings already name that one)"
                        .to_owned(),
                )
            }
            "--show-tokens" => return Err("agentctl --show-tokens is debugging only".to_owned()),
            _ => {}
        }
    }
    match subcommand {
        "status" | "list" | "read" | "capabilities" | "profiles" | "tree" | "approvals"
        | "requests" | "help" | "orientation" | "quickstart" | "userguide" => Ok(()),
        "tail" => {
            if arguments
                .iter()
                .any(|word| word == "--follow" || short_cluster_has(word, "f"))
            {
                Err("agentctl tail --follow is not allowed (it never ends)".to_owned())
            } else {
                Ok(())
            }
        }
        "chat" => match arguments.first().map(String::as_str) {
            Some("sent" | "thread" | "help" | "status" | "health" | "--help" | "-h") => Ok(()),
            Some(other) => Err(format!(
                "agentctl chat {other} is not available to a lean coordinator (reply by \
                 CHAT_REPLY block)"
            )),
            None => Err("agentctl chat needs a subcommand".to_owned()),
        },
        // Exactly the two `adv` equivalents of reads already allowed
        // above, in full. Prefixes don't belong in a security hook:
        // `adv d r` is a shape this policy never proved, however
        // unambiguous the tier finds it, and a bare group or a
        // destructive verb is refused the same way. `-C` is refused
        // here too rather than left to clap, because the words after
        // the verb aren't a prompt this hook has to preserve.
        "adv" => {
            let allowed = matches!(
                (
                    arguments.first().map(String::as_str),
                    arguments.get(1).map(String::as_str),
                ),
                (Some("delivery"), Some("requests")) | (Some("chat"), Some("health"))
            );
            if !allowed {
                return Err(
                    "agentctl adv is not available to a lean coordinator beyond \
                     adv delivery requests and adv chat health, spelled in full"
                        .to_owned(),
                );
            }
            for word in arguments {
                if word == "--" {
                    break;
                }
                if word.starts_with("-C") || word.split('=').next() == Some("--chdir") {
                    return Err("agentctl -C is not allowed".to_owned());
                }
            }
            Ok(())
        }
        "send" => check_send(arguments, policy, own_lane),
        "interrupt" => {
            let target = arguments
                .iter()
                .find(|word| !word.starts_with('-'))
                .ok_or("agentctl interrupt needs an agent name")?;
            require_own_lane(target, policy, own_lane)
        }
        _ => Err(format!(
            "agentctl {subcommand} is not available to a lean coordinator"
        )),
    }
}

fn require_own_lane(
    target: &str,
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    if policy.lanes.iter().any(|lane| lane == target) || own_lane(target) {
        Ok(())
    } else {
        Err(format!(
            "{target} is not one of your lanes (no managed_by edge leads from it to {}, and the \
             profile's coordinator_lean.lanes does not list it); use --to-manager for your \
             manager and agent-teams for other teams",
            policy.agent
        ))
    }
}

fn check_send(
    arguments: &[String],
    policy: &HookPolicy,
    own_lane: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let mut queue_only = false;
    let mut relationship = false;
    let mut to_manager = false;
    let mut raw_slash = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut index = 0;
    while index < arguments.len() {
        let word = arguments[index].as_str();
        if word == "--" {
            positionals.extend(arguments[index + 1..].iter().map(String::as_str));
            break;
        }
        if let Some(option) = word.strip_prefix("--") {
            let (name, inline) = match option.split_once('=') {
                Some((name, _)) => (name, true),
                None => (option, false),
            };
            let name = format!("--{name}");
            match name.as_str() {
                "--queue-only" => queue_only = true,
                "--to-manager" => {
                    relationship = true;
                    to_manager = true;
                }
                "--to-children" => relationship = true,
                "--raw-slash" => raw_slash = true,
                "--deliver-while-working" => {}
                "--urgent" => {
                    return Err(
                        "agentctl send --urgent waits up to a minute for the lane; use \
                         agentctl interrupt for a runaway lane"
                            .to_owned(),
                    )
                }
                option if SEND_VALUE_OPTIONS.contains(&option) => {
                    if !inline {
                        index += 1;
                    }
                }
                other => return Err(format!("agentctl send option {other} is not allowed")),
            }
        } else if word.starts_with('-') && word.len() > 1 {
            return Err(format!("agentctl send option {word} is not allowed"));
        } else {
            positionals.push(word);
        }
        index += 1;
    }
    if !queue_only {
        return Err(
            "agentctl send needs --queue-only here: it returns once the message is queued, while \
             a send that waits for the lane can outlast the Bash time limit and tempt a duplicate"
                .to_owned(),
        );
    }
    // A bare slash command is steering, decided rather than accidental
    // (#3052): it takes the send terms already proved below -- queued, to
    // an own lane or the children, with agentctl's own proved-sender check
    // still to pass -- and never goes to the manager.
    if raw_slash && to_manager {
        return Err(
            "agentctl send --raw-slash may name an own lane or --to-children, \
             not --to-manager"
                .to_owned(),
        );
    }
    if relationship {
        return Ok(());
    }
    let target = positionals
        .first()
        .ok_or("agentctl send needs an agent name")?;
    require_own_lane(target, policy, own_lane)
}

fn check_agent_teams(rest: &[String]) -> Result<(), String> {
    // The globals its own parser extracts (#3052), leading `--json`
    // included. A teams file, routes or state directory is configuration
    // this policy does not know, so none of them is pinned here; a send
    // still proves its sender against that state.
    let mut index = 0;
    while let Some(word) = rest.get(index) {
        match word.as_str() {
            "--teams" | "--routes" | "--state-dir" => index += 2,
            "--json" => index += 1,
            "--help" | "-h" | "--version" => return Ok(()),
            _ => break,
        }
    }
    match rest.get(index).map(String::as_str) {
        Some(
            "send" | "reply" | "status" | "outbox" | "show" | "check" | "coordinators" | "seen"
            | "receipt" | "help",
        ) => Ok(()),
        Some(other) => Err(format!(
            "agent-teams {other} is not available to a lean coordinator"
        )),
        None => Err("agent-teams needs a subcommand".to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> HookPolicy {
        HookPolicy {
            agent: "lead".to_owned(),
            registry: "/team/.agentctl".to_owned(),
            bash_timeout_seconds: 30,
            lanes: vec!["lead-hands".to_owned()],
            extra_commands: vec![vec!["/opt/tool/report".to_owned(), "prompts".to_owned()]],
        }
    }

    fn own(name: &str) -> bool {
        name == "lane-a" || name == "lane-b"
    }

    fn bash(command: &str) -> Decision {
        decide(
            &json!({"tool_name": "Bash", "tool_input": {"command": command}}),
            &policy(),
            &own,
        )
        .unwrap()
    }

    fn allowed(command: &str) {
        assert_eq!(bash(command), Decision::Pass, "{command}");
    }

    fn refused(command: &str) -> String {
        match bash(command) {
            Decision::Deny(reason) => reason,
            Decision::Pass => panic!("{command} was allowed"),
        }
    }

    #[test]
    fn short_read_only_commands_pass() {
        for command in [
            "cat notes.md",
            "sed -n '10,40p' src/main.rs",
            "sed -n -e 5p -e '$p' a.txt",
            "head -n 20 log.txt | tail -n 5",
            "rg -n 'fn main' rs/ 2>/dev/null | head",
            "grep -c foo a b >/dev/null 2>&1",
            "wc -l < notes.md",
            "ls -la ~/x && stat -c %s f",
            "git -C /repo log --oneline -5",
            "git status --short; git diff --stat HEAD~1",
            "git branch --list 'cl-*'",
            "git branch -a",
            "git worktree list",
            "git config --get user.name",
            "TZ=America/New_York date '+%-I:%M %p ET'",
            "find . -name '*.rs' -newer x",
            "sort -u a | uniq -c",
            "jq '.items[] | {name}' f.json",
            "echo \"$HOME/${USER}\"",
            "agentctl status lane-a",
            "/team/bin/agentctl --registry /team/.agentctl read lane-b",
            "agentctl tail lane-a",
            "agentctl chat sent 7591",
            "agentctl chat thread 7591",
            "agentctl send lane-a --queue-only 'H17: run the gate\nreply with --to-manager'",
            "agentctl send --queue-only --to-manager 'done'",
            "agentctl send lead-hands --queue-only --file brief.md",
            "agentctl interrupt lane-b",
            "AGENTCTL_AGENT=lead agentctl send lane-a --queue-only hi",
            "agent-teams send lead@other --text 'status?'",
            "agent-teams reply 42 --text ok",
            "/opt/tool/report prompts --hours 2",
            "cat a # a trailing comment",
            "/usr/bin/cat x",
        ] {
            allowed(command);
        }
    }

    #[test]
    fn writes_network_and_long_running_commands_are_refused() {
        for command in [
            "touch x",
            "rm -rf build",
            "echo hi > notes.md",
            "echo hi >> notes.md",
            "echo hi | tee notes.md",
            "cat a 1>out",
            "sed -i 's/a/b/' f",
            "sed -ni '1p' f",
            "sed -n '1w out' f",
            "sed -n 's/a/b/p' f",
            "sed 's/a/b/' f",
            "find . -delete",
            "find . -name x -exec rm {} ;",
            "tail -f log",
            "tail -n5 -F log",
            "sort -o out in",
            "uniq in out",
            "rg --pre cat x",
            "git -c core.pager=sh log",
            "git fetch origin",
            "git push origin main",
            "git commit -m x",
            "git branch -D old",
            "git branch newname",
            "git diff --output=f",
            "git config user.name x",
            "git stash pop",
            "curl https://example.com",
            "sleep 31",
            "python3 script.py",
            "cargo build",
            "bash -c 'ls'",
            "agentctl start worker --profile p",
            "agentctl stop lane-a",
            "agentctl tail --follow lane-a",
            "agentctl chat reply 7591 --file r.md",
            "agentctl send lane-a 'no queue-only'",
            "agentctl send stranger --queue-only hi",
            "agentctl send lane-a --queue-only --urgent hi",
            "agentctl interrupt stranger",
            "agentctl --registry /other/.agentctl send lane-a --queue-only hi",
            "AGENTCTL_AGENT=someone agentctl send lane-a --queue-only hi",
            "AGENTCTL_REGISTRY=/other agentctl status x",
            "PATH=/tmp ls",
            "X=1",
            "agent-teams resolve 42 --fence",
            "/tmp/x/cat a",
            "./script",
        ] {
            refused(command);
        }
    }

    #[test]
    fn shell_constructs_outside_the_model_are_refused() {
        for (command, why) in [
            ("echo $(rm -rf x)", "command substitution"),
            ("echo \"$(id)\"", "command substitution"),
            ("echo `id`", "command substitution"),
            ("cat <(ls)", "process substitution"),
            ("cat <<EOF\nx\nEOF", "here-documents"),
            ("ls &", "background"),
            ("(cd x; ls)", "subshells"),
            ("{ ls; }", "grouping"),
            ("find . -{delete,print}", "brace"),
            ("! ls", "negation"),
            ("echo ${X:-$(id)}", "plain ${NAME}"),
            ("find . $'-delete'", "quoting"),
            ("echo 'open", "unterminated"),
            ("cat a 3>x", "descriptor"),
            ("ls |& cat", "|&"),
            ("ls | ", "pipe"),
        ] {
            let reason = refused(command);
            assert!(reason.contains(why), "{command}: {reason}");
        }
    }

    #[test]
    fn compound_commands_need_every_part_allowed() {
        allowed("git log -1 && git status");
        refused("git log -1 && rm x");
        refused("cat a; touch b");
        refused("cat a || python3 x");
        refused("ls\ntouch x");
        refused("cat a | sh");
    }

    #[test]
    fn plain_writing_forms_refuse_and_ordinary_reads_stay() {
        // #3052: the plainly spelled forms a cooperative coordinator
        // reaches for by habit. GNU reads an unambiguous abbreviation as
        // the option it names, `uniq`'s second operand is an output file,
        // and Bash owns /dev/tcp in a redirection.
        for command in [
            "sort --o=out in",
            "sort --out=out in",
            "sort --co=script in",
            "sort --compress-prog=script in",
            "tail --f log",
            "tail --fol log",
            "tail --ret log",
            "date --s @0",
            "file -C -m magic",
            "file -cC -m magic",
            "file --comp -m magic",
            "uniq *",
            "uniq *.txt",
            "uniq $FILES",
            "uniq -w 5 in out",
            "printf -v X %s y",
            "printf -vX %s y",
            "head -c 20 < /dev/tcp/127.0.0.1/80",
            "head -c 20 < /dev/udp/127.0.0.1/53",
            "git grep -Oscript needle",
            "git grep -O script needle",
            "git grep -nOscript needle",
            "git grep -nO script needle",
            "git grep -2Oscript needle",
            "git cat-file --textconv HEAD:f.txt",
            "git cat-file --filters HEAD:f.txt",
            "git log --show-signature -1",
            "git diff --ext-diff",
            "git log --output=out -1",
        ] {
            refused(command);
        }
        for command in [
            "sort --ch in",
            "file --ch -m magic",
            "tail -n 5 log",
            "rg --pretty x",
            "rg --pre-glob '*.rs' x src/",
            "rg x *.rs",
            "uniq -w 5 in",
            "uniq -w5 in",
            "uniq --skip-fields 1 in",
            "uniq --skip-fields=1 in",
            "uniq -cf 1 in",
            "uniq -c \"$FILE\"",
            "uniq '*.txt'",
            "sed -ne 1p f",
            "sed -n -e1p f",
            "printf '%s' -v",
            "printf -- -v",
            "cat *.md",
            "ls ~/x",
            "find . -name '*.rs'",
            "git -C \"$REPO\" log -1",
            "git log --output-indicator-new=x -1",
            "git diff --no-textconv",
            "git grep -eTODO",
            "git grep -neTODO",
            "git grep -fTODO",
            "git diff -O order",
            "git branch --sort=-committerdate",
            "git status --short",
            "head -n 5 < /dev/stdin",
        ] {
            allowed(command);
        }
    }

    #[test]
    fn the_registry_is_the_rendered_one_and_an_extra_command_is_exact() {
        for command in [
            "agentctl interrupt lane-a --registry /other/.agentctl",
            "agentctl status lane-a --registry /other/.agentctl",
            "agentctl status lane-a --state /other/.agentctl",
            "agentctl chat status --registry /other/.agentctl",
            "agentctl status lane-a --registry=/team/.agentctl",
            "agentctl --state /other/.agentctl status lane-a",
            "agentctl status lane-a --show-tokens",
            "agentctl --show-tokens status lane-a",
            "agentctl send stranger --queue-only --raw-slash /compact",
            "agentctl send --queue-only --to-manager --raw-slash /compact",
            "/probe/report prompts --hours 2",
            "./report prompts x",
            "report prompts",
        ] {
            refused(command);
        }
        let reason = refused("/probe/report prompts --hours 2");
        assert!(reason.contains("/opt/tool/report prompts"), "{reason}");
        for command in [
            "agentctl --registry /team/.agentctl status lane-a",
            "agentctl --state /team/.agentctl status lane-a",
            "agentctl --herdr-bin /custom/herdr status lane-a",
            "agentctl --term-backend tmux --tmux-socket work status lane-a",
            "agentctl send lane-a --queue-only --raw-slash /compact",
            "agentctl send --queue-only --to-children --raw-slash /compact",
            "agentctl send lane-a --queue-only -- --registry",
            "agent-teams --json status",
            "agent-teams status --json",
            "/opt/tool/report prompts --hours 2",
        ] {
            allowed(command);
        }
    }

    #[test]
    fn adv_allows_two_exact_reads_and_nothing_else() {
        // The new help spells these reads under `adv`, so a lean
        // coordinator copying it shouldn't hit a wall. Everything
        // else about the tier stays outside the policy: prefixes in
        // particular, since a shape the hook never proved isn't made
        // safe by the tier finding it unambiguous.
        for command in [
            "agentctl adv delivery requests",
            "agentctl adv delivery requests --json",
            "agentctl adv chat health",
            "agentctl adv chat health --bridge-state /team/state --json",
            "agentctl --registry /team/.agentctl adv chat health",
            // The old spellings the equivalents match.
            "agentctl requests --json",
            "agentctl chat health",
        ] {
            allowed(command);
        }
        for command in [
            "agentctl adv",
            "agentctl adv delivery",
            "agentctl adv d requests",
            "agentctl adv delivery req",
            "agentctl adv c health",
            "agentctl adv chat hea",
            "agentctl adv ops watch-agents",
            "agentctl adv recovery restore",
            "agentctl adv chat run --bridge-state /team/state",
            "agentctl adv chat retire R7 --reason stale",
            "agentctl adv delivery cancel lane-a m1",
            "agentctl adv delivery requests --registry /other/.agentctl",
            "agentctl adv chat health --show-tokens",
            // `-C` anywhere: before the tier, inside it, and after
            // the verb, where clap would refuse it anyway.
            "agentctl -C /other adv chat health",
            "agentctl adv -C /other chat health",
            "agentctl adv chat -C /other health",
            "agentctl adv chat health -C /other",
            "agentctl adv chat health -C/other",
            "agentctl adv delivery requests --chdir=/other",
        ] {
            refused(command);
        }
    }

    #[test]
    fn changing_directory_is_refused_in_every_spelling() {
        // `-C` would move the whole command, registry discovery included,
        // into a directory this policy never proved. It isn't a global
        // option, so clap itself refuses it after the subcommand (a CLI
        // test pins that) and this hook has to refuse it before one, in
        // every spelling clap accepts and beside a registry that is this
        // agent's own.
        for command in [
            "agentctl -C /other interrupt lane-a",
            "agentctl -C/other interrupt lane-a",
            "agentctl -C=/other interrupt lane-a",
            "agentctl --chdir /other interrupt lane-a",
            "agentctl --chdir=/other interrupt lane-a",
            "agentctl -C /other status lane-a",
            "agentctl -C .. send lane-a --queue-only hi",
            "agentctl --registry /team/.agentctl -C /other status lane-a",
            "agentctl -C /other --registry /team/.agentctl status lane-a",
        ] {
            refused(command);
        }
        // The word itself isn't the problem: text after `--` is a prompt.
        allowed("agentctl send lane-a --queue-only -- -C /other");
    }

    #[test]
    fn rendered_settings_pin_the_registry_and_optional_git_locks() {
        let policy = LeanPolicy::default();
        let launch = LeanLaunch {
            policy: &policy,
            agentctl: Path::new("/a/agentctl"),
            registry: Path::new("relative/.agentctl"),
            agent: "lead",
        };
        let settings = lean_settings(&launch);
        let registry = settings["env"]["AGENTCTL_REGISTRY"].as_str().unwrap();
        assert!(Path::new(registry).is_absolute(), "{registry}");
        assert!(registry.ends_with("relative/.agentctl"), "{registry}");
        assert_eq!(settings["env"]["GIT_OPTIONAL_LOCKS"], "0");
        let command = settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"]
            .as_str()
            .unwrap();
        assert!(command.contains(registry), "{command}");
        // The lean environment wins the operator merge, by the same rule
        // that keeps the Bash ceiling.
        let merged = merge_settings(
            json!({"env": {"AGENTCTL_REGISTRY": "/other", "GIT_OPTIONAL_LOCKS": "1"}}),
            &settings,
        )
        .unwrap();
        assert_eq!(merged["env"]["AGENTCTL_REGISTRY"], registry);
        assert_eq!(merged["env"]["GIT_OPTIONAL_LOCKS"], "0");
    }

    #[test]
    fn timeouts_and_background_are_refused_before_classification() {
        let decision = decide(
            &json!({"tool_name": "Bash", "tool_input": {"command": "ls", "timeout": 120000}}),
            &policy(),
            &own,
        )
        .unwrap();
        let Decision::Deny(reason) = decision else {
            panic!("long timeout allowed")
        };
        assert!(reason.contains("limited to 30 s"), "{reason}");
        assert!(
            reason.contains("agentctl send lead-hands --queue-only"),
            "{reason}"
        );
        assert_eq!(
            decide(
                &json!({"tool_name": "Bash", "tool_input": {"command": "ls", "timeout": 30000}}),
                &policy(),
                &own,
            )
            .unwrap(),
            Decision::Pass
        );
        let decision = decide(
            &json!({"tool_name": "Bash", "tool_input": {"command": "ls", "run_in_background": true}}),
            &policy(),
            &own,
        )
        .unwrap();
        assert!(matches!(decision, Decision::Deny(reason) if reason.contains("background")));
        // A present field of the wrong type is input the hook cannot read;
        // null is the absent field it stands for.
        for input in [
            json!({"command": "ls", "timeout": 120000.0}),
            json!({"command": "ls", "timeout": "120000"}),
            json!({"command": "ls", "timeout": -1}),
            json!({"command": "ls", "run_in_background": "true"}),
            json!({"command": "ls", "run_in_background": 1}),
        ] {
            assert!(
                decide(
                    &json!({"tool_name": "Bash", "tool_input": input}),
                    &policy(),
                    &own
                )
                .is_err(),
                "{input}"
            );
        }
        assert_eq!(
            decide(
                &json!({"tool_name": "Bash",
                        "tool_input": {"command": "ls", "timeout": null,
                                       "run_in_background": null}}),
                &policy(),
                &own,
            )
            .unwrap(),
            Decision::Pass
        );
    }

    #[test]
    fn tools_pass_or_are_refused_by_name_and_bad_input_is_an_error() {
        for tool in PASS_TOOLS {
            assert_eq!(
                decide(
                    &json!({"tool_name": tool, "tool_input": {}}),
                    &policy(),
                    &own
                )
                .unwrap(),
                Decision::Pass
            );
        }
        for tool in [
            "Write",
            "Edit",
            "Task",
            "WebFetch",
            "mcp__x__y",
            "SomethingNew",
        ] {
            let decision = decide(
                &json!({"tool_name": tool, "tool_input": {}}),
                &policy(),
                &own,
            )
            .unwrap();
            assert!(matches!(decision, Decision::Deny(_)), "{tool}");
        }
        assert!(decide(&json!({"tool_input": {}}), &policy(), &own).is_err());
        assert!(decide(
            &json!({"tool_name": "Bash", "tool_input": {}}),
            &policy(),
            &own
        )
        .is_err());
    }

    #[test]
    fn the_deny_output_is_the_pre_tool_use_shape() {
        let output = Decision::Deny("no".to_owned()).output().unwrap();
        assert_eq!(output["hookSpecificOutput"]["hookEventName"], "PreToolUse");
        assert_eq!(output["hookSpecificOutput"]["permissionDecision"], "deny");
        assert_eq!(
            output["hookSpecificOutput"]["permissionDecisionReason"],
            "no"
        );
        assert!(Decision::Pass.output().is_none());
    }

    #[test]
    fn policies_parse_with_defaults_and_refuse_mistakes() {
        assert_eq!(policy_from_value(None, "p").unwrap(), None);
        assert_eq!(policy_from_value(Some(&json!(false)), "p").unwrap(), None);
        assert_eq!(
            policy_from_value(Some(&json!(true)), "p").unwrap(),
            Some(LeanPolicy::default())
        );
        let parsed = policy_from_value(
            Some(
                &json!({"bash_timeout_seconds": 20, "extra_commands": ["/opt/t report"],
                          "lanes": ["lead-hands"]}),
            ),
            "p",
        )
        .unwrap()
        .unwrap();
        assert_eq!(parsed.bash_timeout_seconds, 20);
        assert_eq!(parsed.extra_commands, vec!["/opt/t report".to_owned()]);
        assert_eq!(parsed.lanes, vec!["lead-hands".to_owned()]);
        for bad in [
            json!("yes"),
            json!({"bash_timeout_seconds": 5}),
            json!({"bash_timeout_seconds": 61}),
            json!({"bash_timeout_seconds": "30"}),
            json!({"extra_commands": ["rm -rf; x"]}),
            json!({"extra_commands": "x"}),
            json!({"lanes": ["Bad Name"]}),
            json!({"lanes": ["a", "a"]}),
            json!({"other": 1}),
        ] {
            assert!(policy_from_value(Some(&bad), "p").is_err(), "{bad}");
        }
    }

    fn scratch(label: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "agentctl-lean-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        crate::agent::create_private_directory(&root, "test registry", true, false).unwrap();
        root
    }

    #[test]
    fn a_launch_renders_one_settings_file_and_merges_the_operators() {
        let registry = scratch("render");
        let operator = registry.join("operator.json");
        fs::write(
            &operator,
            r#"{"env": {"KEEP": "1", "BASH_MAX_TIMEOUT_MS": "600000"},
                "permissions": {"deny": ["Bash(gh:*)"], "allow": ["Read"]},
                "hooks": {"PreToolUse": [{"matcher": "Bash", "hooks": []}], "Stop": []}}"#,
        )
        .unwrap();
        let policy = LeanPolicy {
            bash_timeout_seconds: 25,
            extra_commands: vec!["/opt/t report".to_owned()],
            lanes: vec!["lead-hands".to_owned()],
        };
        let launch = LeanLaunch {
            policy: &policy,
            agentctl: Path::new("/snap/bin/agentctl"),
            registry: &registry,
            agent: "lead",
        };
        let arguments: Vec<String> = [
            "--dangerously-skip-permissions",
            "--settings",
            operator.to_str().unwrap(),
            "--model",
            "m",
        ]
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
        let rendered = apply_launch(&arguments, &launch).unwrap();
        let path = settings_path(&registry, "lead");
        assert_eq!(
            rendered,
            vec![
                "--dangerously-skip-permissions".to_owned(),
                "--model".to_owned(),
                "m".to_owned(),
                "--settings".to_owned(),
                path.display().to_string(),
            ]
        );
        let settings: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(settings["env"]["KEEP"], "1");
        assert_eq!(settings["env"]["BASH_MAX_TIMEOUT_MS"], "25000");
        assert_eq!(settings["env"]["BASH_DEFAULT_TIMEOUT_MS"], "25000");
        assert_eq!(settings["env"]["CLAUDE_CODE_DISABLE_BACKGROUND_TASKS"], "1");
        let deny = settings["permissions"]["deny"].as_array().unwrap();
        assert_eq!(deny[0], "Bash(gh:*)");
        assert!(deny.contains(&json!("Write")) && deny.contains(&json!("Bash(sudo:*)")));
        assert_eq!(settings["permissions"]["allow"], json!(["Read"]));
        let hooks = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(hooks.len(), 2);
        let command = hooks[1]["hooks"][0]["command"].as_str().unwrap();
        assert!(
            command.starts_with("'/snap/bin/agentctl' '--registry' '"),
            "{command}"
        );
        assert!(command.contains("'lean-hook' '--agent' 'lead' '--bash-timeout' '25'"));
        assert!(command.contains("'--lane' 'lead-hands' '--extra-command' '/opt/t report'"));
        assert!(command.ends_with(" || exit 2"), "{command}");
        assert_eq!(settings["hooks"]["Stop"], json!([]));
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // Rendering the rendered arguments again never merges the file into itself.
        let again = apply_launch(&rendered, &launch).unwrap();
        assert_eq!(again, rendered);
        let settings: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(settings["hooks"]["PreToolUse"].as_array().unwrap().len(), 1);
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn inline_settings_merge_and_two_operator_settings_refuse() {
        let registry = scratch("inline");
        let policy = LeanPolicy::default();
        let launch = LeanLaunch {
            policy: &policy,
            agentctl: Path::new("/a/agentctl"),
            registry: &registry,
            agent: "lead",
        };
        let rendered =
            apply_launch(&["--settings={\"env\":{\"A\":\"b\"}}".to_owned()], &launch).unwrap();
        assert_eq!(rendered.len(), 2);
        let settings: Value =
            serde_json::from_str(&fs::read_to_string(settings_path(&registry, "lead")).unwrap())
                .unwrap();
        assert_eq!(settings["env"]["A"], "b");
        assert_eq!(settings["env"]["BASH_MAX_TIMEOUT_MS"], "30000");
        assert!(apply_launch(
            &[
                "--settings={}".to_owned(),
                "--settings".to_owned(),
                "{}".to_owned()
            ],
            &launch
        )
        .is_err());
        assert!(apply_launch(&["--settings=[1]".to_owned()], &launch).is_err());
        assert!(apply_launch(&["--settings".to_owned()], &launch).is_err());
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn rendered_arguments_are_stripped_for_comparison_and_kept_in_place() {
        let registry = scratch("strip");
        let policy = LeanPolicy::default();
        let launch = LeanLaunch {
            policy: &policy,
            agentctl: Path::new("/a/agentctl"),
            registry: &registry,
            agent: "lead",
        };
        let ours = settings_path(&registry, "lead").display().to_string();
        let empty = registry.join("mcp-empty.json").display().to_string();
        let recorded: Vec<String> = [
            "--resume",
            "s",
            "--settings",
            &ours,
            "--strict-mcp-config",
            "--mcp-config",
            &empty,
            "--model",
            "m",
        ]
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
        assert_eq!(
            without_settings(&recorded, &registry, true),
            vec!["--resume", "s", "--model", "m"]
        );
        // The operator's settings go too (#2994): a refreshed spec carries
        // them where its candidate carries the rendered merge, so the unit
        // is checked separately and never compared here.
        let other = vec!["--settings".to_owned(), "/x.json".to_owned()];
        assert!(without_settings(&other, &registry, true).is_empty());
        assert_eq!(settings_values(&other), vec!["/x.json".to_owned()]);
        assert!(is_rendered_settings(&ours, &registry, "lead"));
        assert!(!is_rendered_settings("/x.json", &registry, "lead"));
        let rendered = apply_launch(&recorded, &launch).unwrap();
        assert_eq!(rendered, recorded, "re-rendering keeps the argument order");
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn quoting_survives_single_quotes_in_paths() {
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
    }
}
