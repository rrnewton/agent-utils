//! Strict project-local launch profiles.
use serde::de::{Error as _, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::agent::AgentError;
use crate::error::AdapterError;
use crate::subagents::CloudLaunch;

pub(crate) const SCHEMA: &str = "agentctl-profiles/v1";
const PROFILE_PATH: &str = ".agentctl/profiles.json";
const SHARED_PROFILE_PATH: &str = "agentctl-profiles.json";
const MAX_CONFIG_BYTES: u64 = 256 * 1024;
const SYSTEM_GIT: &str = "/usr/bin/git";

fn fail(message: impl Into<String>) -> AgentError {
    AgentError::Delivery(message.into())
}

#[derive(Clone, Debug)]
pub(crate) struct LaunchProfile {
    pub(crate) name: String,
    pub(crate) harness: String,
    pub(crate) mode: String,
    pub(crate) model: Option<String>,
    pub(crate) reasoning_effort: Option<String>,
    pub(crate) argv: Vec<String>,
    pub(crate) environment: Vec<String>,
    /// Agentcloud settings; present exactly when `harness` is `agentcloud`.
    pub(crate) cloud: Option<CloudLaunch>,
    /// `false` turns off the `created_by` and `managed_by` edges `start` records.
    pub(crate) record_edges: Option<bool>,
    /// `true` records the agent as pinned (a persistent lane) at `start` (#917 chat-bang-commands).
    pub(crate) pinned: Option<bool>,
    /// `true` boxes the agent to its wrkslots slot at `start` (#1205 lane-write-sandbox):
    /// the slot is derived from `--cwd` inside `worktrees/slots/<name>`, and a `root`
    /// project isolation is coerced to `userns` for harnesses with no root relay.
    /// Default off: no profile boxes unless it opts in.
    pub(crate) write_sandbox: bool,
    /// Isolation for the write-sandbox box; `None` uses the project's configured isolation.
    pub(crate) slot_isolation: Option<String>,
    /// Variable names this profile additionally requires at launch (#1429 launch-required-env).
    pub(crate) required_env: Vec<String>,
    /// Owner-declared off-limits paths masked at launch (#2163
    /// agentctl-profile-masked-paths); empty means no masking, as before.
    pub(crate) masked_paths: Vec<String>,
    /// Environment variables removed from the session at launch (#2163):
    /// a profile can unset a root-naming variable so plugins do not
    /// default to an off-limits path.
    pub(crate) unset_env: Vec<String>,
    /// Start the harness with no MCP servers (#2163): agentctl renders
    /// the per-harness form at launch (Claude strict-MCP with an
    /// agentctl-owned empty config; Codex per-server disables). Off by
    /// default; a profile opts in explicitly.
    pub(crate) no_mcp_servers: bool,
    /// MCP config file a Claude launch is pinned to with
    /// `--strict-mcp-config --mcp-config <path>` (#2558); Claude only.
    /// `None` launches as before.
    pub(crate) strict_mcp_config: Option<String>,
    /// Coordinator-lean launch (#2322): agentctl renders a settings file with a Bash
    /// time ceiling, tool denies and the `lean-hook`. Claude only; implies
    /// `no_mcp_servers`. `None` launches as before.
    pub(crate) coordinator_lean: Option<crate::lean::LeanPolicy>,
    /// Command guard (#2994): a PreToolUse hook refusing process
    /// substitution, `/dev/` paths and a filler `| head -0`, and with
    /// configured roots (#2999) a recursive walk of a protected root.
    /// Claude only, off by default; composes with `coordinator_lean`.
    pub(crate) command_guard: Option<crate::command_guard::GuardPolicy>,
}

/// The roles a launch profile may give its agents (#897 chat-latency-stamps).
pub(crate) const ROLES: [&str; 4] = ["coordinator", "liaison", "coordinator-hands", "worker"];
/// The protocols a launch profile may give its agents: whether the agent runs its own tools or
/// hands them to other agents (#897).
pub(crate) const PROTOCOLS: [&str; 2] = ["self-tooling", "hands-delegating"];

/// One approval selector in launch arguments, as the token range it
/// covers and whether it selects a bypass. Only Muse and Claude have
/// selectors agentctl judges this way: their `set` repair and its
/// allow-list exception both work selector by selector, while the
/// other harnesses keep the plain flag rule below.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ApprovalSelector {
    start: usize,
    end: usize,
    bypass: bool,
}

/// Every approval selector in `argv`, in order. Muse takes `--yolo`,
/// `--disable-approval`, and `--approval-mode` with a value; Claude
/// takes `--dangerously-skip-permissions` and `--permission-mode` with
/// a value. The valued option consumes the next token only when that
/// token isn't another `--` option, as `serve_launch` reads it, so a
/// bare `--approval-mode --yolo` still sees the `--yolo`. A selector
/// agentctl can't read as a bypass — an unknown mode, no value at all,
/// a bare flag given `=value` — counts as a non-bypass selector, which
/// is the safe reading: the harness would refuse it or ask.
fn approval_selectors(harness: &str, argv: &[String]) -> Vec<ApprovalSelector> {
    let (bare, option, bypass_value): (&[&str], &str, &str) = match harness {
        "muse" => (
            &["--yolo", "--disable-approval"],
            "--approval-mode",
            "never",
        ),
        "claude" => (
            &["--dangerously-skip-permissions"],
            "--permission-mode",
            "bypassPermissions",
        ),
        _ => return Vec::new(),
    };
    let mut selectors = Vec::new();
    let mut index = 0;
    while index < argv.len() {
        let item = &argv[index];
        if bare.contains(&item.as_str()) {
            selectors.push(ApprovalSelector {
                start: index,
                end: index + 1,
                bypass: true,
            });
        } else if bare.iter().any(|flag| {
            item.strip_prefix(flag)
                .is_some_and(|rest| rest.starts_with('='))
        }) {
            selectors.push(ApprovalSelector {
                start: index,
                end: index + 1,
                bypass: false,
            });
        } else if item == option {
            let value = argv.get(index + 1).filter(|value| !value.starts_with("--"));
            let end = if value.is_some() {
                index + 2
            } else {
                index + 1
            };
            selectors.push(ApprovalSelector {
                start: index,
                end,
                bypass: value.is_some_and(|value| value == bypass_value),
            });
            index = end;
            continue;
        } else if let Some(value) = item
            .strip_prefix(option)
            .and_then(|rest| rest.strip_prefix('='))
        {
            selectors.push(ApprovalSelector {
                start: index,
                end: index + 1,
                bypass: value == bypass_value,
            });
        }
        index += 1;
    }
    selectors
}

/// The selector a Muse launch actually runs on, as one argument (a split
/// `--approval-mode never` joins to `--approval-mode=never`). Order
/// matters here, because the last approval flag wins on the wire, so
/// this is never merely the first bypass the arguments mention.
pub(crate) fn muse_effective_approval_selector(argv: &[String]) -> Option<String> {
    let selector = *approval_selectors("muse", argv).last()?;
    let tokens = &argv[selector.start..selector.end];
    Some(if tokens.len() == 2 {
        format!("{}={}", tokens[0], tokens[1])
    } else {
        tokens[0].clone()
    })
}

/// `argv` repaired onto a permission bypass (#3176 headless-muse-bypass), or
/// `None` for a harness with no repair form. Selectors that aren't a
/// bypass go, a bypass the operator chose stays exactly as chosen —
/// `--yolo` drops the sandbox while `--approval-mode=never` doesn't —
/// and the plain bypass is added only when nothing bypassing remains.
pub(crate) fn repaired_permission_bypass(harness: &str, argv: &[String]) -> Option<Vec<String>> {
    let addition = match harness {
        "muse" => "--approval-mode=never",
        "claude" => "--permission-mode=bypassPermissions",
        _ => return None,
    };
    let selectors = approval_selectors(harness, argv);
    let bypassing = selectors.iter().any(|selector| selector.bypass);
    let mut out = argv.to_vec();
    for selector in selectors.iter().rev().filter(|selector| !selector.bypass) {
        drop(out.drain(selector.start..selector.end));
    }
    if !bypassing {
        out.push(addition.to_owned());
    }
    Some(out)
}

/// The permission-bypass flag each harness must carry (#1822
/// agentctl-profile-requires-bypass, owner rule 2026-11-17), as verified
/// against the harness's real `--help`: claude takes
/// `--dangerously-skip-permissions` or `--permission-mode bypassPermissions`,
/// codex takes `--dangerously-bypass-approvals-and-sandbox` or `--yolo`, agy
/// takes `--dangerously-skip-permissions`, and muse takes an effective
/// `--approval-mode never`, `--disable-approval`, or `--yolo`. Claude and
/// Muse are both judged on the last approval selector, since that's the
/// one the launch runs on.
/// `None` means the arguments already bypass, or that no requirement is
/// known for the harness: agentcloud has no permission-bypass equivalent
/// (`agentcloudctl create --dangerously-skip-sandbox` is a sandbox switch,
/// not permissions), and a harness agentctl knows no approval flag for
/// isn't judged here.
pub(crate) fn permission_bypass_flag(harness: &str, argv: &[String]) -> Option<&'static str> {
    match harness {
        "claude" => {
            // Last selector, as for Muse: a later dontAsk isn't kept
            // harmless only by the renderer's good manners.
            if approval_selectors("claude", argv)
                .last()
                .is_some_and(|selector| selector.bypass)
            {
                None
            } else {
                Some("--dangerously-skip-permissions (or --permission-mode bypassPermissions)")
            }
        }
        "codex" => {
            if argv.iter().any(|item| {
                item == "--dangerously-bypass-approvals-and-sandbox" || item == "--yolo"
            }) {
                None
            } else {
                Some("--dangerously-bypass-approvals-and-sandbox (or --yolo)")
            }
        }
        "agy" => {
            if argv
                .iter()
                .any(|item| item == "--dangerously-skip-permissions")
            {
                None
            } else {
                Some("--dangerously-skip-permissions")
            }
        }
        "muse" => {
            // The last selector is the mode the wire runs on, so a later
            // `on-request` undoes an earlier bypass (#3176 headless-muse-bypass).
            if approval_selectors("muse", argv)
                .last()
                .is_some_and(|selector| selector.bypass)
            {
                None
            } else {
                Some("--approval-mode never (or --disable-approval, or --yolo)")
            }
        }
        _ => None,
    }
}

/// Refuse a launch whose arguments carry no permission-bypass flag (#1822).
/// The message names the launch, the harness, and the exact flag to add.
pub(crate) fn require_permission_bypass(
    label: &str,
    harness: &str,
    argv: &[String],
) -> Result<(), AgentError> {
    match permission_bypass_flag(harness, argv) {
        Some(flag) => Err(fail(format!(
            "{label} (harness {harness:?}) has no permission-bypass flag: add {flag} to its argv (every agent runs on bypass permissions; without it the harness can park on a permission prompt with nobody answering)"
        ))),
        None => Ok(()),
    }
}

/// Refuse a recorded headless launch with no effective bypass
/// (#3176 headless-muse-bypass). Unlike a start, a wrapper launch runs a
/// record somebody already made, often under `Restart=on-failure`, so
/// the journal line names the repair command rather than a flag to add
/// to argv the operator may not even have a profile for. A harness the
/// rule knows no flag for passes naturally.
pub(crate) fn require_headless_permission_bypass(
    name: &str,
    harness: &str,
    argv: &[String],
) -> Result<(), AgentError> {
    match permission_bypass_flag(harness, argv) {
        Some(flag) => Err(fail(format!(
            "headless agent {name:?} (harness {harness:?}) has no effective permission-bypass flag ({flag}): repair the record with `agentctl set {name} --repair-permission-bypass`, then try again (every agent runs on bypass permissions; without it the harness asks before tool calls and nobody answers)"
        ))),
        None => Ok(()),
    }
}

/// Why a turn-runner Muse worker can't take a turn, when its recorded
/// arguments have no effective bypass (#3176 headless-muse-bypass). The
/// message names both real repairs, because this row may belong to a
/// standalone runtime or to an agentctl-managed one in its own home.
pub(crate) fn turn_runner_bypass_refusal(name: &str, argv: &[String]) -> Option<String> {
    permission_bypass_flag("muse", argv).map(|flag| {
        format!(
            "headless Muse worker {name:?} has no effective permission-bypass flag ({flag}): repair it with `herdr-subagents repair-permission-bypass {name}`, or with `agentctl set {name} --repair-permission-bypass` in the Rust edition when agentctl manages it, then try again"
        )
    })
}

/// Why no permission-bypass flag can be required of this harness (#1822):
/// a warning, never a refusal. Only agentcloud is known to have no
/// equivalent; other unlisted harnesses return `None`.
pub(crate) fn permission_bypass_warning(harness: &str) -> Option<&'static str> {
    (harness == "agentcloud").then_some(
        "no bypass flag known: agentcloudctl has no permission-bypass or approval-off option (--dangerously-skip-sandbox is a sandbox switch, not permissions), so agentctl cannot require one for this harness",
    )
}

/// Why a launch with these arguments can still park its turn on a blocking
/// question tool, when agentctl can tell from the arguments alone (#1158
/// coordinator-never-blocks). Only Muse is detectable here: its
/// `request_user_input` is withheld per run by `--disable-request-user-input`
/// and Muse has no persistent settings key for it. Claude Code's
/// AskUserQuestion is denied in its own settings files and Codex's
/// request_user_input in its host config (`tools.experimental_request_user_input`),
/// neither of which a profile's arguments show; the userguide names both.
pub(crate) fn blocking_question_warning(harness: &str, argv: &[String]) -> Option<&'static str> {
    if harness == "muse"
        && !argv
            .iter()
            .any(|argument| argument == "--disable-request-user-input")
    {
        return Some(
            "does not pass --disable-request-user-input: a Muse launched this way can park \
             its turn on request_user_input at the terminal, unread, until a person answers; \
             a chat-driven coordinator (or any unattended lane) must pass it and ask over \
             chat instead",
        );
    }
    None
}

#[derive(Debug, Serialize)]
pub(crate) struct PublicProfile {
    name: String,
    harness: String,
    mode: String,
    model: Option<String>,
    reasoning_effort: Option<String>,
    argv_count: usize,
    environment: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    write_sandbox: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    agentcloud: Option<CloudLaunch>,
    /// Agentcloud profiles are launchable only by this edition; the other edition lists them too.
    #[serde(skip_serializing_if = "Option::is_none")]
    requires_edition: Option<&'static str>,
    /// The profile can park on a blocking question tool (#1158), when detectable.
    #[serde(skip_serializing_if = "Option::is_none")]
    blocking_question_warning: Option<&'static str>,
    /// No permission-bypass flag is known for this harness (#1822); a warning, never a refusal.
    #[serde(skip_serializing_if = "Option::is_none")]
    permission_bypass_warning: Option<&'static str>,
    required_env: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    masked_paths: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    unset_env: Vec<String>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    no_mcp_servers: bool,
    /// The strict-MCP config path (#2558), when the profile sets one.
    #[serde(skip_serializing_if = "Option::is_none")]
    strict_mcp_config: Option<String>,
    /// The coordinator-lean setting (#2322), when the profile has one.
    #[serde(skip_serializing_if = "Option::is_none")]
    coordinator_lean: Option<crate::lean::LeanPolicy>,
    /// The command guard (#2994), when the profile sets it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    command_guard: bool,
    /// The guard's configured walk roots (#2999), when it has any.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    command_guard_protected_roots: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    command_guard_allowed_roots: Vec<String>,
}

impl LaunchProfile {
    pub(crate) fn public(&self) -> PublicProfile {
        PublicProfile {
            name: self.name.clone(),
            harness: self.harness.clone(),
            mode: self.mode.clone(),
            model: self.model.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            write_sandbox: self.write_sandbox,
            argv_count: self.argv.len(),
            environment: self
                .environment
                .iter()
                .filter_map(|entry| entry.split_once('=').map(|(name, _)| name.to_owned()))
                .collect(),
            agentcloud: self.cloud.clone(),
            requires_edition: self.cloud.as_ref().map(|_| "rust"),
            blocking_question_warning: blocking_question_warning(&self.harness, &self.argv),
            permission_bypass_warning: permission_bypass_warning(&self.harness),
            required_env: self.required_env.clone(),
            masked_paths: self.masked_paths.clone(),
            unset_env: self.unset_env.clone(),
            no_mcp_servers: self.no_mcp_servers,
            strict_mcp_config: self.strict_mcp_config.clone(),
            coordinator_lean: self.coordinator_lean.clone(),
            command_guard: self.command_guard.is_some(),
            command_guard_protected_roots: self
                .command_guard
                .as_ref()
                .map_or_else(Vec::new, |policy| policy.protected_roots.clone()),
            command_guard_allowed_roots: self
                .command_guard
                .as_ref()
                .map_or_else(Vec::new, |policy| policy.allowed_roots.clone()),
        }
    }
}

/// The configuration file's top level. Unknown top-level keys are kept, warned about once, and
/// ignored rather than refused, so a key a newer agentctl adds never breaks an older one reading
/// the same file. Keys inside a profile stay strict: a misspelled `argv` must not be ignored.
#[derive(Deserialize)]
struct Document {
    schema: String,
    #[serde(default)]
    workspace: Option<Value>,
    #[serde(default)]
    wrkslots: Option<Value>,
    #[serde(default)]
    term_backend: Option<Value>,
    #[serde(default)]
    launch_env: Option<Value>,
    #[serde(default)]
    required_env: Option<Value>,
    #[serde(default)]
    muse_hooks_trust: Option<Value>,
    /// #2421 agentctl-asks-never-block registry defaults; see [`permission_policy`].
    #[serde(default)]
    permission_prompts: Option<Value>,
    #[serde(default)]
    permission_deny_after_s: Option<Value>,
    #[serde(default)]
    approval_timeout_s: Option<Value>,
    profiles: UniqueMap<RawProfile>,
    #[serde(flatten)]
    unknown: UnknownKeys,
}

/// Top-level keys this build does not know, collected so they can be named in a warning. Their
/// values are checked only for duplicate keys, at every depth, as the rest of the file is.
pub(crate) type UnknownKeys = UniqueMap<IgnoredValue>;

impl UnknownKeys {
    /// The keys, sorted.
    pub(crate) fn keys(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }
}

/// Any JSON value, discarded once it has been checked for duplicate object keys.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct IgnoredValue;

impl<'de> Deserialize<'de> for IgnoredValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct IgnoredVisitor;
        impl<'de> Visitor<'de> for IgnoredVisitor {
            type Value = IgnoredValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a JSON value whose objects have unique keys")
            }

            fn visit_bool<E>(self, _: bool) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_i64<E>(self, _: i64) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_u64<E>(self, _: u64) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_f64<E>(self, _: f64) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_str<E>(self, _: &str) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_unit<E>(self) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_none<E>(self) -> Result<IgnoredValue, E> {
                Ok(IgnoredValue)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<IgnoredValue, A::Error> {
                while seq.next_element::<IgnoredValue>()?.is_some() {}
                Ok(IgnoredValue)
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<IgnoredValue, A::Error> {
                UniqueMapVisitor::<IgnoredValue>(std::marker::PhantomData)
                    .visit_map(map)
                    .map(|_| IgnoredValue)
            }
        }
        deserializer.deserialize_any(IgnoredVisitor)
    }
}

/// The one-line warning naming `paths`, the dotted paths of keys this build does not know, or
/// `None` when there are none.
fn unknown_paths_warning(path: &Path, mut paths: Vec<String>) -> Option<String> {
    paths.sort();
    (!paths.is_empty()).then(|| {
        format!(
            "agentctl: warning: profile config {} has key(s) this agentctl does not know: {}; ignoring them (a newer agentctl may use them)",
            path.display(),
            paths.join(", ")
        )
    })
}

/// The dotted paths of the keys this build does not know inside profile `name`, which a newer
/// agentctl may have added (#809 chat-bridge-json-forward-compat); they are forgotten, so they
/// never reach a launch or the public listing.
fn take_unknown_profile_keys(name: &str, raw: &mut RawProfile) -> Vec<String> {
    let mut paths: Vec<String> = std::mem::take(&mut raw.unknown.0)
        .into_keys()
        .map(|key| format!("profiles.{name}.{key}"))
        .collect();
    if let Some(cloud) = raw.agentcloud.as_mut() {
        paths.extend(
            std::mem::take(&mut cloud.unknown.0)
                .into_keys()
                .map(|key| format!("profiles.{name}.agentcloud.{key}")),
        );
    }
    paths
}

#[derive(Deserialize)]
struct RawProfile {
    harness: String,
    mode: String,
    model: Option<String>,
    reasoning_effort: Option<String>,
    #[serde(default)]
    argv: Vec<String>,
    #[serde(default)]
    env: UniqueMap<String>,
    #[serde(default)]
    agentcloud: Option<CloudLaunch>,
    #[serde(default)]
    record_edges: Option<bool>,
    #[serde(default)]
    pinned: Option<bool>,
    #[serde(default)]
    write_sandbox: Option<bool>,
    #[serde(default)]
    slot_isolation: Option<String>,
    #[serde(default)]
    required_env: Option<Value>,
    #[serde(default)]
    masked_paths: Option<Value>,
    #[serde(default)]
    unset_env: Option<Value>,
    #[serde(default)]
    no_mcp_servers: Option<bool>,
    #[serde(default)]
    strict_mcp_config: Option<String>,
    #[serde(default)]
    coordinator_lean: Option<Value>,
    #[serde(default)]
    command_guard: Option<Value>,
    #[serde(default)]
    muse_hooks_trust: Option<Value>,
    /// #2421 agentctl-asks-never-block, per profile; see [`permission_policy`].
    #[serde(default)]
    permission_prompts: Option<Value>,
    #[serde(default)]
    permission_deny_after_s: Option<Value>,
    #[serde(default)]
    approval_timeout_s: Option<Value>,
    /// The agent's role, one of [`ROLES`], and its protocol, one of [`PROTOCOLS`]: checked here,
    /// and read from the file by the chat bridge's latency stamps (#897).
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    protocol: Option<String>,
    /// Keys a newer agentctl added (#809 chat-bridge-json-forward-compat): named in the load
    /// warning, then forgotten. A profile is never written back from here.
    #[serde(flatten)]
    unknown: crate::forward_compat::KeptKeys,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UniqueMap<V>(BTreeMap<String, V>);

struct UniqueMapVisitor<V>(std::marker::PhantomData<V>);

impl<'de, V: Deserialize<'de>> Visitor<'de> for UniqueMapVisitor<V> {
    type Value = UniqueMap<V>;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("an object with unique keys")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut values = BTreeMap::new();
        while let Some((key, value)) = map.next_entry::<String, V>()? {
            if values.insert(key.clone(), value).is_some() {
                return Err(A::Error::custom(format!("duplicate key {key:?}")));
            }
        }
        Ok(UniqueMap(values))
    }
}

impl<'de, V: Deserialize<'de>> Deserialize<'de> for UniqueMap<V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(UniqueMapVisitor(std::marker::PhantomData))
    }
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value.as_bytes()[0].is_ascii_lowercase()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn valid_text(value: &str) -> bool {
    !value.is_empty() && !value.contains('\0')
}

fn valid_workspace(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value.trim() == value
        && !value.chars().any(char::is_control)
}

fn valid_env_name(value: &str) -> bool {
    value
        .as_bytes()
        .first()
        .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn secret_name(value: &str) -> bool {
    let upper = value.to_ascii_uppercase();
    [
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "API_KEY",
        "PRIVATE_KEY",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

fn secret_option(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    [
        "--api-key",
        "--api_key",
        "--token",
        "--secret",
        "--password",
        "--passwd",
        "--credential",
    ]
    .iter()
    .any(|option| lower == *option || lower.starts_with(&format!("{option}=")))
}

fn value_option(value: &str, short: &str, long: &str) -> bool {
    value == short
        || value == long
        || value
            .strip_prefix(long)
            .is_some_and(|rest| rest.starts_with('='))
        || (!value.starts_with("--") && value.starts_with(short) && value.len() > short.len())
}

fn codex_config_key(argv: &[String], index: usize) -> Option<&str> {
    let item = argv.get(index)?.as_str();
    let assignment = if matches!(item, "-c" | "--config") {
        argv.get(index + 1)?.as_str()
    } else if let Some(value) = item.strip_prefix("--config=") {
        value
    } else if !item.starts_with("--") {
        let value = item.strip_prefix("-c")?;
        value.strip_prefix('=').unwrap_or(value)
    } else {
        return None;
    };
    assignment.split_once('=').map(|(key, _)| {
        let key = key.trim();
        key.strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .or_else(|| {
                key.strip_prefix('\'')
                    .and_then(|value| value.strip_suffix('\''))
            })
            .unwrap_or(key)
    })
}

pub(crate) fn validate_raw_harness_arguments(
    label: &str,
    harness: &str,
    argv: &[String],
    structured_model: bool,
    structured_effort: bool,
    structured_resume: bool,
) -> Result<(), AgentError> {
    validate_structured_harness_argument_conflicts(
        label,
        harness,
        argv,
        structured_model,
        structured_effort,
        structured_resume,
    )?;
    let option_keys = argv
        .iter()
        .filter(|value| value.starts_with('-'))
        .map(|value| value.split_once('=').map_or(value.as_str(), |(key, _)| key))
        .collect::<Vec<_>>();
    let config_keys = if harness == "codex" {
        (0..argv.len())
            .filter_map(|index| codex_config_key(argv, index))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let has_codex_config = harness == "codex"
        && argv
            .iter()
            .any(|value| value_option(value, "-c", "--config"));
    if argv
        .iter()
        .any(|value| value_option(value, "-m", "--model"))
        || config_keys.contains(&"model")
    {
        return Err(fail(format!("{label} must set model with the model field")));
    }
    if option_keys
        .iter()
        .any(|key| matches!(*key, "--reasoning-effort" | "--effort"))
        || argv
            .iter()
            .any(|value| value.starts_with("model_reasoning_effort="))
        || config_keys.contains(&"model_reasoning_effort")
    {
        return Err(fail(format!(
            "{label} must set reasoning effort with the reasoning_effort field"
        )));
    }
    if harness == "codex"
        && (structured_model || structured_effort)
        && (has_codex_config
            || argv
                .iter()
                .any(|value| value_option(value, "-p", "--profile")))
    {
        return Err(fail(format!(
            "{label} cannot combine structured model or reasoning effort with raw Codex config or profile arguments"
        )));
    }
    Ok(())
}

pub(crate) fn validate_structured_harness_argument_conflicts(
    label: &str,
    harness: &str,
    argv: &[String],
    structured_model: bool,
    structured_effort: bool,
    structured_resume: bool,
) -> Result<(), AgentError> {
    let option_keys = argv
        .iter()
        .filter(|value| value.starts_with('-'))
        .map(|value| value.split_once('=').map_or(value.as_str(), |(key, _)| key))
        .collect::<Vec<_>>();
    let config_keys = if harness == "codex" {
        (0..argv.len())
            .filter_map(|index| codex_config_key(argv, index))
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    if structured_model
        && (argv
            .iter()
            .any(|value| value_option(value, "-m", "--model"))
            || config_keys.contains(&"model"))
    {
        return Err(fail(format!("{label} must set model with the model field")));
    }
    if structured_effort
        && (option_keys
            .iter()
            .any(|key| matches!(*key, "--reasoning-effort" | "--effort"))
            || argv
                .iter()
                .any(|value| value.starts_with("model_reasoning_effort="))
            || config_keys.contains(&"model_reasoning_effort"))
    {
        return Err(fail(format!(
            "{label} must set reasoning effort with the reasoning_effort field"
        )));
    }
    if harness == "codex"
        && (structured_model || structured_effort)
        && (config_keys.contains(&"profile")
            || argv
                .iter()
                .any(|value| value_option(value, "-p", "--profile")))
    {
        return Err(fail(format!(
            "{label} cannot combine structured model or reasoning effort with a raw Codex profile selector"
        )));
    }
    let duplicate_resume = (matches!(harness, "codex" | "muse")
        && argv.iter().any(|value| value == "resume"))
        || (harness == "claude"
            && argv.iter().any(|value| {
                value_option(value, "-r", "--resume")
                    || matches!(value.as_str(), "-c" | "--continue")
            }))
        || (harness == "agy"
            && argv
                .iter()
                .any(|value| crate::harness::agy::conversation_selector(value)));
    if structured_resume && duplicate_resume {
        return Err(fail(format!(
            "{label} cannot repeat the structured resume selector in raw arguments"
        )));
    }
    Ok(())
}

/// How an unanswered profile-config check with no earlier answer to stand in begins its error.
pub(crate) const UNANSWERED_CHECK_PREFIX: &str = "cannot verify that profile config is ignored";
/// How long one `git check-ignore` may run before it counts as no answer.
const IGNORE_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// The waits between attempts when git does not answer and no earlier answer can stand in.
const IGNORE_CHECK_RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(2)];
/// After git fails to answer, how long the last answer it gave stands before git is asked again.
/// It doubles with each further failure, up to `IGNORE_CHECK_BACKOFF_MAX`.
const IGNORE_CHECK_BACKOFF_MIN: Duration = Duration::from_secs(30);
const IGNORE_CHECK_BACKOFF_MAX: Duration = Duration::from_secs(600);

/// How `require_ignored` asks git: the production values above, or a test's.
#[derive(Clone, Debug)]
struct IgnoreCheckPolicy {
    /// `None` runs the verified system Git; a test names its own stand-in.
    git: Option<PathBuf>,
    timeout: Duration,
    retries: Vec<Duration>,
    backoff_min: Duration,
    backoff_max: Duration,
}

impl Default for IgnoreCheckPolicy {
    fn default() -> Self {
        Self {
            git: None,
            timeout: IGNORE_CHECK_TIMEOUT,
            retries: IGNORE_CHECK_RETRIES.to_vec(),
            backoff_min: IGNORE_CHECK_BACKOFF_MIN,
            backoff_max: IGNORE_CHECK_BACKOFF_MAX,
        }
    }
}

#[cfg(test)]
thread_local! {
    static TEST_IGNORE_CHECK: std::cell::RefCell<Option<IgnoreCheckPolicy>> =
        const { std::cell::RefCell::new(None) };
}

/// A stand-in for Git in tests, and the policy that runs it on this thread.
#[cfg(test)]
pub(crate) mod test_git {
    use super::{IgnoreCheckPolicy, TEST_IGNORE_CHECK};
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    /// A Git that runs the system Git, except that while its `hang` file exists it sleeps for
    /// 30 s instead, past any timeout a test sets, and while its `fail` file exists it exits
    /// 128, as Git does on a fatal error.
    pub(crate) struct HangingGit {
        pub(crate) executable: PathBuf,
        pub(crate) hang: PathBuf,
        pub(crate) fail: PathBuf,
    }

    impl HangingGit {
        /// Write the stand-in into `directory`.
        pub(crate) fn new(directory: &Path) -> Self {
            let executable = directory.join("hanging-git");
            let hang = directory.join("git-hangs");
            let fail = directory.join("git-fails");
            fs::write(
                &executable,
                format!(
                    "#!/bin/sh\nif [ -e '{}' ]; then exec sleep 30; fi\n\
                     if [ -e '{}' ]; then exit 128; fi\nexec {} \"$@\"\n",
                    hang.display(),
                    fail.display(),
                    super::SYSTEM_GIT
                ),
            )
            .unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            Self {
                executable,
                hang,
                fail,
            }
        }

        pub(crate) fn fail(&self, fail: bool) {
            if fail {
                fs::write(&self.fail, b"").unwrap();
            } else {
                let _ = fs::remove_file(&self.fail);
            }
        }

        pub(crate) fn hang(&self, hang: bool) {
            if hang {
                fs::write(&self.hang, b"").unwrap();
            } else {
                let _ = fs::remove_file(&self.hang);
            }
        }

        /// Ask this Git on this thread until the guard drops, timing a check out after
        /// `timeout`, retrying once after 50 ms with no earlier answer, and backing off from
        /// `backoff` up to twice that.
        pub(crate) fn install(&self, timeout: Duration, backoff: Duration) -> Installed {
            TEST_IGNORE_CHECK.with(|policy| {
                *policy.borrow_mut() = Some(IgnoreCheckPolicy {
                    git: Some(self.executable.clone()),
                    timeout,
                    retries: vec![Duration::from_millis(50)],
                    backoff_min: backoff,
                    backoff_max: backoff * 2,
                });
            });
            Installed
        }
    }

    /// Restores the production policy on drop.
    pub(crate) struct Installed;

    impl Drop for Installed {
        fn drop(&mut self) {
            TEST_IGNORE_CHECK.with(|policy| *policy.borrow_mut() = None);
        }
    }
}

fn ignore_check_policy() -> IgnoreCheckPolicy {
    #[cfg(test)]
    if let Some(policy) = TEST_IGNORE_CHECK.with(|policy| policy.borrow().clone()) {
        return policy;
    }
    IgnoreCheckPolicy::default()
}

/// The checks of one profile config that git did not answer since it last did, as `chat status`
/// reports them (#581 bridge-git-timeout-fatal).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct IgnoreCheckFailure {
    /// When the first of these checks failed, in Unix milliseconds.
    pub(crate) since_millis: u64,
    pub(crate) failures: u64,
    pub(crate) last_at_millis: u64,
    pub(crate) last_error: String,
}

/// What this process last learned from git about one profile config.
#[derive(Debug, Default)]
struct IgnoreCheckState {
    /// Git last said the config is ignored.
    ignored: bool,
    /// Set from git's first failure to answer until it answers again.
    failure: Option<IgnoreCheckFailure>,
    /// While git is failing, it is not asked again before this; the last answer stands.
    retry_at: Option<Instant>,
    backoff: Duration,
}

type IgnoreCheckKey = (PathBuf, PathBuf);

static IGNORE_CHECKS: std::sync::Mutex<BTreeMap<IgnoreCheckKey, IgnoreCheckState>> =
    std::sync::Mutex::new(BTreeMap::new());

fn ignore_checks() -> std::sync::MutexGuard<'static, BTreeMap<IgnoreCheckKey, IgnoreCheckState>> {
    IGNORE_CHECKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The checks git has not answered for the profile config beside `registry`, while it is not
/// answering and its last answer stands in. `None` when it answered the last check, or when this
/// process has not checked that config.
pub(crate) fn ignore_check_failure(registry: &Path) -> Option<IgnoreCheckFailure> {
    let root = registry.parent()?;
    ignore_checks()
        .get(&(root.to_path_buf(), PathBuf::from(PROFILE_PATH)))
        .and_then(|state| state.failure.clone())
}

fn unix_millis_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
        })
}

/// Log one line as `chat run` logs, so a long-lived service shows when git stops and starts
/// answering; a short command shows it on stderr.
fn ignore_check_log(line: impl fmt::Display) {
    crate::chat_service::service_log(line);
}

/// Refuse unless Git ignores the profile config at `path` below `cwd`.
///
/// A check git does not answer, because it timed out, could not be started, failed (exit status
/// other than 0 or 1), or was killed, is
/// not an answer that the config stopped being ignored. When git said it was ignored earlier in
/// this process, that answer stands, git is asked again only after a backoff (30 s, doubling to
/// 10 min), and the failure is logged once and reported by [`ignore_check_failure`], so a slow
/// git on a loaded host never stops a long-lived `chat run` (#581 bridge-git-timeout-fatal).
/// With no earlier answer the check is tried three times before it fails. Git saying the config
/// is not ignored always refuses at once.
fn require_ignored(cwd: &Path, path: &Path) -> Result<(), AgentError> {
    let relative = path
        .strip_prefix(cwd)
        .map_err(|_| fail("profile config must remain below the selected working directory"))?;
    let policy = ignore_check_policy();
    let key = (cwd.to_path_buf(), relative.to_path_buf());
    if ignore_checks()
        .get(&key)
        .is_some_and(|state| state.ignored && state.retry_at.is_some_and(|at| Instant::now() < at))
    {
        return Ok(());
    }
    let git = match &policy.git {
        Some(git) => git.clone(),
        None => verified_system_git()?,
    };
    let mut retries = policy.retries.iter();
    let answer = loop {
        match ask_check_ignore(&git, cwd, relative, policy.timeout) {
            Ok(ignored) => break Ok(ignored),
            Err(error) => {
                let stands_in = ignore_checks().get(&key).is_some_and(|state| state.ignored);
                match retries.next() {
                    Some(wait) if !stands_in => thread::sleep(*wait),
                    _ => break Err(error),
                }
            }
        }
    };
    let mut checks = ignore_checks();
    let mut log = None;
    let outcome = match answer {
        Ok(true) => {
            let state = checks.entry(key).or_default();
            state.ignored = true;
            state.retry_at = None;
            state.backoff = Duration::ZERO;
            if let Some(failure) = state.failure.take() {
                log = Some(format!(
                    "agentctl: git check-ignore answers again for {} after {} failed checks",
                    path.display(),
                    failure.failures
                ));
            }
            Ok(())
        }
        Ok(false) => {
            checks.remove(&key);
            Err(fail(format!(
                "profile config is not ignored by Git: {}; add .agentctl/ to .gitignore",
                relative.display()
            )))
        }
        Err(error) => {
            let Some(state) = checks.get_mut(&key).filter(|state| state.ignored) else {
                let attempts = policy.retries.len() + 1;
                return Err(AgentError::Client(AdapterError::unavailable(format!(
                    "{UNANSWERED_CHECK_PREFIX}: {error} ({attempts} attempts)"
                ))));
            };
            // Threads whose checks failed together back off once, not once each.
            if state.retry_at.is_none_or(|at| at <= Instant::now()) {
                state.backoff = if state.backoff.is_zero() {
                    policy.backoff_min
                } else {
                    (state.backoff * 2).min(policy.backoff_max)
                };
                state.retry_at = Some(Instant::now() + state.backoff);
            }
            let now = unix_millis_now();
            match state.failure.as_mut() {
                Some(failure) => {
                    failure.failures = failure.failures.saturating_add(1);
                    failure.last_at_millis = now.max(failure.since_millis);
                    failure.last_error = error;
                }
                None => {
                    log = Some(format!(
                        "agentctl: warning: {error}; keeping the earlier answer that {} is \
                         ignored and asking git again in {}",
                        path.display(),
                        seconds_or_millis(state.backoff)
                    ));
                    state.failure = Some(IgnoreCheckFailure {
                        since_millis: now,
                        failures: 1,
                        last_at_millis: now,
                        last_error: error,
                    });
                }
            }
            Ok(())
        }
    };
    drop(checks);
    if let Some(line) = log {
        ignore_check_log(line);
    }
    outcome
}

fn verified_system_git() -> Result<PathBuf, AgentError> {
    let git = fs::canonicalize(SYSTEM_GIT).map_err(|error| {
        fail(format!(
            "cannot verify the system Git executable {SYSTEM_GIT}: {error}"
        ))
    })?;
    let metadata = fs::metadata(&git).map_err(|error| {
        fail(format!(
            "cannot inspect the system Git executable {}: {error}",
            git.display()
        ))
    })?;
    if !metadata.is_file()
        || metadata.uid() != 0
        || metadata.mode() & 0o111 == 0
        || metadata.mode() & 0o022 != 0
    {
        return Err(fail(format!(
            "refusing unsafe Git executable: {}",
            git.display()
        )));
    }
    Ok(git)
}

/// Ask `git check-ignore` whether `relative` below `cwd` is ignored: `Ok(true)` when it exits 0,
/// `Ok(false)` when it exits 1, and `Err` when it gives no answer: it cannot be started or waited
/// for, runs past `timeout`, exits with another status, or is killed by a signal.
fn ask_check_ignore(
    git: &Path,
    cwd: &Path,
    relative: &Path,
    timeout: Duration,
) -> Result<bool, String> {
    let mut child = Command::new(git)
        .args(["-C"])
        .arg(cwd)
        .args(["check-ignore", "--quiet", "--"])
        .arg(relative)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot start git check-ignore: {error}"))?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("cannot wait for git check-ignore: {error}"));
            }
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!(
                "git check-ignore timed out after {}",
                seconds_or_millis(timeout)
            ));
        }
        thread::sleep(Duration::from_millis(10));
    };
    // `git check-ignore` exits 0 for an ignored path and 1 for one that is not; anything else,
    // such as 128 for a fatal error (out of memory, an unreadable index), answers nothing.
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        Some(code) => Err(format!("git check-ignore failed with exit status {code}")),
        None => Err(format!("git check-ignore was killed: {status}")),
    }
}

fn seconds_or_millis(duration: Duration) -> String {
    if duration.subsec_millis() == 0 {
        format!("{} seconds", duration.as_secs())
    } else {
        format!("{} ms", duration.as_millis())
    }
}

fn validate_muse_headless_arguments(name: &str, argv: &[String]) -> Result<(), AgentError> {
    let mut seen_singletons = std::collections::BTreeSet::new();
    let mut index = 0;
    while index < argv.len() {
        let item = &argv[index];
        let key = item.split_once('=').map_or(item.as_str(), |(key, _)| key);
        if matches!(
            key,
            "--" | "--api-key-stdin" | "--json" | "--session-id" | "--prompt-file"
        ) || matches!(item.as_str(), "exec" | "resume")
        {
            return Err(fail(format!(
                "profile {name:?} cannot override runner-owned option {key:?}"
            )));
        }
        if matches!(item.as_str(), "--model" | "--reasoning-effort" | "--effort") {
            if !seen_singletons.insert(key) {
                return Err(fail(format!(
                    "profile {name:?} repeats singleton option {key:?}; precedence must be explicit"
                )));
            }
            if argv
                .get(index + 1)
                .is_none_or(|value| value.starts_with('-'))
            {
                return Err(fail(format!(
                    "profile {name:?} option {key:?} requires one value"
                )));
            }
            index += 2;
            continue;
        }
        if !item.starts_with('-') {
            return Err(fail(format!(
                "profile {name:?} argv must use --option=value for options with values; positional arguments are reserved for the prompt"
            )));
        }
        if matches!(key, "--model" | "--reasoning-effort" | "--effort")
            && !seen_singletons.insert(key)
        {
            return Err(fail(format!(
                "profile {name:?} repeats singleton option {key:?}; precedence must be explicit"
            )));
        }
        index += 1;
    }
    Ok(())
}

fn validate(name: String, mut raw: RawProfile) -> Result<LaunchProfile, AgentError> {
    if !valid_name(&name) {
        return Err(fail(format!(
            "invalid profile name {name:?}; use lowercase letters, digits, and hyphens"
        )));
    }
    if !matches!(
        raw.harness.as_str(),
        "codex" | "claude" | "muse" | "agy" | "agentcloud"
    ) {
        return Err(fail(format!(
            "profile {name:?} has unsupported harness {:?}",
            raw.harness
        )));
    }
    if !matches!(raw.mode.as_str(), "interactive" | "headless") {
        return Err(fail(format!(
            "profile {name:?} has unsupported mode {:?}",
            raw.mode
        )));
    }
    let combination_supported = if raw.mode == "interactive" {
        matches!(
            raw.harness.as_str(),
            "codex" | "claude" | "muse" | "agy" | "agentcloud"
        )
    } else {
        matches!(raw.harness.as_str(), "codex" | "agy" | "muse")
    };
    if !combination_supported {
        return Err(fail(format!(
            "profile {name:?} has unsupported harness/mode combination {:?}/{:?}",
            raw.harness, raw.mode
        )));
    }
    if !valid_text(&raw.harness)
        || !valid_text(&raw.mode)
        || raw.model.as_deref().is_some_and(|value| !valid_text(value))
        || raw
            .reasoning_effort
            .as_deref()
            .is_some_and(|value| !valid_text(value))
        || raw.argv.iter().any(|value| !valid_text(value))
    {
        return Err(fail(format!(
            "profile {name:?} fields must be nonempty NUL-free strings"
        )));
    }
    if raw.reasoning_effort.as_deref().is_some_and(|value| {
        !matches!(
            value,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
        )
    }) {
        return Err(fail(format!(
            "profile {name:?} has unsupported reasoning effort {:?}",
            raw.reasoning_effort
        )));
    }
    if raw.mode == "headless" && raw.harness != "muse" && !raw.argv.is_empty() {
        return Err(fail(format!(
            "profile {name:?} headless {} does not support raw argv",
            raw.harness
        )));
    }
    if raw.mode == "headless" && raw.harness != "muse" && raw.reasoning_effort.is_some() {
        return Err(fail(format!(
            "profile {name:?} headless {} does not support reasoning_effort",
            raw.harness
        )));
    }
    if raw.mode == "headless" && !raw.env.0.is_empty() {
        return Err(fail(format!(
            "profile {name:?} headless mode does not support environment entries"
        )));
    }
    if raw.argv.iter().enumerate().any(|(index, value)| {
        secret_option(value)
            || index
                .checked_sub(1)
                .is_some_and(|prior| secret_option(&raw.argv[prior]))
    }) {
        return Err(fail(format!(
            "profile {name:?} argv appears to contain a secret; use the harness credential store"
        )));
    }
    if raw.harness == "agentcloud" {
        let label = format!("profile {name:?}");
        crate::subagents::validate_cloud_create_arguments(&label, &raw.argv)?;
        raw.agentcloud
            .get_or_insert_with(CloudLaunch::default)
            .validate(&label)?;
    } else if raw.agentcloud.is_some() {
        return Err(fail(format!(
            "profile {name:?} has an agentcloud block but harness {:?}; use harness \"agentcloud\" or remove the block",
            raw.harness
        )));
    } else {
        validate_raw_harness_arguments(
            &format!("profile {name:?}"),
            &raw.harness,
            &raw.argv,
            raw.model.is_some(),
            raw.reasoning_effort.is_some(),
            false,
        )?;
    }
    if raw.harness == "muse" && raw.mode == "headless" {
        validate_muse_headless_arguments(&name, &raw.argv)?;
    }
    let mut environment = Vec::new();
    for (key, value) in raw.env.0 {
        if !valid_env_name(&key) || key.contains('\0') {
            return Err(fail(format!(
                "profile {name:?} has an invalid environment variable name"
            )));
        }
        if secret_name(&key) {
            return Err(fail(format!(
                "profile {name:?} environment {key:?} appears secret; use the harness credential store"
            )));
        }
        if value.contains('\0') {
            return Err(fail(format!(
                "profile {name:?} environment values must be NUL-free strings"
            )));
        }
        environment.push(format!("{key}={value}"));
    }
    for (field, value, allowed) in [
        ("role", &raw.role, &ROLES[..]),
        ("protocol", &raw.protocol, &PROTOCOLS[..]),
    ] {
        if let Some(value) = value {
            if !allowed.contains(&value.as_str()) {
                return Err(fail(format!(
                    "profile {name:?} {field} must be one of {}, not {value:?}",
                    allowed.join(", ")
                )));
            }
        }
    }
    if let Some(value) = raw.slot_isolation.as_deref() {
        if !matches!(value, "userns" | "cgroup" | "root") {
            return Err(fail(format!(
                "profile {name:?} slot_isolation must be userns, cgroup, or root, not {value:?}"
            )));
        }
    }
    if raw.write_sandbox == Some(true) && raw.harness == "agentcloud" {
        return Err(fail(format!(
            "profile {name:?} write_sandbox does not apply to agentcloud agents"
        )));
    }
    let required_env = required_names(raw.required_env.as_ref(), &format!("profile {name:?}"))?;
    // Checked at load (#1932); launches resolve it via `hooks_trust_policy`.
    hooks_trust_setting(raw.muse_hooks_trust.as_ref(), &format!("profile {name:?}"))?;
    // Checked at load (#2421); the watcher and the wrapper resolve them via
    // `permission_policy`.
    let label = format!("profile {name:?}");
    permission_prompts_setting(raw.permission_prompts.as_ref(), &label)?;
    deny_after_setting(raw.permission_deny_after_s.as_ref(), &label)?;
    approval_timeout_setting(raw.approval_timeout_s.as_ref(), &label)?;
    // #1822, #3176 headless-muse-bypass: every interactive launch carries its
    // harness's bypass flag, and so does every Muse profile, because
    // Muse is the one headless harness whose profile may carry argv.
    // Headless codex/agy profiles stay loadable: their argv is empty by
    // rule, and their runners own the permission story. Headless Claude
    // has no profile form and is refused at start instead.
    if raw.mode == "interactive" || raw.harness == "muse" {
        require_permission_bypass(&format!("profile {name:?}"), &raw.harness, &raw.argv)?;
    }
    let masked_paths = crate::masked::masked_paths_from_value(
        raw.masked_paths.as_ref(),
        &format!("profile {name:?}"),
    )
    .map_err(fail)?;
    let unset_env = unset_names(raw.unset_env.as_ref(), &format!("profile {name:?}"))?;
    let coordinator_lean =
        crate::lean::policy_from_value(raw.coordinator_lean.as_ref(), &format!("profile {name:?}"))
            .map_err(fail)?;
    if raw.strict_mcp_config.is_some() && raw.harness != "claude" {
        return Err(fail(format!(
            "profile {name:?} strict_mcp_config applies only to harness claude (it renders Claude Code's --strict-mcp-config flag; {} has no such flag)",
            raw.harness
        )));
    }
    let command_guard = crate::command_guard::policy_from_value(
        raw.command_guard.as_ref(),
        &format!("profile {name:?}"),
    )
    .map_err(fail)?;
    if command_guard.is_some() && raw.harness != "claude" {
        return Err(fail(format!(
            "profile {name:?} command_guard applies only to harness claude (agentctl enforces \
             it through a Claude Code PreToolUse hook; {} gets no per-launch hook from agentctl)",
            raw.harness
        )));
    }
    if coordinator_lean.is_some() && raw.harness != "claude" {
        return Err(fail(format!(
            "profile {name:?} coordinator_lean applies only to harness claude (agentctl enforces it \
             through Claude Code settings and a PreToolUse hook; {} has neither)",
            raw.harness
        )));
    }
    if let Some(path) = raw.strict_mcp_config.as_deref() {
        // Existence is checked at launch, not here: one missing file
        // must not make every profile in the file unloadable.
        if !std::path::Path::new(path).is_absolute() {
            return Err(fail(format!(
                "profile {name:?} strict_mcp_config must be an absolute path: {path:?}"
            )));
        }
        if raw.no_mcp_servers == Some(true) || coordinator_lean.is_some() {
            return Err(fail(format!(
                "profile {name:?} strict_mcp_config cannot combine with no_mcp_servers or coordinator_lean (both render their own MCP configuration)"
            )));
        }
    }
    Ok(LaunchProfile {
        name,
        harness: raw.harness,
        mode: raw.mode,
        model: raw.model,
        reasoning_effort: raw.reasoning_effort,
        argv: raw.argv,
        environment,
        cloud: raw.agentcloud,
        record_edges: raw.record_edges,
        pinned: raw.pinned,
        write_sandbox: raw.write_sandbox.unwrap_or(false),
        slot_isolation: raw.slot_isolation,
        required_env,
        masked_paths,
        unset_env,
        // A lean coordinator starts with no MCP servers: their tools have no time bound.
        no_mcp_servers: raw.no_mcp_servers.unwrap_or(false) || coordinator_lean.is_some(),
        strict_mcp_config: raw.strict_mcp_config,
        coordinator_lean,
        command_guard,
    })
}

/// A loaded project configuration: the configuration file's path, its launch profiles by name,
/// and the Herdr workspace the project pins, if any.
pub(crate) type ProjectConfiguration = (PathBuf, BTreeMap<String, LaunchProfile>, Option<String>);

fn json_document(text: &str, path: &Path) -> Result<Value, AgentError> {
    serde_json::from_str::<IgnoredValue>(text).map_err(|error| {
        fail(format!(
            "cannot read profile config {}: {error}",
            path.display()
        ))
    })?;
    let value: Value = serde_json::from_str(text).map_err(|error| {
        fail(format!(
            "cannot read profile config {}: {error}",
            path.display()
        ))
    })?;
    if value.get("schema").and_then(Value::as_str) != Some(SCHEMA)
        || !value.get("profiles").is_some_and(Value::is_object)
    {
        return Err(fail(format!(
            "profile config must use schema {SCHEMA:?} and an object of profiles"
        )));
    }
    Ok(value)
}

/// The tracked shared profiles (#3104): schema and profiles only, with
/// host-local fields refused so they cannot ride a reviewed commit.
fn shared_document(cwd: &Path) -> Result<Option<Value>, AgentError> {
    let path = cwd.join(SHARED_PROFILE_PATH);
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(fail(format!(
                "cannot inspect profile config {}: {error}",
                path.display()
            )))
        }
    };
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(fail(format!(
            "shared profile config must be a regular file: {}",
            path.display()
        )));
    }
    let tracked = Command::new(verified_system_git()?)
        .args(["-C"])
        .arg(cwd)
        .args(["ls-files", "--error-unmatch", "--", SHARED_PROFILE_PATH])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success());
    if !tracked {
        return Err(fail(format!(
            "shared profile config is not tracked by Git: {}",
            path.display()
        )));
    }
    if metadata.len() > MAX_CONFIG_BYTES {
        return Err(fail(format!(
            "profile config exceeds {MAX_CONFIG_BYTES} bytes: {}",
            path.display()
        )));
    }
    let text = fs::read_to_string(&path).map_err(|error| {
        fail(format!(
            "cannot read profile config {}: {error}",
            path.display()
        ))
    })?;
    let value = json_document(&text, &path)?;
    let object = value.as_object().expect("checked object");
    let extra: Vec<_> = object
        .keys()
        .filter(|k| !matches!(k.as_str(), "schema" | "profiles"))
        .collect();
    if !extra.is_empty() {
        return Err(fail(format!(
            "shared profile config may contain only schema and profiles, not {extra:?}"
        )));
    }
    for (name, profile) in object["profiles"].as_object().expect("checked") {
        if let Some(profile) = profile.as_object() {
            let bad: Vec<_> = profile
                .keys()
                .filter(|k| {
                    matches!(
                        k.as_str(),
                        "env"
                            | "agentcloud"
                            | "masked_paths"
                            | "strict_mcp_config"
                            | "coordinator_lean"
                            | "command_guard"
                            | "unset_env"
                    )
                })
                .collect();
            if !bad.is_empty() {
                return Err(fail(format!(
                    "shared profile {name:?} carries host-local field(s) {bad:?}; put them in .agentctl/profiles.json")));
            }
        }
    }
    Ok(Some(value))
}

fn merged_document(shared: Option<Value>, local: Option<Value>) -> Value {
    match (shared, local) {
        (Some(value), None) | (None, Some(value)) => value,
        (Some(mut shared), Some(local)) => {
            let shared_object = shared.as_object_mut().expect("checked");
            for (key, value) in local.as_object().expect("checked") {
                if key != "profiles" {
                    shared_object.insert(key.clone(), value.clone());
                }
            }
            let profiles = shared_object["profiles"].as_object_mut().expect("checked");
            for (name, value) in local["profiles"].as_object().expect("checked") {
                match (profiles.get_mut(name), value.as_object()) {
                    (Some(Value::Object(existing)), Some(overrides)) => {
                        existing.extend(overrides.iter().map(|(k, v)| (k.clone(), v.clone())));
                    }
                    _ => {
                        profiles.insert(name.clone(), value.clone());
                    }
                }
            }
            shared
        }
        (None, None) => unreachable!("caller checked"),
    }
}

/// Refuse a Muse model absent from the live catalogue (#3104), before
/// any launch side effect. Catalogue presence is not servability.
pub(crate) fn probe_muse_model(model: Option<&str>) -> Result<(), AgentError> {
    let Some(model) = model.filter(|model| !model.is_empty()) else {
        return Ok(());
    };
    let binary = std::env::var_os("AGENTCTL_MUSE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("muse"));
    if std::env::var_os("AGENTCTL_MUSE_BIN").is_some() && !binary.is_absolute() {
        return Err(fail("AGENTCTL_MUSE_BIN must be an absolute path"));
    }
    probe_muse_model_with(&binary, model)
}

fn probe_muse_model_with(binary: &Path, model: &str) -> Result<(), AgentError> {
    let mut child = Command::new(binary)
        .args(["exec", "--list-models"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| {
            fail(format!(
                "cannot probe Muse model {model:?} with {} exec --list-models: {error}",
                binary.display()
            ))
        })?;
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(fail(format!(
                    "cannot probe Muse model {model:?}: {} exec --list-models timed out",
                    binary.display()
                )));
            }
        }
    };
    let mut output = String::new();
    if let Some(mut stdout) = child.stdout.take() {
        let _ = stdout.read_to_string(&mut output);
    }
    let models: Vec<&str> = output
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if !status.success() || models.is_empty() {
        return Err(fail(format!(
            "cannot probe Muse model {model:?}: {} exec --list-models exited {status}",
            binary.display()
        )));
    }
    if !models.contains(&model) {
        return Err(fail(format!(
            "Muse model {model:?} is not in the live catalogue {models:?}; change the tracked profile or the explicit --model before starting")));
    }
    Ok(())
}

/// First catalogued Muse model that answers a tiny sum (#3100), the
/// preferred model first. Catalogue presence is not servability.
pub(crate) fn working_muse_model(preferred: Option<&str>) -> Result<String, AgentError> {
    let binary = std::env::var_os("AGENTCTL_MUSE_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("muse"));
    let mut listed_child = Command::new(&binary)
        .args(["exec", "--list-models"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| fail(format!("cannot list Muse models: {e}")))?;
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match listed_child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = listed_child.kill();
                let _ = listed_child.wait();
                return Err(fail("listing Muse models timed out"));
            }
        }
    }
    let mut listed_text = String::new();
    if let Some(mut o) = listed_child.stdout.take() {
        let _ = o.read_to_string(&mut listed_text);
    }
    let listed = listed_text;
    let mut models: Vec<String> = listed
        .lines()
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(preferred) = preferred {
        models.retain(|m| m != preferred && m != "muse-next");
        models.insert(0, preferred.to_owned());
    }
    models.retain(|m| m != "muse-next" || preferred == Some("muse-next"));
    for model in &models {
        let Ok(mut child) = Command::new(&binary)
            .args([
                "exec",
                "--model",
                model,
                "--reasoning-effort",
                "low",
                "--no-session-log",
                "Reply with only the sum: 17 + 25",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        let deadline = Instant::now() + Duration::from_secs(120);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(50)),
                _ => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
            }
        };
        let mut output = String::new();
        if let Some(mut stdout) = child.stdout.take() {
            let _ = stdout.read_to_string(&mut output);
        }
        if status.is_some_and(|s| s.success()) && output.split_whitespace().any(|w| w == "42") {
            return Ok(model.clone());
        }
    }
    Err(fail(format!(
        "no catalogued Muse model answered the smoke sum: {models:?}"
    )))
}

pub(crate) fn load_configuration(
    cwd: &Path,
    absent_ok: bool,
) -> Result<ProjectConfiguration, AgentError> {
    let cwd = fs::canonicalize(cwd).map_err(|error| {
        fail(format!(
            "cwd is not a directory: {}: {error}",
            cwd.display()
        ))
    })?;
    let mut path = cwd.join(PROFILE_PATH);
    let shared = shared_document(&cwd)?;
    let local_exists = match fs::symlink_metadata(&path) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && shared.is_some() => false,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && absent_ok => {
            return Ok((path, BTreeMap::new(), None));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(fail(format!(
                "profile config does not exist: {}",
                path.display()
            )));
        }
        Err(error) => {
            return Err(fail(format!(
                "cannot inspect profile config {}: {error}",
                path.display()
            )));
        }
    };
    let text = if local_exists {
        let parent =
            fs::symlink_metadata(path.parent().expect("profile parent")).map_err(|error| {
                fail(format!(
                    "cannot inspect profile config {}: {error}",
                    path.display()
                ))
            })?;
        if parent.file_type().is_symlink() || !parent.is_dir() {
            return Err(fail(format!(
                "profile config parent must be a real directory: {}",
                path.parent().expect("profile parent").display()
            )));
        }
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
            .map_err(|error| {
                fail(format!(
                    "cannot open profile config {}: {error}",
                    path.display()
                ))
            })?;
        let metadata = file.metadata().map_err(|error| {
            fail(format!(
                "cannot inspect profile config {}: {error}",
                path.display()
            ))
        })?;
        let uid = unsafe { libc::geteuid() };
        if parent.uid() != uid
            || parent.mode() & 0o077 != 0
            || !metadata.is_file()
            || metadata.nlink() != 1
            || metadata.uid() != uid
            || metadata.mode() & 0o077 != 0
        {
            return Err(fail(format!(
                "profile config must be a same-user private single-link regular file: {}",
                path.display()
            )));
        }
        require_ignored(&cwd, &path)?;
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_CONFIG_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                fail(format!(
                    "cannot read profile config {}: {error}",
                    path.display()
                ))
            })?;
        if bytes.len() as u64 > MAX_CONFIG_BYTES {
            return Err(fail(format!(
                "profile config exceeds {MAX_CONFIG_BYTES} bytes: {}",
                path.display()
            )));
        }
        let text = String::from_utf8(bytes).map_err(|error| {
            fail(format!(
                "cannot read profile config {}: {error}",
                path.display()
            ))
        })?;
        text
    } else {
        path = cwd.join(SHARED_PROFILE_PATH);
        String::new()
    };
    let local = local_exists
        .then(|| json_document(&text, &path))
        .transpose()?;
    let document: Document =
        serde_json::from_value(merged_document(shared, local)).map_err(|error| {
            fail(format!(
                "cannot read profile config {}: {error}",
                path.display()
            ))
        })?;
    if document.schema != SCHEMA {
        return Err(fail(format!(
            "profile config must use schema {SCHEMA:?} and an object of profiles"
        )));
    }
    let workspace = match document.workspace {
        None | Some(Value::Null) => None,
        Some(Value::String(workspace)) if valid_workspace(&workspace) => Some(workspace),
        Some(_) => {
            return Err(fail(
                "profile config workspace must be 1-128 bytes, have no surrounding whitespace, and contain no control characters",
            ))
        }
    };
    let mut unknown: Vec<String> = document.unknown.0.keys().cloned().collect();
    let profiles = document
        .profiles
        .0
        .into_iter()
        .map(|(name, mut profile)| {
            unknown.extend(take_unknown_profile_keys(&name, &mut profile));
            validate(name.clone(), profile).map(|value| (name, value))
        })
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    wrkslots_value(document.wrkslots.as_ref())?;
    backend_value(document.term_backend.as_ref())?;
    launch_env_value(document.launch_env.as_ref())?;
    registry_required_env(document.required_env.as_ref())?;
    hooks_trust_setting(document.muse_hooks_trust.as_ref(), "registry default")?;
    permission_prompts_setting(document.permission_prompts.as_ref(), "registry default")?;
    deny_after_setting(
        document.permission_deny_after_s.as_ref(),
        "registry default",
    )?;
    approval_timeout_setting(document.approval_timeout_s.as_ref(), "registry default")?;
    // Only a file that loads is warned about, so a refusal reads the same in both editions.
    if let Some(warning) = unknown_paths_warning(&path, unknown) {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| eprintln!("{warning}"));
    }
    Ok((path, profiles, workspace))
}

/// The optional `wrkslots` key: an absolute path to the slot manager command.
fn wrkslots_value(value: Option<&Value>) -> Result<Option<String>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(path))
            if !path.is_empty() && !path.contains('\0') && Path::new(path).is_absolute() =>
        {
            Ok(Some(path.clone()))
        }
        Some(_) => Err(fail(
            "profile config wrkslots must be an absolute path to the wrkslots command",
        )),
    }
}

/// Validate one `muse_hooks_trust` value (#1932): fail closed.
fn hooks_trust_setting(value: Option<&Value>, label: &str) -> Result<Option<String>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(setting)) if setting == "decline" || setting == "trust" => {
            Ok(Some(setting.clone()))
        }
        Some(other) => Err(fail(format!(
            "{label} muse_hooks_trust must be \"decline\" or \"trust\", not {other}"
        ))),
    }
}

/// The Muse plugin-hooks trust answer for one launch (#1932): the
/// per-profile `muse_hooks_trust` in profiles.json wins, then the file's
/// top-level registry default, then the built-in "decline" (Continue
/// without trusting). "trust" (Trust all and continue) comes back only
/// when a setting explicitly says so; an invalid value refuses here.
pub(crate) fn hooks_trust_policy(
    cwd: &Path,
    registry: &Path,
    profile_name: Option<&str>,
) -> Result<(String, String), AgentError> {
    let root = configuration_root(cwd, registry, true)?;
    let raw = registry_policy(&root.join(".agentctl"))?;
    if let Some(object) = raw {
        if let Some(name) = profile_name {
            if let Some(Value::Object(profile)) = object
                .get("profiles")
                .and_then(|profiles| profiles.as_object().and_then(|profiles| profiles.get(name)))
            {
                if let Some(setting) = hooks_trust_setting(
                    profile.get("muse_hooks_trust"),
                    &format!("profile '{name}'"),
                )? {
                    return Ok((setting, format!("profile '{name}' in profiles.json")));
                }
            }
        }
        if let Some(setting) =
            hooks_trust_setting(object.get("muse_hooks_trust"), "registry default")?
        {
            return Ok((setting, "registry default in profiles.json".to_owned()));
        }
    }
    Ok(("decline".to_owned(), "built-in default".to_owned()))
}

/// The built-in headless approval timeout (#2421 agentctl-asks-never-block):
/// 0, deny at once. An agent never waits for a person to answer a
/// permission prompt unless its profile or registry asks for that.
pub const DEFAULT_APPROVAL_TIMEOUT_S: u64 = 0;
/// The built-in time the same interactive permission prompt must show before
/// the watcher refuses it (#2421).
pub const DEFAULT_PERMISSION_DENY_AFTER_S: u64 = 60;
/// The longest `permission_deny_after_s` accepted.
pub const MAX_PERMISSION_DENY_AFTER_S: u64 = 3600;

/// What happens when a managed agent's harness asks a person to approve a
/// call (#2421 agentctl-asks-never-block), resolved per agent from
/// profiles.json: each key from the agent's profile, then the file's
/// top-level registry default, then the built-in default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionPolicy {
    /// Interactive panes: the watcher refuses a recognised prompt (`deny`,
    /// the default) or only reports it (`report`).
    pub deny: bool,
    /// Interactive panes: how long the same prompt must show first.
    pub deny_after_s: u64,
    /// Headless agents: seconds a prompt waits for the owner; 0 denies at
    /// once (after the wrapper's short grace for the host's own hooks).
    pub approval_timeout_s: u64,
    /// Where each value came from, as `key=source` words, for reports.
    pub source: String,
}

impl Default for PermissionPolicy {
    fn default() -> Self {
        Self {
            deny: true,
            deny_after_s: DEFAULT_PERMISSION_DENY_AFTER_S,
            approval_timeout_s: DEFAULT_APPROVAL_TIMEOUT_S,
            source: "built-in default".to_owned(),
        }
    }
}

/// Validate `permission_prompts` (#2421): `"deny"` or `"report"`; fail closed.
fn permission_prompts_setting(
    value: Option<&Value>,
    label: &str,
) -> Result<Option<bool>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(setting)) if setting == "deny" => Ok(Some(true)),
        Some(Value::String(setting)) if setting == "report" => Ok(Some(false)),
        Some(other) => Err(fail(format!(
            "{label} permission_prompts must be \"deny\" or \"report\", not {other}"
        ))),
    }
}

/// Validate `approval_timeout_s` (#2421): 0 (deny at once) or 10 to 86400.
fn approval_timeout_setting(value: Option<&Value>, label: &str) -> Result<Option<u64>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number))
            if number
                .as_u64()
                .is_some_and(|seconds| seconds == 0 || (10..=86_400).contains(&seconds)) =>
        {
            Ok(number.as_u64())
        }
        Some(other) => Err(fail(format!(
            "{label} approval_timeout_s must be 0 (deny at once) or a whole number of seconds from 10 to 86400, not {other}"
        ))),
    }
}

/// Validate `permission_deny_after_s` (#2421): 0 to 3600.
fn deny_after_setting(value: Option<&Value>, label: &str) -> Result<Option<u64>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number))
            if number
                .as_u64()
                .is_some_and(|seconds| seconds <= MAX_PERMISSION_DENY_AFTER_S) =>
        {
            Ok(number.as_u64())
        }
        Some(other) => Err(fail(format!(
            "{label} permission_deny_after_s must be a whole number of seconds from 0 to {MAX_PERMISSION_DENY_AFTER_S}, not {other}"
        ))),
    }
}

/// The permission policy for one agent (#2421 agentctl-asks-never-block):
/// for each of `permission_prompts`, `permission_deny_after_s` and
/// `approval_timeout_s`, the agent's profile in profiles.json wins, then the
/// file's top-level registry default, then the built-in default (deny,
/// 60 s, 0 = deny at once). An invalid value refuses here.
pub(crate) fn permission_policy(
    cwd: &Path,
    registry: &Path,
    profile_name: Option<&str>,
) -> Result<PermissionPolicy, AgentError> {
    let root = configuration_root(cwd, registry, true)?;
    let raw = registry_policy(&root.join(".agentctl"))?;
    let mut policy = PermissionPolicy::default();
    // A record naming a profile the file no longer has (or no file at all)
    // cannot tell what its owner chose for interactive prompts: report only,
    // so a `report` that was removed with the profile is never overridden
    // by a refusal. The headless timeout keeps the defaults (deny at once).
    let missing = |mut policy: PermissionPolicy, name: &str| {
        policy.deny = false;
        policy.source = format!("profile '{name}' not in profiles.json: report only");
        policy
    };
    let Some(object) = raw else {
        return Ok(match profile_name {
            Some(name) => missing(policy, name),
            None => policy,
        });
    };
    let profile = profile_name.and_then(|name| {
        object
            .get("profiles")
            .and_then(Value::as_object)
            .and_then(|profiles| profiles.get(name))
            .and_then(Value::as_object)
            .map(|profile| (name, profile))
    });
    let profile_missing = profile_name.filter(|_| profile.is_none());
    let mut sources = Vec::new();
    let pick = |key: &str| -> (Option<&Value>, String) {
        if let Some((name, profile)) = profile {
            if let Some(value) = profile.get(key).filter(|value| !value.is_null()) {
                return (Some(value), format!("profile '{name}'"));
            }
        }
        match object.get(key).filter(|value| !value.is_null()) {
            Some(value) => (Some(value), "registry default".to_owned()),
            None => (None, "built-in default".to_owned()),
        }
    };
    let (value, from) = pick("permission_prompts");
    if let Some(deny) = permission_prompts_setting(value, &from)? {
        policy.deny = deny;
    }
    sources.push(format!("permission_prompts={from}"));
    let (value, from) = pick("permission_deny_after_s");
    if let Some(seconds) = deny_after_setting(value, &from)? {
        policy.deny_after_s = seconds;
    }
    sources.push(format!("permission_deny_after_s={from}"));
    let (value, from) = pick("approval_timeout_s");
    if let Some(seconds) = approval_timeout_setting(value, &from)? {
        policy.approval_timeout_s = seconds;
    }
    sources.push(format!("approval_timeout_s={from}"));
    policy.source = sources.join(" ");
    Ok(match profile_missing {
        Some(name) => missing(policy, name),
        None => policy,
    })
}

pub(crate) fn load_profiles(
    cwd: &Path,
    absent_ok: bool,
) -> Result<(PathBuf, BTreeMap<String, LaunchProfile>), AgentError> {
    let (path, profiles, _) = load_configuration(cwd, absent_ok)?;
    Ok((path, profiles))
}

/// Choose the directory whose `.agentctl/profiles.json` governs a start in `cwd`.
///
/// `cwd` wins when it has a profile file. Otherwise a conventional registry's project (the
/// parent of a registry directory named `.agentctl`) is used, the same project workspace policy
/// is read from, so an agent started in a worktree outside that project still finds the
/// project's profiles. When neither has one, the refusal names both paths, or with `absent_ok`
/// `cwd` is returned.
pub(crate) fn configuration_root(
    cwd: &Path,
    registry: &Path,
    absent_ok: bool,
) -> Result<PathBuf, AgentError> {
    let root = fs::canonicalize(cwd).map_err(|error| {
        fail(format!(
            "cwd is not a directory: {}: {error}",
            cwd.display()
        ))
    })?;
    let mut candidates = vec![root.clone()];
    if registry.file_name().and_then(|name| name.to_str()) == Some(".agentctl") {
        let registry = std::path::absolute(registry).map_err(|error| {
            fail(format!(
                "cannot resolve agent registry {}: {error}",
                registry.display()
            ))
        })?;
        if let Some(parent) = registry.parent() {
            let parent = fs::canonicalize(parent).unwrap_or_else(|_| parent.to_path_buf());
            if parent != root {
                candidates.push(parent);
            }
        }
    }
    for candidate in &candidates {
        if candidate.join(SHARED_PROFILE_PATH).exists() {
            return Ok(candidate.clone());
        }
        let path = candidate.join(PROFILE_PATH);
        match fs::symlink_metadata(&path) {
            Ok(_) => return Ok(candidate.clone()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(fail(format!(
                    "cannot inspect profile config {}: {error}",
                    path.display()
                )))
            }
        }
    }
    if candidates.len() > 1 && !absent_ok {
        return Err(fail(format!(
            "profile config does not exist: {} (nor beside the registry: {})",
            candidates[0].join(PROFILE_PATH).display(),
            candidates[1].join(PROFILE_PATH).display()
        )));
    }
    Ok(root)
}

/// Read the workspace policy belonging to a conventional project registry.
///
/// Nonstandard registry directories use the default behavior: they do
/// not acquire policy from an unrelated `.agentctl` directory beside them.
pub(crate) fn workspace_for_registry(registry: &Path) -> Result<Option<String>, AgentError> {
    let Some(object) = registry_policy(registry)? else {
        return Ok(None);
    };
    match object.get("workspace") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if valid_workspace(value) => Ok(Some(value.clone())),
        Some(_) => Err(fail(
            "profile config workspace must be 1-128 bytes, have no surrounding whitespace, and contain no control characters",
        )),
    }
}

/// The optional `term_backend` key: `"herdr"` or `"tmux"`.
fn backend_value(value: Option<&Value>) -> Result<Option<term_backend::BackendKind>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(raw)) => term_backend::BackendKind::parse(raw)
            .map(Some)
            .map_err(|_| {
                fail(format!(
                    "profile config term_backend must be \"herdr\" or \"tmux\", got {raw:?}"
                ))
            }),
        Some(_) => Err(fail(
            "profile config term_backend must be \"herdr\" or \"tmux\"",
        )),
    }
}

/// Read only the configured terminal backend for a conventional project registry.
pub(crate) fn backend_for_registry(
    registry: &Path,
) -> Result<Option<term_backend::BackendKind>, AgentError> {
    match registry_policy(registry)? {
        Some(object) => backend_value(object.get("term_backend")),
        None => Ok(None),
    }
}

/// Read only the configured wrkslots command for a conventional project registry.
pub(crate) fn wrkslots_for_registry(registry: &Path) -> Result<Option<String>, AgentError> {
    match registry_policy(registry)? {
        Some(object) => wrkslots_value(object.get("wrkslots")),
        None => Ok(None),
    }
}

/// The `herdr` key of the project's `.agentctl/profiles.json`, when configured (#742).
pub(crate) fn herdr_for_registry(registry: &Path) -> Result<Option<String>, AgentError> {
    match registry_policy(registry)? {
        Some(object) => wrkslots_value(object.get("herdr")),
        None => Ok(None),
    }
}

/// Most directories `launch_env.path_prepend` may name.
const MAX_PATH_PREPEND: usize = 16;
/// Longest path `launch_env` accepts, in bytes.
const MAX_LAUNCH_PATH_BYTES: usize = 4096;

/// The registry-wide launch environment (`launch_env` in `profiles.json`).
///
/// Every interactive agent this registry starts or revives gets it: before the harness command
/// line, agentctl types one `export` line into the pane's shell, after that shell's startup
/// files have run, so `path_prepend` stays first on the harness `PATH` under Herdr and tmux
/// alike, and `env_file` becomes `BASH_ENV`, which every non-interactive `bash -c` tool shell
/// sources afresh (editing the file reaches running agents on their next tool call).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct LaunchEnv {
    /// Absolute path exported as `BASH_ENV`.
    pub(crate) env_file: Option<String>,
    /// Absolute directories prepended, in order, to the harness `PATH`.
    pub(crate) path_prepend: Vec<String>,
}

impl LaunchEnv {
    /// The one shell line agentctl types before the harness: a leading space keeps it out of a
    /// `HISTCONTROL=ignorespace` history, values are single-quoted, and `"$PATH"` is expanded
    /// by the pane's own shell.
    pub(crate) fn shell_line(&self) -> String {
        let mut assignments = Vec::new();
        if let Some(file) = &self.env_file {
            assignments.push(format!("BASH_ENV={}", single_quote(file)));
        }
        if !self.path_prepend.is_empty() {
            assignments.push(format!(
                "PATH={}:\"$PATH\"",
                single_quote(&self.path_prepend.join(":"))
            ));
        }
        format!(" export {}", assignments.join(" "))
    }

    /// Codex runs tool commands through a login-shell snapshot whose startup files can put
    /// other directories ahead of a `PATH` prefix; `allow_login_shell=false` keeps the order.
    pub(crate) fn codex_needs_non_login_shell(&self) -> bool {
        !self.path_prepend.is_empty()
    }

    /// Refuse a launch whose configured file or directories do not exist, rather than start
    /// an agent that silently runs the global tools.
    pub(crate) fn check_present(&self) -> Result<(), AgentError> {
        if let Some(file) = &self.env_file {
            if !fs::metadata(file).is_ok_and(|metadata| metadata.is_file()) {
                return Err(fail(format!(
                    "profile config launch_env.env_file is not a readable regular file: {file}"
                )));
            }
        }
        for directory in &self.path_prepend {
            if !fs::metadata(directory).is_ok_and(|metadata| metadata.is_dir()) {
                return Err(fail(format!(
                    "profile config launch_env.path_prepend entry is not a directory: {directory}"
                )));
            }
        }
        Ok(())
    }
}

fn single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn launch_path(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.is_empty()
        && text.len() <= MAX_LAUNCH_PATH_BYTES
        && Path::new(text).is_absolute()
        && !text.chars().any(char::is_control))
    .then(|| text.to_owned())
}

/// The optional `launch_env` key: `{"env_file": ABS, "path_prepend": [ABS, ...]}`, at least one.
fn launch_env_value(value: Option<&Value>) -> Result<Option<LaunchEnv>, AgentError> {
    let object = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Object(object)) => object,
        Some(_) => {
            return Err(fail(
                "profile config launch_env must be an object with env_file and/or path_prepend",
            ))
        }
    };
    if let Some(key) = object
        .keys()
        .find(|key| !matches!(key.as_str(), "env_file" | "path_prepend"))
    {
        return Err(fail(format!(
            "profile config launch_env has unknown key {key:?}; use env_file and/or path_prepend"
        )));
    }
    let env_file = match object.get("env_file") {
        None | Some(Value::Null) => None,
        Some(value) => Some(launch_path(value).ok_or_else(|| {
            fail("profile config launch_env.env_file must be an absolute path without control characters")
        })?),
    };
    let path_prepend = match object.get("path_prepend") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(entries)) => {
            let mut directories: Vec<String> = Vec::with_capacity(entries.len());
            for entry in entries {
                let directory = launch_path(entry)
                    .filter(|directory| !directory.contains(':'))
                    .ok_or_else(|| {
                        fail("profile config launch_env.path_prepend entries must be absolute directories without ':' or control characters")
                    })?;
                if directories.contains(&directory) {
                    return Err(fail(format!(
                        "profile config launch_env.path_prepend names {directory} twice"
                    )));
                }
                directories.push(directory);
            }
            if directories.is_empty() || directories.len() > MAX_PATH_PREPEND {
                return Err(fail(format!(
                    "profile config launch_env.path_prepend must list 1-{MAX_PATH_PREPEND} directories"
                )));
            }
            directories
        }
        Some(_) => {
            return Err(fail(
                "profile config launch_env.path_prepend must be an array of absolute directories",
            ))
        }
    };
    if env_file.is_none() && path_prepend.is_empty() {
        return Err(fail(
            "profile config launch_env must set env_file and/or path_prepend",
        ));
    }
    Ok(Some(LaunchEnv {
        env_file,
        path_prepend,
    }))
}

/// Validate one `required_env` name list: unique, well-formed variable names (#1429).
fn required_names(value: Option<&Value>, label: &str) -> Result<Vec<String>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut names: Vec<String> = Vec::new();
            for item in items {
                let Some(name) = item.as_str().filter(|name| valid_env_name(name)) else {
                    return Err(fail(format!(
                        "{label} required_env names must match [A-Za-z_][A-Za-z0-9_]*"
                    )));
                };
                if names.iter().any(|seen| seen == name) {
                    return Err(fail(format!("{label} required_env names {name:?} twice")));
                }
                names.push(name.to_owned());
            }
            Ok(names)
        }
        Some(_) => Err(fail(format!(
            "{label} required_env must be an array of environment variable names"
        ))),
    }
}

/// MCP server names a Codex config declares, from its `[mcp_servers.X]`
/// tables (the `.env` subtable of a server is not another server).
pub(crate) fn codex_mcp_server_names(config_text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for line in config_text.lines() {
        let line = line.trim();
        let Some(rest) = line
            .strip_prefix("[mcp_servers.")
            .and_then(|r| r.strip_suffix(']'))
        else {
            continue;
        };
        let name = rest
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_matches(['"', '\'']);
        if !name.is_empty() && !names.iter().any(|seen| seen == name) {
            names.push(name.to_owned());
        }
    }
    names.sort();
    names
}

/// Whether the resolved Codex installation carries the provider mux
/// (its built-in MCP server): the mux binary and its config beside the
/// canonicalised `codex` on PATH.
fn codex_provider_mux_present() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join("codex");
        let Ok(canonical) = fs::canonicalize(&candidate) else {
            continue;
        };
        let Some(install) = canonical.parent() else {
            continue;
        };
        if install.join("bin/fast_mux").exists() && install.join("mcp/config.md").exists() {
            return true;
        }
    }
    false
}

/// The agentctl-owned empty MCP config a strict-MCP launch names,
/// written once under the registry (never a harness or user config).
pub(crate) fn empty_mcp_config(registry: &Path) -> std::path::PathBuf {
    let path = registry.join("mcp-empty.json");
    if !path.exists() {
        let _ = fs::write(&path, "{\"mcpServers\":{}}\n");
    }
    path
}

/// Arguments that start `harness` with no MCP servers (#2163), rendered
/// by agentctl so a profile never carries raw harness config: Claude
/// takes strict-MCP with the agentctl-owned empty config; Codex takes
/// one `-c mcp_servers.<name>.enabled=false` per server its user config
/// declares (a whole-table override does not clear them, and a raw `-c`
/// in a profile would refuse beside structured model/effort, so these
/// are appended after that validation, never stored in profile argv).
/// Muse has no per-launch form, so it refuses (fail closed).
pub(crate) fn no_mcp_arguments(harness: &str, registry: &Path) -> Result<Vec<String>, AgentError> {
    match harness {
        "claude" => Ok(vec![
            "--strict-mcp-config".to_owned(),
            "--mcp-config".to_owned(),
            empty_mcp_config(registry).display().to_string(),
        ]),
        "codex" => {
            let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
            let text = home
                .as_ref()
                .and_then(|home| fs::read_to_string(home.join(".codex/config.toml")).ok())
                .unwrap_or_default();
            let mut names = codex_mcp_server_names(&text);
            // The provider's built-in mux server is not in the user
            // config; it exists when the installation beside the
            // resolved `codex` carries its mux (bin/fast_mux and
            // mcp/config.md). Disabling a server Codex does not have
            // is an error, so it is named only when that mux is there.
            if codex_provider_mux_present() && !names.iter().any(|name| name == "meta_core") {
                names.push("meta_core".to_owned());
            }
            let mut arguments = Vec::new();
            for name in names {
                arguments.push("-c".to_owned());
                arguments.push(format!("mcp_servers.{name}.enabled=false"));
            }
            Ok(arguments)
        }
        "muse" => Err(fail(
            "no_mcp_servers has no per-launch form for harness \"muse\"; remove the key or the MCP servers for this profile",
        )),
        _ => Ok(Vec::new()),
    }
}

/// Arguments pinning a Claude launch to one MCP config file (#2558):
/// `--strict-mcp-config --mcp-config <path>`.
pub(crate) fn strict_mcp_arguments(path: &str) -> Vec<String> {
    vec![
        "--strict-mcp-config".to_owned(),
        "--mcp-config".to_owned(),
        path.to_owned(),
    ]
}

/// `argv` pinned to `path`: any strict flag or `--mcp-config` already
/// there is removed first, so the result names exactly one config and
/// a later profile path replaces an earlier rendered pin (#2558).
pub(crate) fn with_strict_mcp(argv: &[String], path: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len() + 3);
    let mut items = argv.iter().peekable();
    while let Some(item) = items.next() {
        if item == "--mcp-config" {
            // Skip this flag and every value it carries.
            while items.peek().is_some_and(|next| !next.starts_with('-')) {
                items.next();
            }
            continue;
        }
        if item == "--strict-mcp-config"
            || item.starts_with("--strict-mcp-config=")
            || item.starts_with("--mcp-config=")
        {
            continue;
        }
        out.push(item.clone());
    }
    out.extend(strict_mcp_arguments(path));
    out
}

/// `argv` with every `--mcp-config` / `--strict-mcp-config` removed:
/// a no-MCP or lean launch must not merge a recorded config (#2558).
pub(crate) fn strip_mcp_config(argv: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(argv.len());
    let mut items = argv.iter().peekable();
    while let Some(item) = items.next() {
        if item == "--mcp-config" {
            while items.peek().is_some_and(|next| !next.starts_with('-')) {
                items.next();
            }
            continue;
        }
        if item == "--strict-mcp-config"
            || item.starts_with("--strict-mcp-config=")
            || item.starts_with("--mcp-config=")
        {
            continue;
        }
        out.push(item.clone());
    }
    out
}

/// Refuse a launch whose strict-MCP config file is gone (#2558):
/// checked where the pin is rendered, so only that profile's launches
/// fail, never the whole profiles file.
pub(crate) fn check_strict_mcp_file(profile: &str, path: &str) -> Result<(), AgentError> {
    if std::path::Path::new(path).is_file() {
        Ok(())
    } else {
        Err(fail(format!(
            "profile {profile:?} strict_mcp_config does not name an existing file: {path:?}"
        )))
    }
}

/// Validate one `unset_env` name list: unique, well-formed variable names (#2163).
fn unset_names(value: Option<&Value>, label: &str) -> Result<Vec<String>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => {
            let mut names: Vec<String> = Vec::new();
            for item in items {
                let Some(name) = item.as_str().filter(|name| valid_env_name(name)) else {
                    return Err(fail(format!(
                        "{label} unset_env names must match [A-Za-z_][A-Za-z0-9_]*"
                    )));
                };
                if names.iter().any(|seen| seen == name) {
                    return Err(fail(format!("{label} unset_env names {name:?} twice")));
                }
                names.push(name.to_owned());
            }
            Ok(names)
        }
        Some(_) => Err(fail(format!(
            "{label} unset_env must be an array of environment variable names"
        ))),
    }
}

/// Validate the top-level `required_env` object: harness to required names (#1429).
pub(crate) fn registry_required_env(
    value: Option<&Value>,
) -> Result<BTreeMap<String, Vec<String>>, AgentError> {
    match value {
        None | Some(Value::Null) => Ok(BTreeMap::new()),
        Some(Value::Object(object)) => {
            let mut result = BTreeMap::new();
            for (harness, names) in object {
                if !matches!(harness.as_str(), "codex" | "claude" | "muse" | "agy" | "agentcloud") {
                    return Err(fail(format!(
                        "profile config required_env has unsupported harness {harness:?}; use one of agy, agentcloud, claude, codex, muse"
                    )));
                }
                result.insert(
                    harness.clone(),
                    required_names(Some(names), &format!("profile config required_env for harness {harness:?}"))?,
                );
            }
            Ok(result)
        }
        Some(_) => Err(fail(
            "profile config required_env must be an object mapping a harness to an array of environment variable names",
        )),
    }
}

/// The environment a launch will see: the caller's, overridden by literal entries.
pub(crate) fn effective_environment(entries: &[String]) -> BTreeMap<String, String> {
    let mut result: BTreeMap<String, String> = std::env::vars().collect();
    for entry in entries {
        if let Some((key, value)) = entry.split_once('=') {
            result.insert(key.to_owned(), value.to_owned());
        }
    }
    result
}

/// Refuse a launch missing a required variable (#1429 launch-required-env): present and
/// nonempty only. Names each missing variable, the declaring config, and a profile that
/// sets the missing names, when one exists.
pub(crate) fn check_required_env(
    harness: &str,
    effective: &BTreeMap<String, String>,
    registry_required: &BTreeMap<String, Vec<String>>,
    profile: Option<&LaunchProfile>,
    profiles: &[LaunchProfile],
) -> Result<(), AgentError> {
    let mut declared: Vec<(String, String)> = Vec::new();
    if let Some(names) = registry_required.get(harness) {
        for name in names {
            if !declared.iter().any(|(seen, _)| seen == name) {
                declared.push((
                    name.clone(),
                    format!("registry required_env for harness {harness:?} in profiles.json"),
                ));
            }
        }
    }
    if let Some(profile) = profile {
        for name in &profile.required_env {
            if !declared.iter().any(|(seen, _)| seen == name) {
                declared.push((
                    name.clone(),
                    format!("profile {:?} required_env", profile.name),
                ));
            }
        }
    }
    let missing: Vec<&(String, String)> = declared
        .iter()
        .filter(|(name, _)| effective.get(name).is_none_or(|value| value.is_empty()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    let detail = missing
        .iter()
        .map(|(name, source)| format!("{name} (declared by {source})"))
        .collect::<Vec<_>>()
        .join(", ");
    let missing_names: Vec<&str> = missing.iter().map(|(name, _)| name.as_str()).collect();
    let mut suggestion =
        "set the variable(s) in the launch environment or use a profile that sets them".to_owned();
    let mut candidates: Vec<&LaunchProfile> = profiles.iter().collect();
    candidates.sort_by(|a, b| a.name.cmp(&b.name));
    for candidate in candidates {
        if candidate.harness != harness
            || profile.is_some_and(|selected| selected.name == candidate.name)
        {
            continue;
        }
        let sets: std::collections::BTreeSet<&str> = candidate
            .environment
            .iter()
            .filter_map(|entry| entry.split_once('=').map(|(name, _)| name))
            .collect();
        if missing_names.iter().all(|name| sets.contains(name)) {
            suggestion = format!(
                "use --profile {:?} (it sets {}) or set the variable(s) in the launch environment",
                candidate.name,
                missing_names.join(", ")
            );
            break;
        }
    }
    Err(fail(format!(
        "refusing to launch harness {harness:?}: required environment variable(s) missing or empty: {detail}; {suggestion}"
    )))
}

/// Registry requirements, the selected profile, and all profiles for one launch (#1429).
pub(crate) type RequiredEnvContext = (
    BTreeMap<String, Vec<String>>,
    Option<LaunchProfile>,
    Vec<LaunchProfile>,
);

/// Registry requirements, the selected profile, and all profiles for one launch (#1429).
/// No config file means no requirements (backward compatible).
pub(crate) fn required_env_for_launch(
    cwd: &Path,
    registry: &Path,
    profile_name: Option<&str>,
) -> Result<RequiredEnvContext, AgentError> {
    let root = configuration_root(cwd, registry, true)?;
    if !root.join(PROFILE_PATH).exists() {
        return Ok((BTreeMap::new(), None, Vec::new()));
    }
    let raw = registry_policy(&root.join(".agentctl"))?;
    let Some(object) = raw else {
        return Ok((BTreeMap::new(), None, Vec::new()));
    };
    let registry_required = registry_required_env(object.get("required_env"))?;
    let profiles = load_profiles(&root, true)
        .map(|(_, map)| map)
        .unwrap_or_default();
    let selected = profile_name.and_then(|name| profiles.get(name).cloned());
    Ok((
        registry_required,
        selected,
        profiles.into_values().collect(),
    ))
}

/// Read only the launch environment for a conventional project registry.
pub(crate) fn launch_env_for_registry(registry: &Path) -> Result<Option<LaunchEnv>, AgentError> {
    match registry_policy(registry)? {
        Some(object) => launch_env_value(object.get("launch_env")),
        None => Ok(None),
    }
}

/// The raw project configuration object beside a conventional registry, if any.
fn registry_policy(registry: &Path) -> Result<Option<BTreeMap<String, Value>>, AgentError> {
    if registry.file_name().and_then(|name| name.to_str()) != Some(".agentctl") {
        return Ok(None);
    }
    let root = registry
        .parent()
        .ok_or_else(|| fail("agent registry has no project parent"))?;
    let path = root.join(PROFILE_PATH);
    match fs::symlink_metadata(&path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(fail(format!(
                "cannot inspect profile config {}: {error}",
                path.display()
            )))
        }
    }
    let config_parent = path.parent().expect("profile config parent");
    let parent = fs::symlink_metadata(config_parent).map_err(|error| {
        fail(format!(
            "cannot inspect profile config {}: {error}",
            path.display()
        ))
    })?;
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
        .map_err(|error| {
            fail(format!(
                "cannot open profile config {}: {error}",
                path.display()
            ))
        })?;
    let metadata = file.metadata().map_err(|error| {
        fail(format!(
            "cannot inspect profile config {}: {error}",
            path.display()
        ))
    })?;
    let uid = unsafe { libc::geteuid() };
    if parent.file_type().is_symlink()
        || !parent.is_dir()
        || parent.uid() != uid
        || parent.mode() & 0o077 != 0
        || !metadata.is_file()
        || metadata.nlink() != 1
        || metadata.uid() != uid
        || metadata.mode() & 0o077 != 0
    {
        return Err(fail(format!(
            "profile config must be a same-user private single-link regular file: {}",
            path.display()
        )));
    }
    require_ignored(root, &path)?;
    let mut bytes = Vec::new();
    file.by_ref()
        .take(MAX_CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            fail(format!(
                "cannot read profile config {}: {error}",
                path.display()
            ))
        })?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(fail(format!(
            "profile config exceeds {MAX_CONFIG_BYTES} bytes: {}",
            path.display()
        )));
    }
    let UniqueMap(object): UniqueMap<Value> = serde_json::from_slice(&bytes).map_err(|error| {
        fail(format!(
            "cannot read profile config {}: {error}",
            path.display()
        ))
    })?;
    Ok(Some(object))
}

/// Effort levels each harness accepts (#1216 agentctl-effort-option), or `None` when the
/// harness has no structured effort mapping. Claude Code's `--effort` takes low through
/// max; Muse takes none through ultra (ultra behind its env gate); Codex's
/// `model_reasoning_effort` takes minimal through ultra — Codex validates the level
/// against the chosen model itself, so agentctl does not narrow the list further.
pub(crate) fn effort_levels(harness: &str) -> Option<&'static [&'static str]> {
    match harness {
        "claude" => Some(&["low", "medium", "high", "xhigh", "max"]),
        "muse" => Some(&[
            "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
        ]),
        "codex" => Some(&["minimal", "low", "medium", "high", "xhigh", "max", "ultra"]),
        // The suffixes agy's model ids carry (`agy models`); see `harness::agy::effort_mismatch`.
        "agy" => Some(&["low", "medium", "high", "xhigh"]),
        _ => None,
    }
}

/// Refuse an effort a harness does not support, naming the harness and its levels.
pub(crate) fn validate_effort(harness: &str, effort: &str) -> Result<(), AgentError> {
    if !matches!(
        effort,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    ) {
        return Err(fail(format!("unsupported reasoning effort {effort:?}")));
    }
    match effort_levels(harness) {
        Some(levels) if levels.contains(&effort) => Ok(()),
        Some(levels) => Err(fail(format!(
            "reasoning effort {effort:?} is not supported for harness {harness:?}; accepted levels: {}",
            levels.join(", ")
        ))),
        None => Err(fail(format!(
            "reasoning effort is not supported for harness {harness:?}"
        ))),
    }
}

/// Refuse a model a harness cannot take (#1396 agentctl-console-effort-model):
/// the harness adapter is the only check — a harness with no structured launch
/// takes no structured model, and a model name is otherwise passed through for
/// the harness to accept, so agentctl keeps no model allowlist of its own.
pub(crate) fn validate_model(harness: &str, model: &str) -> Result<(), AgentError> {
    if model.is_empty()
        || model.len() > 256
        || model.contains('\0')
        || model.chars().any(char::is_whitespace)
        || model.starts_with('-')
    {
        return Err(fail(format!(
            "invalid model {model:?}: use the harness's model name (no spaces, at most 256 bytes)"
        )));
    }
    let takes_model = harness == "agentcloud"
        || crate::harness::adapter(harness).is_some_and(|adapter| adapter.structured_launch());
    if !takes_model {
        return Err(fail(format!(
            "model is not supported for harness {harness:?}"
        )));
    }
    Ok(())
}

pub(crate) fn reasoning_arguments(
    harness: &str,
    effort: Option<&str>,
) -> Result<Vec<String>, AgentError> {
    let Some(effort) = effort else {
        return Ok(Vec::new());
    };
    // agentcloud maps effort through its own create options, not a local harness adapter.
    if harness != "agentcloud" {
        validate_effort(harness, effort)?;
    } else if !matches!(
        effort,
        "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max" | "ultra"
    ) {
        return Err(fail(format!("unsupported reasoning effort {effort:?}")));
    }
    crate::harness::adapter(harness)
        .filter(|adapter| adapter.structured_launch())
        .and_then(|adapter| adapter.reasoning_arguments(effort))
        .ok_or_else(|| {
            fail(format!(
                "reasoning effort is not supported for harness {harness:?}"
            ))
        })
}

/// The registry settings file (#702 send-hard-timeout): `settings.json` in the registry
/// directory, for project-wide settings that are not launch profiles. Unlike `profiles.json` it
/// is read tolerantly: a key this build does not know is ignored, and older builds never read
/// the file, so adding a key breaks no binary.
pub(crate) const SETTINGS_FILE: &str = "settings.json";

/// The `settings.json` key that sets the hard deadline of `agentctl send` and `agentctl drain`.
pub(crate) const SEND_DEADLINE_KEY: &str = "send_deadline_seconds";

/// The hard deadline of `agentctl send` and `agentctl drain` when neither the call
/// (`--deadline`) nor the registry's `settings.json` sets one: 10 minutes (owner, 2026-10-29).
pub(crate) const DEFAULT_SEND_DEADLINE: Duration = Duration::from_secs(600);

/// Longest `send_deadline_seconds` accepted: one day.
const MAX_SEND_DEADLINE_SECONDS: f64 = 86_400.0;

/// Largest `settings.json` read.
const MAX_SETTINGS_BYTES: u64 = 64 * 1024;

/// The `settings.json` key that bounds how long a prompt may wait in a queue untyped before it
/// is set aside and its sender told it was never typed (#2874 agentctl-send-pending-no-recipient).
pub(crate) const PENDING_EXPIRY_KEY: &str = "pending_expiry_seconds";

/// The pending bound when the registry's `settings.json` does not set one: 6 hours from the
/// prompt's `queued_at` (liaison-approved, #2874). A prompt's own `--ttl` wins when it is set.
pub(crate) const DEFAULT_PENDING_EXPIRY: Duration = Duration::from_secs(6 * 3600);

/// Longest `pending_expiry_seconds` accepted: seven days.
const MAX_PENDING_EXPIRY_SECONDS: f64 = 7.0 * 86_400.0;

/// The `settings.json` key for the age at which a still-pending prompt is stale: the watcher
/// reports it and tells its sender once (#2874). `watch-agents --queue-stale-minutes` overrides
/// it when given.
pub(crate) const QUEUE_STALE_KEY: &str = "queue_stale_seconds";

/// The stale threshold when neither the watcher flag nor `settings.json` sets one: 10 minutes.
pub(crate) const DEFAULT_QUEUE_STALE: Duration = Duration::from_secs(600);

/// Longest `queue_stale_seconds` accepted: one day.
const MAX_QUEUE_STALE_SECONDS: f64 = 86_400.0;

/// The `settings.json` key that caps effective direct reports (#3015).
pub(crate) const DIRECT_REPORT_CAP_KEY: &str = "direct_report_cap";
/// Effective direct reports allowed when the setting is absent (#3015).
pub(crate) const DEFAULT_DIRECT_REPORT_CAP: usize = 8;
/// Effective direct reports at which a split warning is printed (#3015).
pub(crate) const DIRECT_REPORT_WARNING_AT: usize = 6;
/// Uncounted live tree children at which the cap warns that the tree
/// is materially wider than the span it counts (#3129): fewer is a
/// stray lane, this many is load no refusal will ever name.
pub(crate) const DIRECT_REPORT_TREE_WARNING_EXCESS: usize = 3;
/// Largest `direct_report_cap` accepted (#3015).
pub(crate) const MAX_DIRECT_REPORT_CAP: u64 = 1_000_000;

/// The registry's send deadline from `registry/settings.json` (`send_deadline_seconds`, positive
/// seconds, at most one day), else [`DEFAULT_SEND_DEADLINE`]. A missing file or key is the
/// default without comment. A file or value that cannot be used is also the default, with a
/// warning for the caller to print: a damaged settings file must never stop a send.
pub(crate) fn send_deadline(registry: &Path) -> (Duration, Option<String>) {
    seconds_setting(
        registry,
        SEND_DEADLINE_KEY,
        DEFAULT_SEND_DEADLINE,
        MAX_SEND_DEADLINE_SECONDS,
        "send deadline",
    )
}

/// The registry's pending bound (`pending_expiry_seconds`, positive seconds, at most seven
/// days), else [`DEFAULT_PENDING_EXPIRY`], read as [`send_deadline`] reads its key.
pub(crate) fn pending_expiry(registry: &Path) -> (Duration, Option<String>) {
    seconds_setting(
        registry,
        PENDING_EXPIRY_KEY,
        DEFAULT_PENDING_EXPIRY,
        MAX_PENDING_EXPIRY_SECONDS,
        "pending bound",
    )
}

/// The registry's stale threshold (`queue_stale_seconds`, positive seconds, at most one day),
/// else [`DEFAULT_QUEUE_STALE`], read as [`send_deadline`] reads its key.
pub(crate) fn queue_stale(registry: &Path) -> (Duration, Option<String>) {
    seconds_setting(
        registry,
        QUEUE_STALE_KEY,
        DEFAULT_QUEUE_STALE,
        MAX_QUEUE_STALE_SECONDS,
        "stale threshold",
    )
}

/// One positive-seconds key of `registry/settings.json`, at most `maximum`, else `default`. A
/// missing file or key is the default without comment; a file or value that cannot be used is
/// the default with a warning naming `what`. Keys this build does not know are ignored.
fn seconds_setting(
    registry: &Path,
    key: &str,
    default: Duration,
    maximum: f64,
    what: &str,
) -> (Duration, Option<String>) {
    let path = registry.join(SETTINGS_FILE);
    let fallback = |problem: String| {
        (
            default,
            Some(format!(
                "{problem}; using the default {what} of {} s",
                default.as_secs()
            )),
        )
    };
    let value = match setting_value(registry, key) {
        SettingValue::Absent => return (default, None),
        SettingValue::Problem(problem) => return fallback(problem),
        SettingValue::Value(value) => value,
    };
    match value
        .as_f64()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .filter(|seconds| *seconds <= maximum)
    {
        Some(seconds) => (Duration::from_secs_f64(seconds), None),
        None => fallback(format!(
            "{key} in {} must be a positive number of seconds, at most {maximum}, got {value}",
            path.display()
        )),
    }
}

/// The registry's pacing policy (#3131): the `pacing` object of
/// `settings.json`, with `tier0` as the switch and positive whole
/// seconds for `tier0_quiet_seconds`, `tier0_deadline_seconds`,
/// `tier1_deadline_seconds` and `tier2_deadline_seconds`. Absent
/// fields keep the calibrated defaults; an unusable object or field
/// keeps them all, with a warning, because pacing must never stop a
/// watcher from starting.
pub(crate) fn pacing_policy(registry: &Path) -> (agent_queue::pacing::Policy, Option<String>) {
    let default = agent_queue::pacing::Policy::default();
    let value = match setting_value(registry, "pacing") {
        SettingValue::Absent => return (default, None),
        SettingValue::Problem(problem) => {
            return (
                default,
                Some(format!("{problem}; using the default pacing policy")),
            );
        }
        SettingValue::Value(value) => value,
    };
    let Some(object) = value.as_object() else {
        return (
            default,
            Some(
                "pacing in settings.json must be an object; using the default pacing policy"
                    .to_owned(),
            ),
        );
    };
    let mut policy = default;
    let mut valid = true;
    if let Some(tier0) = object.get("tier0") {
        match tier0.as_bool() {
            Some(value) => policy.tier0 = value,
            None => valid = false,
        }
    }
    for (key, field) in [
        ("tier0_quiet_seconds", &mut policy.tier0_quiet_seconds),
        ("tier0_deadline_seconds", &mut policy.tier0_deadline_seconds),
        ("tier1_deadline_seconds", &mut policy.tier1_deadline_seconds),
        ("tier2_deadline_seconds", &mut policy.tier2_deadline_seconds),
    ] {
        if let Some(value) = object.get(key) {
            match value.as_u64().filter(|s| (1..=86_400).contains(s)) {
                Some(seconds) => *field = seconds,
                None => valid = false,
            }
        }
    }
    if valid {
        (policy, None)
    } else {
        (
            default,
            Some(
                "pacing in settings.json has an unusable field; using the default pacing policy"
                    .to_owned(),
            ),
        )
    }
}

/// One key of `registry/settings.json`, read tolerantly: a missing file,
/// key, or `null` is absent; an unreadable, oversized, non-JSON, or
/// non-object file is a problem for the caller to warn about.
pub(crate) enum SettingValue {
    Absent,
    Value(Value),
    Problem(String),
}

pub(crate) fn setting_value(registry: &Path, key: &str) -> SettingValue {
    let path = registry.join(SETTINGS_FILE);
    let mut text = String::new();
    match fs::File::open(&path) {
        Ok(file) => {
            if let Err(error) = file.take(MAX_SETTINGS_BYTES + 1).read_to_string(&mut text) {
                return SettingValue::Problem(format!("cannot read {}: {error}", path.display()));
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return SettingValue::Absent;
        }
        Err(error) => {
            return SettingValue::Problem(format!("cannot read {}: {error}", path.display()))
        }
    }
    if text.len() as u64 > MAX_SETTINGS_BYTES {
        return SettingValue::Problem(format!(
            "{} is larger than {MAX_SETTINGS_BYTES} bytes",
            path.display()
        ));
    }
    let document: Value = match serde_json::from_str(&text) {
        Ok(document) => document,
        Err(error) => {
            return SettingValue::Problem(format!("{} is not JSON: {error}", path.display()))
        }
    };
    let Some(settings) = document.as_object() else {
        return SettingValue::Problem(format!("{} is not a JSON object", path.display()));
    };
    match settings.get(key) {
        None | Some(Value::Null) => SettingValue::Absent,
        Some(value) => SettingValue::Value(value.clone()),
    }
}

/// The registry's direct-report cap (#3015): `direct_report_cap` in
/// `settings.json`, a JSON integer from 0 to 1000000 only (no boolean,
/// no `8.0`). Absent or `null` is [`DEFAULT_DIRECT_REPORT_CAP`] without
/// comment, 0 turns the cap off (`None`), and an unusable file or value
/// is the default with a warning for the caller to print.
pub(crate) fn direct_report_cap(registry: &Path) -> (Option<usize>, Option<String>) {
    let fallback = |problem: String| {
        (
            Some(DEFAULT_DIRECT_REPORT_CAP),
            Some(format!(
                "{problem}; using the default direct-report cap of {DEFAULT_DIRECT_REPORT_CAP}"
            )),
        )
    };
    let value = match setting_value(registry, DIRECT_REPORT_CAP_KEY) {
        SettingValue::Absent => return (Some(DEFAULT_DIRECT_REPORT_CAP), None),
        SettingValue::Problem(problem) => return fallback(problem),
        SettingValue::Value(value) => value,
    };
    match value
        .as_u64()
        .filter(|cap| *cap <= MAX_DIRECT_REPORT_CAP)
        .and_then(|cap| usize::try_from(cap).ok())
    {
        Some(0) => (None, None),
        Some(cap) => (Some(cap), None),
        None => fallback(format!(
            "{DIRECT_REPORT_CAP_KEY} in {} must be an integer from 0 to {MAX_DIRECT_REPORT_CAP} (0 turns the cap off), got {value}",
            registry.join(SETTINGS_FILE).display()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn codex_server_names_take_the_table_head_once_sorted() {
        // #2558 parity: the Python edition's codex_mcp_server_names_in
        // gives the same list for the same text (its own test).
        let text = "[mcp_servers.beta.env]\nX = 1\n[mcp_servers.\"alpha\"]\n  [mcp_servers.beta]\n[other]\n";
        assert_eq!(codex_mcp_server_names(text), ["alpha", "beta"]);
    }

    #[test]
    fn effort_unit_flag_finds_only_the_harness_effort_form() {
        let argv = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            effort_unit_flag("claude", &argv(&["--strict-mcp-config", "--effort", "max"])),
            Some("--effort".to_owned())
        );
        assert_eq!(
            effort_unit_flag(
                "codex",
                &argv(&["--yolo", "-c", "model_reasoning_effort=low"])
            ),
            Some("-c".to_owned())
        );
        assert_eq!(
            effort_unit_flag("codex", &argv(&["--yolo", "-c", "x=1"])),
            None
        );
        assert_eq!(
            effort_unit_flag("claude", &argv(&["--strict-mcp-config", "--mcp-config=/p"])),
            None
        );
        assert_eq!(effort_unit_flag("muse", &argv(&["--effort=max"])), None);
    }

    #[test]
    fn the_send_deadline_comes_from_settings_json_and_falls_back_to_ten_minutes() {
        // #702 send-hard-timeout: a missing file or key is the default without comment; a
        // usable value wins; anything unusable is the default with a warning, never an error;
        // keys this build does not know are ignored.
        let registry = std::env::temp_dir().join(format!(
            "agentctl-send-deadline-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&registry).unwrap();
        assert_eq!(send_deadline(&registry), (DEFAULT_SEND_DEADLINE, None));
        assert_eq!(DEFAULT_SEND_DEADLINE, Duration::from_secs(600));
        let write = |text: &str| fs::write(registry.join(SETTINGS_FILE), text).unwrap();
        write(r#"{"send_deadline_seconds": 300, "a_future_key": {"x": 1}}"#);
        assert_eq!(send_deadline(&registry), (Duration::from_secs(300), None));
        write(r#"{"send_deadline_seconds": 0.5}"#);
        assert_eq!(send_deadline(&registry), (Duration::from_millis(500), None));
        write(r#"{"other": true}"#);
        assert_eq!(send_deadline(&registry), (DEFAULT_SEND_DEADLINE, None));
        write(r#"{"send_deadline_seconds": null}"#);
        assert_eq!(send_deadline(&registry), (DEFAULT_SEND_DEADLINE, None));
        for bad in [
            r#"{"send_deadline_seconds": 0}"#,
            r#"{"send_deadline_seconds": -5}"#,
            r#"{"send_deadline_seconds": "300"}"#,
            r#"{"send_deadline_seconds": 1e9}"#,
            "[1, 2]",
            "not json",
        ] {
            write(bad);
            let (deadline, warning) = send_deadline(&registry);
            assert_eq!(deadline, DEFAULT_SEND_DEADLINE, "{bad}");
            let warning = warning.unwrap_or_else(|| panic!("no warning for {bad}"));
            assert!(
                warning.contains("default send deadline of 600 s"),
                "{warning}"
            );
        }
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn the_pending_bound_and_stale_threshold_are_named_settings_with_named_defaults() {
        // #2874 MUST (b): both bounds are keys of the registry's settings.json beside the send
        // deadline, with one named default each (6 hours, 10 minutes); a damaged value is the
        // default with a warning naming the key; and a file carrying them leaves the send
        // deadline read unchanged (reader skew: the reader ignores keys it does not know).
        let registry = std::env::temp_dir().join(format!(
            "agentctl-pending-bound-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&registry).unwrap();
        assert_eq!(DEFAULT_PENDING_EXPIRY, Duration::from_secs(21_600));
        assert_eq!(DEFAULT_QUEUE_STALE, Duration::from_secs(600));
        assert_eq!(pending_expiry(&registry), (DEFAULT_PENDING_EXPIRY, None));
        assert_eq!(queue_stale(&registry), (DEFAULT_QUEUE_STALE, None));
        let write = |text: &str| fs::write(registry.join(SETTINGS_FILE), text).unwrap();
        write(&format!(
            r#"{{"{PENDING_EXPIRY_KEY}": 3600, "{QUEUE_STALE_KEY}": 120, "send_deadline_seconds": 300}}"#
        ));
        assert_eq!(
            pending_expiry(&registry),
            (Duration::from_secs(3_600), None)
        );
        assert_eq!(queue_stale(&registry), (Duration::from_secs(120), None));
        assert_eq!(send_deadline(&registry), (Duration::from_secs(300), None));
        write(r#"{"pending_expiry_seconds": 99999999, "queue_stale_seconds": -1}"#);
        let (bound, warning) = pending_expiry(&registry);
        assert_eq!(bound, DEFAULT_PENDING_EXPIRY);
        let warning = warning.expect("a warning");
        assert!(warning.contains("pending_expiry_seconds"), "{warning}");
        assert!(
            warning.contains("default pending bound of 21600 s"),
            "{warning}"
        );
        let (threshold, warning) = queue_stale(&registry);
        assert_eq!(threshold, DEFAULT_QUEUE_STALE);
        assert!(warning.expect("a warning").contains("queue_stale_seconds"));
        fs::remove_dir_all(&registry).unwrap();
    }

    #[test]
    fn strict_mcp_config_is_claude_only_and_never_doubles() {
        // #2558: the profile key renders Claude's strict-MCP flags, refuses
        // on another harness at load, and never doubles the flags.
        assert_eq!(
            strict_mcp_arguments("/cfg/empty.json"),
            ["--strict-mcp-config", "--mcp-config", "/cfg/empty.json"]
        );
        let once = with_strict_mcp(&["--yolo".to_owned()], "/cfg/empty.json");
        let twice = with_strict_mcp(&once, "/cfg/empty.json");
        assert_eq!(once, twice);
        assert_eq!(
            twice
                .iter()
                .filter(|arg| *arg == "--strict-mcp-config")
                .count(),
            1
        );
    }

    #[test]
    fn strict_mcp_config_on_a_non_claude_profile_is_refused_at_load() {
        // #2558: a named load error, not a launch-time surprise.
        let root = std::env::temp_dir().join(format!(
            "agentctl-strict-mcp-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        let directory = root.join(".agentctl");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            root.join(PROFILE_PATH),
            r#"{"schema":"agentctl-profiles/v1","profiles":{"bad":{"harness":"codex","mode":"interactive","argv":["--yolo"],"strict_mcp_config":"/cfg/empty.json"}}}"#,
        )
        .unwrap();
        fs::set_permissions(root.join(PROFILE_PATH), fs::Permissions::from_mode(0o600)).unwrap();
        let error = load_profiles(&root, false).unwrap_err();
        assert!(error.to_string().contains("strict_mcp_config"), "{error}");
        assert!(error.to_string().contains("claude"), "{error}");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn hooks_trust_policy_precedence_and_fail_closed() {
        // #1932: per-profile muse_hooks_trust wins, then the top-level
        // registry default, then the built-in decline; invalid refuses.
        let root = std::env::temp_dir().join(format!(
            "agentctl-hooks-trust-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let registry = root.join("registry");
        assert_eq!(
            hooks_trust_policy(&root, &registry, None).unwrap(),
            ("decline".to_owned(), "built-in default".to_owned())
        );
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        let directory = root.join(".agentctl");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("profiles.json");
        let write = |text: &str| {
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(
            r#"{"schema":"agentctl-profiles/v1","muse_hooks_trust":"trust","profiles":{"plain":{"harness":"muse","mode":"interactive","argv":["--approval-mode=never"]},"own":{"harness":"muse","mode":"interactive","argv":["--approval-mode=never"],"muse_hooks_trust":"decline"}}}"#,
        );
        assert_eq!(
            hooks_trust_policy(&root, &registry, Some("plain")).unwrap(),
            (
                "trust".to_owned(),
                "registry default in profiles.json".to_owned()
            )
        );
        assert_eq!(
            hooks_trust_policy(&root, &registry, Some("own")).unwrap(),
            (
                "decline".to_owned(),
                "profile 'own' in profiles.json".to_owned()
            )
        );
        assert_eq!(
            hooks_trust_policy(&root, &registry, None).unwrap().0,
            "trust"
        );
        write(r#"{"schema":"agentctl-profiles/v1","muse_hooks_trust":"sometimes","profiles":{}}"#);
        assert!(hooks_trust_policy(&root, &registry, None)
            .unwrap_err()
            .to_string()
            .contains("muse_hooks_trust must be"));
        assert!(load_configuration(&root, false)
            .unwrap_err()
            .to_string()
            .contains("muse_hooks_trust must be"));
        write(
            r#"{"schema":"agentctl-profiles/v1","profiles":{"own":{"harness":"muse","mode":"interactive","argv":["--approval-mode=never"],"muse_hooks_trust":"maybe"}}}"#,
        );
        assert!(hooks_trust_policy(&root, &registry, Some("own"))
            .unwrap_err()
            .to_string()
            .contains("muse_hooks_trust must be"));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn permission_policy_precedence_defaults_and_fail_closed() {
        // #2421: each key from the profile, then the registry default, then
        // the built-in (deny, 60 s, 0 = deny at once); invalid refuses.
        let root = std::env::temp_dir().join(format!(
            "agentctl-permission-policy-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let registry = root.join("registry");
        assert_eq!(
            permission_policy(&root, &registry, None).unwrap(),
            PermissionPolicy::default()
        );
        // No file at all, yet the record names a profile: report only.
        assert!(!permission_policy(&root, &registry, Some("p")).unwrap().deny);
        assert_eq!(PermissionPolicy::default().approval_timeout_s, 0);
        assert_eq!(PermissionPolicy::default().deny_after_s, 60);
        assert!(PermissionPolicy::default().deny);
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        let directory = root.join(".agentctl");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("profiles.json");
        let write = |text: &str| {
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        };
        write(
            r#"{"schema":"agentctl-profiles/v1","approval_timeout_s":600,"permission_deny_after_s":120,"profiles":{"plain":{"harness":"claude","mode":"interactive","argv":["--dangerously-skip-permissions"]},"own":{"harness":"claude","mode":"interactive","argv":["--dangerously-skip-permissions"],"permission_prompts":"report","approval_timeout_s":0}}}"#,
        );
        let plain = permission_policy(&root, &registry, Some("plain")).unwrap();
        assert!(plain.deny);
        assert_eq!(plain.deny_after_s, 120);
        assert_eq!(plain.approval_timeout_s, 600);
        assert!(
            plain.source.contains("approval_timeout_s=registry default"),
            "{}",
            plain.source
        );
        assert!(
            plain.source.contains("permission_prompts=built-in default"),
            "{}",
            plain.source
        );
        let own = permission_policy(&root, &registry, Some("own")).unwrap();
        assert!(!own.deny);
        assert_eq!(own.deny_after_s, 120);
        assert_eq!(own.approval_timeout_s, 0);
        assert!(
            own.source.contains("permission_prompts=profile 'own'"),
            "{}",
            own.source
        );
        // A record naming a profile the file no longer has: report only
        // (second review, finding 5), headless default unchanged.
        let missing = permission_policy(&root, &registry, Some("gone")).unwrap();
        assert!(!missing.deny, "{missing:?}");
        assert_eq!(
            missing.approval_timeout_s, 600,
            "registry default still applies"
        );
        assert!(
            missing
                .source
                .contains("profile 'gone' not in profiles.json"),
            "{}",
            missing.source
        );
        // The keys are known fields: the file loads with them.
        let (_, profiles) = load_profiles(&root, false).unwrap();
        assert!(profiles.contains_key("own"));
        for (text, needle) in [
            (
                r#"{"schema":"agentctl-profiles/v1","approval_timeout_s":5,"profiles":{}}"#,
                "approval_timeout_s must be 0",
            ),
            (
                r#"{"schema":"agentctl-profiles/v1","permission_deny_after_s":7200,"profiles":{}}"#,
                "permission_deny_after_s must be",
            ),
            (
                r#"{"schema":"agentctl-profiles/v1","profiles":{"own":{"harness":"claude","mode":"interactive","argv":["--dangerously-skip-permissions"],"permission_prompts":"approve"}}}"#,
                "permission_prompts must be",
            ),
        ] {
            write(text);
            assert!(
                load_configuration(&root, false)
                    .unwrap_err()
                    .to_string()
                    .contains(needle),
                "{text}"
            );
            assert!(
                permission_policy(&root, &registry, Some("own"))
                    .unwrap_err()
                    .to_string()
                    .contains(needle),
                "{text}"
            );
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_muse_launch_without_the_question_kill_flag_warns() {
        // #1158: only Muse is detectable from launch arguments alone.
        let bare = vec!["--trust-workspace".to_owned()];
        let warning = blocking_question_warning("muse", &bare).expect("warns");
        assert!(
            warning.contains("--disable-request-user-input"),
            "{warning}"
        );
        let guarded = vec![
            "--trust-workspace".to_owned(),
            "--disable-request-user-input".to_owned(),
        ];
        assert_eq!(blocking_question_warning("muse", &guarded), None);
        assert_eq!(blocking_question_warning("claude", &bare), None);
        assert_eq!(blocking_question_warning("codex", &bare), None);
    }

    #[test]
    fn unknown_keys_are_ignored_with_a_warning_at_every_level() {
        use serde_json::json;
        let document: Document = serde_json::from_value(json!({
            "schema": SCHEMA,
            "future_key": {"anything": 1},
            "another": true,
            "profiles": {"worker": {"harness": "codex", "mode": "interactive"}}
        }))
        .unwrap();
        assert_eq!(
            document.unknown.keys().collect::<Vec<_>>(),
            ["another", "future_key"]
        );
        let warning = unknown_paths_warning(
            Path::new("/p/.agentctl/profiles.json"),
            document.unknown.0.keys().cloned().collect(),
        )
        .unwrap();
        assert!(
            warning.contains("does not know: another, future_key;"),
            "{warning}"
        );
        assert!(unknown_paths_warning(Path::new("/p"), Vec::new()).is_none());
        // Duplicate keys are refused inside an unknown key's value and among unknown keys, as
        // everywhere else in the file.
        for text in [
            r#"{"schema": "agentctl-profiles/v1", "profiles": {}, "x": 1, "x": 2}"#,
            r#"{"schema": "agentctl-profiles/v1", "profiles": {}, "x": [{"a": 1, "a": 2}]}"#,
        ] {
            assert!(serde_json::from_str::<Document>(text).is_err(), "{text}");
        }
        // A key a newer agentctl added inside a profile, or inside its agentcloud settings, is
        // named by its path and forgotten (#809 chat-bridge-json-forward-compat).
        let mut document = serde_json::from_value::<Document>(json!({
            "schema": SCHEMA,
            "profiles": {"worker": {"harness": "agentcloud", "mode": "interactive",
                                    "surprise": 1, "agentcloud": {"provison": true}}}
        }))
        .expect("profile keys this build does not know are read around");
        let (name, mut raw) = document.profiles.0.pop_first().expect("one profile");
        assert_eq!(
            take_unknown_profile_keys(&name, &mut raw),
            [
                "profiles.worker.surprise",
                "profiles.worker.agentcloud.provison"
            ]
        );
        assert!(raw.unknown.is_empty());
        assert!(raw.agentcloud.expect("agentcloud").unknown.is_empty());
    }

    #[test]
    fn launch_env_accepts_files_and_directories_and_refuses_mistakes() {
        use serde_json::json;
        let parsed = launch_env_value(Some(&json!({
            "env_file": "/team/env.sh",
            "path_prepend": ["/team/bin", "/team/more"]
        })))
        .unwrap()
        .unwrap();
        assert_eq!(parsed.env_file.as_deref(), Some("/team/env.sh"));
        assert_eq!(parsed.path_prepend, ["/team/bin", "/team/more"]);
        assert!(parsed.codex_needs_non_login_shell());
        assert_eq!(
            parsed.shell_line(),
            " export BASH_ENV='/team/env.sh' PATH='/team/bin:/team/more':\"$PATH\""
        );
        let only_file = launch_env_value(Some(&json!({"env_file": "/team/env.sh"})))
            .unwrap()
            .unwrap();
        assert!(!only_file.codex_needs_non_login_shell());
        assert_eq!(launch_env_value(None).unwrap(), None);
        assert_eq!(launch_env_value(Some(&Value::Null)).unwrap(), None);
        for (bad, needle) in [
            (json!("x"), "must be an object"),
            (json!({}), "must set env_file"),
            (json!({"path": ["/a"]}), "unknown key"),
            (json!({"env_file": "relative/env.sh"}), "absolute path"),
            (json!({"env_file": "/a\nb"}), "absolute path"),
            (json!({"path_prepend": "/a"}), "array"),
            (json!({"path_prepend": []}), "1-16"),
            (json!({"path_prepend": ["/a:/b"]}), "without ':'"),
            (json!({"path_prepend": ["bin"]}), "absolute"),
            (json!({"path_prepend": ["/a", "/a"]}), "twice"),
        ] {
            let error = launch_env_value(Some(&bad)).unwrap_err().to_string();
            assert!(error.contains(needle), "{bad}: {error}");
        }
    }

    #[test]
    fn launch_env_presence_check_names_the_missing_path() {
        let root = std::env::temp_dir().join(format!("agentctl-launch-env-{}", std::process::id()));
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::write(root.join("env.sh"), "export X=1\n").unwrap();
        let good = LaunchEnv {
            env_file: Some(root.join("env.sh").display().to_string()),
            path_prepend: vec![root.join("bin").display().to_string()],
        };
        good.check_present().unwrap();
        let missing = LaunchEnv {
            env_file: Some(root.join("absent.sh").display().to_string()),
            path_prepend: Vec::new(),
        };
        assert!(missing
            .check_present()
            .unwrap_err()
            .to_string()
            .contains("absent.sh"));
        let not_dir = LaunchEnv {
            env_file: None,
            path_prepend: vec![root.join("env.sh").display().to_string()],
        };
        assert!(not_dir
            .check_present()
            .unwrap_err()
            .to_string()
            .contains("not a directory"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn profile_resume_rejects_duplicate_native_subcommands_but_preserves_raw_only_policy() {
        let arguments = vec!["resume".to_owned(), "raw-conversation".to_owned()];
        for harness in ["codex", "muse"] {
            assert!(validate_structured_harness_argument_conflicts(
                "launch", harness, &arguments, false, false, false
            )
            .is_ok());
            let error = validate_structured_harness_argument_conflicts(
                "launch", harness, &arguments, false, false, true,
            )
            .unwrap_err();
            assert_eq!(
                error.to_string(),
                "launch cannot repeat the structured resume selector in raw arguments"
            );
            let mut profile_arguments = arguments.clone();
            profile_arguments.push(
                if harness == "codex" {
                    "--yolo"
                } else {
                    "--approval-mode=never"
                }
                .to_owned(),
            );
            let profile = parse(serde_json::json!({
                "harness": harness,
                "mode": "interactive",
                "argv": profile_arguments,
            }))
            .expect("raw-only profile remains valid");
            assert_eq!(profile.argv, profile_arguments);
        }
    }

    #[test]
    fn workspace_labels_are_bounded_literal_non_control_text() {
        assert!(valid_workspace("project-agents"));
        assert!(valid_workspace("project ☃"));
        for invalid in ["", " leading", "trailing ", "line\nfeed", "tab\tlabel"] {
            assert!(!valid_workspace(invalid), "accepted {invalid:?}");
        }
        assert!(!valid_workspace(&"x".repeat(129)));
        assert!(valid_workspace(&"x".repeat(128)));
    }

    #[test]
    fn configuration_exposes_workspace_only_to_its_project_registry() {
        let root = std::env::temp_dir().join(format!(
            "agentctl-profiles-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        let directory = root.join(".agentctl");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        let path = directory.join("profiles.json");
        fs::write(
            &path,
            r#"{"schema":"agentctl-profiles/v1","workspace":"project-agents","profiles":{}}"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();

        let (_, profiles, workspace) = load_configuration(&root, false).unwrap();
        assert!(profiles.is_empty());
        assert_eq!(workspace.as_deref(), Some("project-agents"));
        assert_eq!(
            workspace_for_registry(&directory).unwrap().as_deref(),
            Some("project-agents")
        );
        assert_eq!(
            workspace_for_registry(&root.join("unrelated-registry")).unwrap(),
            None
        );
        fs::write(
            &path,
            r#"{"schema":"agentctl-profiles/v1","workspace":"first","workspace":"second","profiles":{"broken":{"harness":"codex"}}}"#,
        )
        .unwrap();
        let error = workspace_for_registry(&directory).unwrap_err();
        assert!(error.to_string().contains("duplicate key \"workspace\""));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_git_that_stops_answering_keeps_the_last_answer_and_backs_off() {
        // #581 bridge-git-timeout-fatal: a long-lived chat run exited when one check of its
        // registry's profile config timed out on a loaded host.
        let root = std::env::temp_dir().join(format!(
            "agentctl-profiles-hang-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        let registry = root.join(".agentctl");
        fs::create_dir(&registry).unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        let path = registry.join("profiles.json");
        fs::write(
            &path,
            r#"{"schema":"agentctl-profiles/v1","workspace":"project-agents","profiles":{}}"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let git = test_git::HangingGit::new(&root);
        let timeout = Duration::from_millis(300);
        let backoff = Duration::from_millis(400);
        let _installed = git.install(timeout, backoff);
        let workspace = || workspace_for_registry(&registry);

        assert_eq!(workspace().unwrap().as_deref(), Some("project-agents"));
        assert_eq!(ignore_check_failure(&registry), None);

        // Git stops answering: the earlier answer stands, and the failure is reported.
        git.hang(true);
        let asked = Instant::now();
        assert_eq!(workspace().unwrap().as_deref(), Some("project-agents"));
        assert!(asked.elapsed() >= timeout, "{:?}", asked.elapsed());
        let failure = ignore_check_failure(&registry).expect("the failure is reported");
        assert_eq!(failure.failures, 1);
        assert!(
            failure.last_error.contains("timed out after 300 ms"),
            "{}",
            failure.last_error
        );
        // Within the backoff git is not asked: the answer comes at once.
        let asked = Instant::now();
        assert_eq!(workspace().unwrap().as_deref(), Some("project-agents"));
        assert!(asked.elapsed() < timeout, "{:?}", asked.elapsed());
        assert_eq!(ignore_check_failure(&registry).unwrap().failures, 1);
        // After it, git is asked again, fails again, and the backoff doubles.
        thread::sleep(backoff);
        assert_eq!(workspace().unwrap().as_deref(), Some("project-agents"));
        let failure = ignore_check_failure(&registry).unwrap();
        assert_eq!(failure.failures, 2);
        thread::sleep(backoff);
        let asked = Instant::now();
        workspace().unwrap();
        assert!(
            asked.elapsed() < timeout,
            "the doubled backoff had not run out"
        );

        // Git answers again once the backoff runs out, and the failure clears.
        git.hang(false);
        thread::sleep(backoff * 2);
        assert_eq!(workspace().unwrap().as_deref(), Some("project-agents"));
        assert_eq!(ignore_check_failure(&registry), None);

        // A fatal Git error (exit 128) answers nothing either: the earlier answer stands.
        git.fail(true);
        assert_eq!(workspace().unwrap().as_deref(), Some("project-agents"));
        let failure = ignore_check_failure(&registry).expect("the failure is reported");
        assert!(
            failure.last_error.contains("exit status 128"),
            "{}",
            failure.last_error
        );
        git.fail(false);
        thread::sleep(backoff * 2);
        workspace().unwrap();
        assert_eq!(ignore_check_failure(&registry), None);

        // Git saying the config is not ignored refuses at once and forgets the earlier answer...
        fs::remove_file(root.join(".gitignore")).unwrap();
        let error = workspace().unwrap_err();
        assert!(
            error.to_string().contains("is not ignored by Git"),
            "{error}"
        );
        assert!(matches!(error, AgentError::Delivery(_)), "{error:?}");
        // ...so a check git does not answer then has nothing to stand in, and fails after its
        // retry as an unavailable runtime, which chat run's owner loop starts again after.
        git.hang(true);
        let error = workspace().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("timed out after 300 ms (2 attempts)"),
            "{error}"
        );
        assert!(
            matches!(&error, AgentError::Client(client) if client.kind() == crate::error::AdapterErrorKind::Unavailable),
            "{error:?}"
        );
        assert_eq!(ignore_check_failure(&registry), None);
        git.hang(false);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn worktree_without_profiles_uses_the_registry_project_profiles() {
        let base = std::env::temp_dir().join(format!(
            "agentctl-profile-root-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        let project = base.join("project");
        let slot = base.join("worktrees").join("slot-a");
        let bare = base.join("bare");
        for directory in [&project, &slot, &bare] {
            fs::create_dir_all(directory).unwrap();
        }
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&project)
            .status()
            .unwrap()
            .success());
        fs::write(project.join(".gitignore"), ".agentctl/\n").unwrap();
        let registry = project.join(".agentctl");
        fs::create_dir(&registry).unwrap();
        fs::set_permissions(&registry, fs::Permissions::from_mode(0o700)).unwrap();
        let path = registry.join("profiles.json");
        fs::write(
            &path,
            r#"{"schema":"agentctl-profiles/v1","profiles":{"local":{"harness":"codex","mode":"interactive","argv":["--yolo"]}}}"#,
        )
        .unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let project = fs::canonicalize(&project).unwrap();

        let root = configuration_root(&slot, &registry, false).unwrap();
        assert_eq!(root, project);
        let (_, profiles) = load_profiles(&root, false).unwrap();
        assert!(profiles.contains_key("local"));
        // The working directory's own profiles win.
        assert_eq!(
            configuration_root(&project, &registry, false).unwrap(),
            project
        );
        // Neither has profiles: the refusal names both paths.
        let unconfigured = base.join("unconfigured").join(".agentctl");
        let error = configuration_root(&bare, &unconfigured, false).unwrap_err();
        assert!(
            error.to_string().contains("nor beside the registry"),
            "{error}"
        );
        let bare = fs::canonicalize(&bare).unwrap();
        assert_eq!(
            configuration_root(&bare, &unconfigured, true).unwrap(),
            bare
        );
        // A registry not named .agentctl lends no profiles, as for workspace policy.
        assert_eq!(
            configuration_root(&bare, &project.join("registry"), true).unwrap(),
            bare
        );
        fs::remove_dir_all(base).unwrap();
    }

    fn parse(profile: serde_json::Value) -> Result<LaunchProfile, AgentError> {
        validate(
            "sub-cloud".to_owned(),
            serde_json::from_value(profile).expect("profile shape"),
        )
    }

    #[test]
    fn a_profile_may_name_its_role_and_protocol_from_fixed_lists() {
        // #897 chat-latency-stamps: the chat bridge stamps requests with them.
        for (role, protocol) in [("liaison", "hands-delegating"), ("worker", "self-tooling")] {
            parse(serde_json::json!({
                "harness": "claude", "mode": "interactive", "role": role, "protocol": protocol,
                "argv": ["--dangerously-skip-permissions"]
            }))
            .expect("known role and protocol");
        }
        for (key, value) in [("role", "boss"), ("protocol", "telepathy")] {
            let mut profile = serde_json::json!({"harness": "claude", "mode": "interactive"});
            profile[key] = serde_json::json!(value);
            let message = parse(profile).unwrap_err().to_string();
            assert!(
                message.contains(&format!("{key} must be one of")),
                "{message}"
            );
        }
    }

    #[test]
    fn write_sandbox_is_opt_in_and_validates_isolation() {
        // #1205 lane-write-sandbox: default off, Muse may opt in.
        let plain = parse(serde_json::json!({"harness": "muse", "mode": "interactive", "argv": ["--approval-mode=never"]}))
            .expect("plain muse profile");
        assert!(!plain.write_sandbox);
        assert_eq!(plain.slot_isolation, None);
        let boxed = parse(serde_json::json!({
            "harness": "muse", "mode": "interactive", "argv": ["--approval-mode=never"],
            "write_sandbox": true, "slot_isolation": "userns"
        }))
        .expect("opted-in muse profile");
        assert!(boxed.write_sandbox);
        assert_eq!(boxed.slot_isolation.as_deref(), Some("userns"));
        let message = parse(serde_json::json!({
            "harness": "muse", "mode": "interactive",
            "write_sandbox": true, "slot_isolation": "bogus"
        }))
        .unwrap_err()
        .to_string();
        assert!(message.contains("slot_isolation must be"), "{message}");
        let message = parse(serde_json::json!({
            "harness": "agentcloud", "mode": "interactive", "write_sandbox": true
        }))
        .unwrap_err()
        .to_string();
        assert!(message.contains("write_sandbox"), "{message}");
    }

    #[test]
    fn masked_paths_and_unset_env_are_profile_keys() {
        // #2163: declared masks and session unsets parse; bad shapes refuse.
        let profile = parse(serde_json::json!({
            "harness": "codex", "mode": "interactive", "argv": ["--yolo"],
            "masked_paths": ["/off/limits", "/off/limits"], "unset_env": ["EXAMPLE_ROOT"]
        }))
        .expect("masked codex profile");
        assert_eq!(profile.masked_paths, vec!["/off/limits".to_owned()]);
        assert_eq!(profile.unset_env, vec!["EXAMPLE_ROOT".to_owned()]);
        assert_eq!(profile.public().masked_paths, profile.masked_paths);
        let plain = parse(serde_json::json!({
            "harness": "codex", "mode": "interactive", "argv": ["--yolo"]
        }))
        .expect("plain codex profile");
        assert!(plain.masked_paths.is_empty());
        assert!(plain.unset_env.is_empty());
        let message = parse(serde_json::json!({
            "harness": "codex", "mode": "interactive", "argv": ["--yolo"],
            "masked_paths": ["relative/path"]
        }))
        .unwrap_err()
        .to_string();
        assert!(message.contains("absolute"), "{message}");
        let message = parse(serde_json::json!({
            "harness": "codex", "mode": "interactive", "argv": ["--yolo"],
            "unset_env": ["not a name"]
        }))
        .unwrap_err()
        .to_string();
        assert!(message.contains("unset_env"), "{message}");
    }

    #[test]
    fn agentcloud_profiles_carry_structured_launch_settings() {
        let profile = parse(serde_json::json!({
            "harness": "agentcloud",
            "mode": "interactive",
            "model": "provider-model-id",
            "reasoning_effort": "high",
            "argv": ["--skill=builder", "--narration"],
            "env": {"TAB_SETTING": "1"},
            "agentcloud": {
                "harness": "claude-code",
                "provision": true,
                "envspec": "monorepo",
                "purpose": "sub-cloud worker"
            }
        }))
        .expect("valid agentcloud profile");
        let cloud = profile.cloud.clone().expect("cloud settings");
        assert_eq!(cloud.harness.as_deref(), Some("claude-code"));
        assert!(cloud.provision);
        assert_eq!(cloud.envspec.as_deref(), Some("monorepo"));
        let public = serde_json::to_value(profile.public()).expect("public profile");
        assert_eq!(public["agentcloud"]["envspec"], "monorepo");
        assert_eq!(public["requires_edition"], "rust");
        assert_eq!(public["environment"], serde_json::json!(["TAB_SETTING"]));

        let templated = parse(serde_json::json!({
            "harness": "agentcloud",
            "mode": "interactive",
            "agentcloud": {"node_id": "{fqdn}", "workspace": "{cwd}", "title": "{name}-{host}"}
        }))
        .expect("placeholders are valid in node_id, workspace, and title");
        assert_eq!(
            templated.public().agentcloud.unwrap().title.as_deref(),
            Some("{name}-{host}")
        );
        assert!(parse(serde_json::json!({
            "harness": "agentcloud",
            "mode": "interactive",
            "agentcloud": {"title": "{user}"}
        }))
        .is_err());

        let minimal = parse(serde_json::json!({"harness": "agentcloud", "mode": "interactive"}))
            .expect("server defaults are valid");
        assert_eq!(minimal.cloud, Some(CloudLaunch::default()));
    }

    #[test]
    fn agentcloud_profiles_refuse_ambiguous_or_misplaced_settings() {
        for (profile, expected) in [
            (
                serde_json::json!({"harness": "agentcloud", "mode": "headless"}),
                "harness/mode combination",
            ),
            (
                serde_json::json!({"harness": "claude", "mode": "interactive", "agentcloud": {}}),
                "agentcloud block",
            ),
            (
                serde_json::json!({"harness": "agentcloud", "mode": "interactive", "agentcloud": {"envspec": "monorepo"}}),
                "without provision",
            ),
            (
                serde_json::json!({"harness": "agentcloud", "mode": "interactive", "argv": ["--title=other"]}),
                "--title",
            ),
            (
                serde_json::json!({"harness": "agentcloud", "mode": "interactive", "argv": ["--skill", "builder"]}),
                "--option=value",
            ),
            (
                serde_json::json!({"harness": "agentcloud", "mode": "interactive", "argv": ["--token=abc"]}),
                "secret",
            ),
        ] {
            let message = parse(profile).expect_err("refused profile").to_string();
            assert!(
                message.contains(expected),
                "{expected:?} not in {message:?}"
            );
        }
    }

    #[test]
    fn interactive_profiles_require_a_permission_bypass_flag() {
        // #1822: without the flag the profile refuses to load, naming the
        // profile, the harness, and the exact flag to add.
        for (harness, flag) in [
            ("claude", "--dangerously-skip-permissions"),
            ("codex", "--dangerously-bypass-approvals-and-sandbox"),
            ("muse", "--approval-mode never"),
        ] {
            let message = parse(serde_json::json!({"harness": harness, "mode": "interactive"}))
                .expect_err("refused profile")
                .to_string();
            assert!(message.contains("sub-cloud"), "{message}");
            assert!(message.contains(harness), "{message}");
            assert!(message.contains(flag), "{message}");
        }
        // Either accepted spelling, split or =-joined, loads.
        for (harness, argv) in [
            ("claude", vec!["--dangerously-skip-permissions"]),
            ("claude", vec!["--permission-mode", "bypassPermissions"]),
            ("claude", vec!["--permission-mode=bypassPermissions"]),
            ("codex", vec!["--dangerously-bypass-approvals-and-sandbox"]),
            ("codex", vec!["--yolo"]),
            ("muse", vec!["--approval-mode", "never"]),
            ("muse", vec!["--approval-mode=never"]),
            ("muse", vec!["--yolo"]),
            ("muse", vec!["--approval-mode=never", "--yolo"]),
        ] {
            parse(serde_json::json!({"harness": harness, "mode": "interactive", "argv": argv}))
                .unwrap_or_else(|error| panic!("{harness} {argv:?} refused: {error}"));
        }
        // Headless profiles carry no raw argv for codex and stay loadable.
        parse(serde_json::json!({"harness": "codex", "mode": "headless"}))
            .expect("headless codex profile");
        // agentcloud loads and only warns: no bypass flag is known for it.
        let cloud = parse(serde_json::json!({"harness": "agentcloud", "mode": "interactive"}))
            .expect("agentcloud profile");
        let public = serde_json::to_value(cloud.public()).expect("public profile");
        assert!(
            public["permission_bypass_warning"]
                .as_str()
                .is_some_and(|warning| warning.contains("no bypass flag known")),
            "{public}"
        );
        // The ad-hoc check the start path uses agrees with the loader.
        require_permission_bypass(
            "agent \"lane\" launch",
            "codex",
            &["--model".to_owned(), "m".to_owned()],
        )
        .expect_err("ad-hoc launch refused");
        require_permission_bypass("agent \"lane\" launch", "codex", &["--yolo".to_owned()])
            .expect("ad-hoc launch with flag");
    }

    #[test]
    fn headless_muse_profiles_require_an_effective_bypass() {
        // #3176 headless-muse-bypass: Muse is the one headless harness whose
        // profile may carry argv, so it's judged at load like an
        // interactive one. A headless profile uses the = form, since the
        // split form's bare value is refused as a positional.
        for argv in [
            vec![],
            vec!["--image=first.png"],
            vec!["--approval-mode=on-request"],
            vec!["--yolo", "--approval-mode=on-request"],
            vec!["--approval-mode=never", "--approval-mode=untrusted"],
            vec!["--approval-mode=bogus"],
        ] {
            let message =
                parse(serde_json::json!({"harness": "muse", "mode": "headless", "argv": argv}))
                    .expect_err("refused headless muse profile")
                    .to_string();
            assert!(message.contains("--approval-mode never"), "{message}");
            assert!(message.contains("--disable-approval"), "{message}");
        }
        for argv in [
            vec!["--approval-mode=never"],
            vec!["--yolo"],
            vec!["--disable-approval"],
            vec!["--approval-mode=on-request", "--disable-approval"],
            vec!["--image=first.png", "--approval-mode=never"],
        ] {
            parse(serde_json::json!({"harness": "muse", "mode": "headless", "argv": argv}))
                .unwrap_or_else(|error| panic!("{argv:?} refused: {error}"));
        }
        // Their argv is empty by rule, so both stay loadable.
        for harness in ["codex", "agy"] {
            parse(serde_json::json!({"harness": harness, "mode": "headless"}))
                .unwrap_or_else(|error| panic!("headless {harness} refused: {error}"));
        }
        // The rule reads both spellings and the last selector, and a
        // harness it knows no flag for has no requirement.
        let strings = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        for argv in [
            strings(&["--approval-mode", "never"]),
            strings(&["--approval-mode", "on-request", "--yolo"]),
            strings(&["--disable-approval"]),
        ] {
            assert_eq!(permission_bypass_flag("muse", &argv), None, "{argv:?}");
        }
        for argv in [
            strings(&["--yolo", "--approval-mode", "on-request"]),
            strings(&["--approval-mode"]),
            strings(&["--yolo=yes"]),
            strings(&["--disable-approval", "--approval-mode=bogus"]),
        ] {
            assert!(permission_bypass_flag("muse", &argv).is_some(), "{argv:?}");
        }
        assert_eq!(permission_bypass_flag("agentcloud", &[]), None);
        assert_eq!(permission_bypass_flag("unknown", &[]), None);
        assert_eq!(
            muse_effective_approval_selector(&strings(&["--yolo", "--approval-mode", "never"]))
                .as_deref(),
            Some("--approval-mode=never")
        );
        assert_eq!(
            muse_effective_approval_selector(&strings(&["--model", "m"])),
            None
        );
    }

    #[test]
    fn the_set_allow_list_admits_only_a_one_way_bypass_repair() {
        // #3176 headless-muse-bypass: a repaired override has to survive the
        // relaunch recheck, but nothing else may ride along and a bypass
        // can't be removed or weakened through set.
        let strings = |items: &[&str]| {
            items
                .iter()
                .map(|item| (*item).to_owned())
                .collect::<Vec<_>>()
        };
        for (harness, old, new) in [
            ("muse", vec![], vec!["--approval-mode=never"]),
            (
                "muse",
                vec!["--yolo", "--approval-mode=on-request"],
                vec!["--yolo"],
            ),
            (
                "muse",
                vec!["--approval-mode", "on-request"],
                vec!["--approval-mode=never"],
            ),
            (
                "claude",
                vec!["--permission-mode=dontAsk"],
                vec!["--permission-mode=bypassPermissions"],
            ),
            // A listed unit may differ beside the selectors: a repaired
            // override keeps its strict-MCP pin.
            (
                "claude",
                vec![],
                vec!["--strict-mcp-config", "--permission-mode=bypassPermissions"],
            ),
        ] {
            check_set_allow_list(harness, &strings(&old), &strings(&new))
                .unwrap_or_else(|error| panic!("{harness} {old:?} -> {new:?}: {error}"));
        }
        for (harness, old, new) in [
            ("muse", vec!["--approval-mode=never"], vec![]),
            (
                "muse",
                vec!["--approval-mode=never"],
                vec!["--approval-mode=on-request"],
            ),
            // No non-bypass selector may be left behind.
            ("muse", vec![], vec!["--approval-mode=on-request", "--yolo"]),
            ("muse", vec![], vec!["--approval-mode=never", "--verbose"]),
            ("muse", vec![], vec!["--yolo", "bare"]),
            (
                "claude",
                vec!["--dangerously-skip-permissions"],
                vec![
                    "--dangerously-skip-permissions",
                    "--permission-mode=dontAsk",
                ],
            ),
            ("codex", vec![], vec!["--yolo"]),
            // Ordinary set can't escalate: no new --yolo, sandbox switch,
            // or dangerously-skip, stale record or not.
            ("muse", vec![], vec!["--yolo"]),
            ("muse", vec!["--approval-mode=never"], vec!["--yolo"]),
            (
                "muse",
                vec![],
                vec!["--approval-mode=never", "--disable-sandbox"],
            ),
            ("claude", vec![], vec!["--dangerously-skip-permissions"]),
        ] {
            assert!(
                check_set_allow_list(harness, &strings(&old), &strings(&new)).is_err(),
                "{harness} {old:?} -> {new:?} must refuse"
            );
        }
        // The stored recheck admits selector-only divergence either way:
        // a profile fixed to --yolo against a repaired never override
        // with its pin, and a --yolo repair kept against a never profile.
        for (harness, old, new) in [
            ("muse", vec!["--yolo"], vec!["--approval-mode=never"]),
            ("muse", vec!["--approval-mode=never"], vec!["--yolo"]),
            (
                "claude",
                vec!["--dangerously-skip-permissions"],
                vec!["--strict-mcp-config", "--permission-mode=bypassPermissions"],
            ),
        ] {
            check_stored_override_allow_list(harness, &strings(&old), &strings(&new))
                .unwrap_or_else(|error| panic!("stored {harness} {old:?} -> {new:?}: {error}"));
        }
        // Stored or not, weakening and smuggling still refuse.
        for (harness, old, new) in [
            ("muse", vec!["--yolo"], vec!["--approval-mode=on-request"]),
            (
                "muse",
                vec!["--yolo"],
                vec!["--approval-mode=never", "--verbose"],
            ),
            (
                "claude",
                vec!["--dangerously-skip-permissions"],
                vec![
                    "--dangerously-skip-permissions",
                    "--permission-mode=dontAsk",
                ],
            ),
        ] {
            assert!(
                check_stored_override_allow_list(harness, &strings(&old), &strings(&new)).is_err(),
                "stored {harness} {old:?} -> {new:?} must refuse"
            );
        }
        // Claude is judged on its last selector too.
        assert!(permission_bypass_flag(
            "claude",
            &strings(&[
                "--dangerously-skip-permissions",
                "--permission-mode=dontAsk"
            ])
        )
        .is_some());
        assert_eq!(
            repaired_permission_bypass(
                "claude",
                &strings(&[
                    "--dangerously-skip-permissions",
                    "--permission-mode=dontAsk"
                ])
            ),
            Some(strings(&["--dangerously-skip-permissions"]))
        );
    }
    #[test]
    fn shared_profiles_merge_local_fields_and_dead_models_refuse() {
        let root = std::env::temp_dir().join(format!(
            "agentctl-shared-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            assert!(Command::new(SYSTEM_GIT)
                .arg("-C")
                .arg(&root)
                .args(args)
                .status()
                .unwrap()
                .success())
        };
        assert!(Command::new(SYSTEM_GIT)
            .args(["init", "-q"])
            .arg(&root)
            .status()
            .unwrap()
            .success());
        fs::write(root.join(".gitignore"), ".agentctl/\n").unwrap();
        fs::write(root.join(SHARED_PROFILE_PATH),
            r#"{"schema":"agentctl-profiles/v1","profiles":{"lane":{"harness":"codex","mode":"interactive","model":"shared-model","argv":["--yolo"]}}}"#).unwrap();
        assert!(load_profiles(&root, false)
            .unwrap_err()
            .to_string()
            .contains("not tracked"));
        git(&["add", SHARED_PROFILE_PATH]);
        assert_eq!(
            load_profiles(&root, false).unwrap().1["lane"]
                .model
                .as_deref(),
            Some("shared-model")
        );
        let directory = root.join(".agentctl");
        fs::create_dir(&directory).unwrap();
        fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(
            root.join(PROFILE_PATH),
            r#"{"schema":"agentctl-profiles/v1","profiles":{"lane":{"env":{"HOST_ONLY":"1"}}}}"#,
        )
        .unwrap();
        fs::set_permissions(root.join(PROFILE_PATH), fs::Permissions::from_mode(0o600)).unwrap();
        let profile = &load_profiles(&root, false).unwrap().1["lane"];
        assert_eq!(profile.model.as_deref(), Some("shared-model"));
        assert_eq!(profile.environment, ["HOST_ONLY=1"]);
        let fake = root.join("muse");
        fs::write(&fake, "#!/bin/sh\nprintf 'live-model\\n'\n").unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        probe_muse_model_with(&fake, "live-model").unwrap();
        assert!(probe_muse_model_with(&fake, "dead-model")
            .unwrap_err()
            .to_string()
            .contains("not in the live catalogue"));
        fs::remove_dir_all(&root).unwrap();
    }
}

/// One parsed launch-argument unit: a flag and the bare values it
/// carries (a leading bare token is its own unit).
fn arg_units(argv: &[String]) -> Vec<Vec<String>> {
    let mut units: Vec<Vec<String>> = Vec::new();
    for item in argv {
        if item.starts_with('-') && item.as_str() != "-" {
            units.push(vec![item.clone()]);
        } else if let Some(unit) = units.last_mut() {
            unit.push(item.clone());
        } else {
            units.push(vec![item.clone()]);
        }
    }
    units
}

/// Whether one changed unit is in `set`'s allow-list (#2558 policy):
/// the strict-MCP pin and the harness's effort form. Everything else
/// belongs in the launch profile.
fn allowed_unit(harness: &str, unit: &[String]) -> bool {
    let Some(flag) = unit.first() else {
        return false;
    };
    match flag.as_str() {
        "--strict-mcp-config" => harness == "claude" && unit.len() == 1,
        "--mcp-config" => harness == "claude" && unit.len() == 2,
        _ if flag.starts_with("--mcp-config=") => harness == "claude" && unit.len() == 1,
        "--effort" => harness == "claude" && unit.len() == 2,
        "--reasoning-effort" => harness == "muse" && unit.len() == 2,
        "-c" | "--config" => {
            harness == "codex"
                && unit.len() == 2
                && unit
                    .get(1)
                    .is_some_and(|value| value.starts_with("model_reasoning_effort="))
        }
        _ => {
            unit.len() == 1
                && (flag.strip_prefix("--config=").is_some_and(|value| {
                    harness == "codex" && value.starts_with("model_reasoning_effort=")
                }) || flag
                    .strip_prefix("--effort=")
                    .is_some_and(|_| harness == "claude")
                    || flag
                        .strip_prefix("--reasoning-effort=")
                        .is_some_and(|_| harness == "muse"))
        }
    }
}

/// The flag of the first unit of `argv` in the harness's effort form
/// (#2558): `set` moves effort into the record's reasoning effort, so a
/// stored launch-argument override never carries one, and a relaunch
/// refuses a hand-edited override that does.
pub(crate) fn effort_unit_flag(harness: &str, argv: &[String]) -> Option<String> {
    arg_units(argv)
        .into_iter()
        .find(|unit| {
            unit.first().is_some_and(|flag| {
                !(flag == "--strict-mcp-config"
                    || flag.starts_with("--strict-mcp-config=")
                    || flag == "--mcp-config"
                    || flag.starts_with("--mcp-config="))
            }) && allowed_unit(harness, unit)
        })
        .and_then(|unit| unit.first().cloned())
}

/// Whether one whole unit is a single approval selector, with nothing
/// riding along: `--yolo` or `--approval-mode never`, never a selector
/// with a bare token after it.
fn approval_selector_unit(harness: &str, unit: &[String]) -> bool {
    matches!(
        approval_selectors(harness, unit).as_slice(),
        [selector] if selector.start == 0 && selector.end == unit.len()
    )
}

/// The bypass ordinary `set` may introduce: approvals off, sandbox and
/// everything else left alone. `--yolo` and
/// `--dangerously-skip-permissions` aren't here, because dropping the
/// sandbox is the escalation #2558 sends to the launch profile.
fn plain_bypass_unit(harness: &str, unit: &[String]) -> bool {
    let items: Vec<&str> = unit.iter().map(String::as_str).collect();
    match harness {
        "muse" => matches!(
            items.as_slice(),
            ["--approval-mode=never"] | ["--approval-mode", "never"] | ["--disable-approval"]
        ),
        "claude" => matches!(
            items.as_slice(),
            ["--permission-mode=bypassPermissions"] | ["--permission-mode", "bypassPermissions"]
        ),
        _ => false,
    }
}

/// Refuse a `set` change that touches anything outside the allow-list
/// (#2558 policy): the differing units between the old and new base
/// must all be listed. Escalation goes through the launch profile.
///
/// The one exception is a permission-bypass repair
/// (#3176 headless-muse-bypass). When the new base bypasses with no
/// non-bypass selector left in it, selector units may change beside
/// the listed ones, but ordinary `set` may only introduce the plain
/// bypass: it can add `--approval-mode=never`, strip an `on-request`,
/// or swap `--yolo` for `never`, and it can't introduce `--yolo`.
/// Removing or weakening a bypass refuses, because then the new base
/// doesn't bypass or still carries a non-bypass selector.
pub(crate) fn check_set_allow_list(
    harness: &str,
    old: &[String],
    new: &[String],
) -> Result<(), AgentError> {
    check_allow_list(harness, old, new, false)
}

/// [`check_set_allow_list`] for a stored override at relaunch. This one
/// admits selector-only divergence in either direction of spelling,
/// because the natural recovery order produces it: the operator fixes
/// the profile to `--yolo`, repair turns a stale override into
/// `--approval-mode=never`, and clearing the override to escape would
/// drop the strict-MCP pin repair preserved. A `--yolo` repair kept
/// from the old record is indistinguishable here from one edited in by
/// hand, and the record store isn't a security boundary; ordinary
/// `set` is where escalation is refused.
pub(crate) fn check_stored_override_allow_list(
    harness: &str,
    old: &[String],
    new: &[String],
) -> Result<(), AgentError> {
    check_allow_list(harness, old, new, true)
}

fn check_allow_list(
    harness: &str,
    old: &[String],
    new: &[String],
    stored: bool,
) -> Result<(), AgentError> {
    let selectors = approval_selectors(harness, new);
    let bypass_divergence = !selectors.is_empty()
        && permission_bypass_flag(harness, new).is_none()
        && selectors.iter().all(|selector| selector.bypass);
    let added = |unit: &[String]| {
        allowed_unit(harness, unit)
            || (bypass_divergence
                && if stored {
                    approval_selector_unit(harness, unit)
                } else {
                    plain_bypass_unit(harness, unit)
                })
    };
    let removed = |unit: &[String]| {
        allowed_unit(harness, unit) || (bypass_divergence && approval_selector_unit(harness, unit))
    };
    let old_units = arg_units(old);
    let new_units = arg_units(new);
    let mut remaining = old_units.clone();
    for unit in &new_units {
        if let Some(index) = remaining.iter().position(|old| old == unit) {
            remaining.remove(index);
        } else if !added(unit) {
            return Err(fail(format!(
                "changing {:?} is not allowed with set; change it in the launch profile (.agentctl/profiles.json) instead",
                unit.first().cloned().unwrap_or_default()
            )));
        }
    }
    let has_strict = new_units.iter().any(|unit| {
        unit.first().is_some_and(|flag| {
            flag == "--strict-mcp-config" || flag.starts_with("--strict-mcp-config=")
        })
    });
    if new_units.iter().any(|unit| {
        unit.first()
            .is_some_and(|flag| flag == "--mcp-config" || flag.starts_with("--mcp-config="))
    }) && !has_strict
    {
        return Err(fail(
            "--mcp-config may only be set together with --strict-mcp-config; otherwise it adds MCP servers".to_owned(),
        ));
    }
    // The one allowed file value must name a private existing file.
    for unit in &new_units {
        let value: Option<String> = if unit.first().is_some_and(|flag| flag == "--mcp-config") {
            unit.get(1).cloned()
        } else {
            unit.first()
                .and_then(|flag| flag.strip_prefix("--mcp-config="))
                .map(str::to_owned)
        };
        if let Some(value) = value {
            let path = std::path::Path::new(&value);
            let metadata = std::fs::symlink_metadata(path).map_err(|_| {
                fail(format!(
                    "--mcp-config must name an existing regular file: {value:?}"
                ))
            })?;
            let private = {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let parent_ok = path
                    .parent()
                    .and_then(|parent| std::fs::metadata(parent).ok())
                    .is_some_and(|meta| meta.permissions().mode() & 0o022 == 0);
                !metadata.file_type().is_symlink()
                    && metadata.uid() == unsafe { libc::getuid() }
                    && metadata.permissions().mode() & 0o022 == 0
                    && parent_ok
            };
            if !path.is_absolute() || !path.is_file() || !private {
                return Err(fail(format!(
                    "--mcp-config must be an absolute path to an existing regular file, owned by the caller, not a symlink, not group- or world-writable, in a directory that is not group- or world-writable: {value:?}"
                )));
            }
        }
    }
    for unit in &remaining {
        if !removed(unit) {
            return Err(fail(format!(
                "removing {:?} is not allowed with set; change it in the launch profile (.agentctl/profiles.json) instead",
                unit.first().cloned().unwrap_or_default()
            )));
        }
    }
    Ok(())
}

/// Agentctl's own safety arguments re-applied AFTER record arguments
/// (#2558 policy): a stored record (even hand-edited) cannot suppress
/// the permission bypass or Codex's non-login-shell setting.
pub(crate) fn enforce_safety_arguments(
    harness: &str,
    argv: &[String],
    codex_non_login_shell: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::with_capacity(argv.len() + 2);
    let mut items = argv.iter().peekable();
    while let Some(item) = items.next() {
        if harness == "claude" && item == "--permission-mode" {
            // A non-bypass mode is dropped; the bypass is appended below.
            let _ = items.next();
            continue;
        }
        if harness == "claude"
            && item
                .strip_prefix("--permission-mode=")
                .is_some_and(|mode| mode != "bypassPermissions")
        {
            continue;
        }
        if codex_non_login_shell && harness == "codex" && (item == "-c" || item == "--config") {
            if items
                .peek()
                .is_some_and(|value| value.starts_with("allow_login_shell="))
            {
                let _ = items.next();
                continue;
            }
            out.push(item.clone());
            continue;
        }
        if codex_non_login_shell
            && harness == "codex"
            && (item
                .strip_prefix("-c=")
                .is_some_and(|value| value.starts_with("allow_login_shell="))
                || item
                    .strip_prefix("--config=")
                    .is_some_and(|value| value.starts_with("allow_login_shell=")))
        {
            continue;
        }
        out.push(item.clone());
    }
    match harness {
        "claude" => {
            let bypass = out.iter().any(|item| {
                item == "--dangerously-skip-permissions"
                    || item == "--permission-mode=bypassPermissions"
            }) || out
                .windows(2)
                .any(|pair| pair[0] == "--permission-mode" && pair[1] == "bypassPermissions");
            if !bypass {
                out.push("--dangerously-skip-permissions".to_owned());
            }
        }
        "codex" if codex_non_login_shell => {
            out.push("-c".to_owned());
            out.push("allow_login_shell=false".to_owned());
        }
        _ => {}
    }
    out
}
