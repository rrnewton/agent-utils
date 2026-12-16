//! `#3136 chat-skill-link-check`: a team a chat bridge serves links
//! the `agentctl-chat` skill where its agents look for skills.
//!
//! The bridge types chat requests into the coordinator's pane, and
//! the skill is what teaches that agent how to answer them. Setup
//! links the suite skills once, when the bridge may still be
//! deferred, so a team that connects chat later can run for weeks
//! with no agent able to load the skill at all. Nothing about the
//! bridge fails in that state, which is why the check belongs in
//! `doctor` rather than in delivery.
//!
//! A user-level link counts too, because some teams install the
//! skill once per harness for the account rather than once per
//! harness root. The check reads the team root — the parent of a
//! registry named `.agentctl`, the layout setup writes — beside
//! those user directories, and only when
//! discovery proves a bridge serves that registry. A registry that
//! isn't a team's, and a team nobody bridges to, owe no skill. A
//! bridge discovery cannot see (its state isn't under `bridges/` and
//! the per-user index is off, or its first run hasn't registered it
//! yet) isn't proved either, so this check doesn't claim to cover
//! it; setup links the skill when it configures the bridge, before
//! that first run.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// Where setup links the chat skill, relative to the team root,
/// with the harnesses whose user-level link can stand in for each
/// path. Both paths matter: harnesses don't all read the same
/// directory, and setup usually makes the second a link to the
/// first's parent, but a team that keeps two real directories is
/// just as correct when each holds its own link. The agents path is
/// the one Codex and Muse share, so the shared user directory or
/// either harness's own covers it; a team that runs only one of
/// them shouldn't owe the other's.
const SKILL_PATHS: [(&str, &[&str]); 2] = [
    (".agents/skills/agentctl-chat", &["agents", "codex", "muse"]),
    (".claude/skills/agentctl-chat", &["claude"]),
];

const REMEDY: &str = "link .agents/skills/agentctl-chat to the agent-utils \
checkout's skills/agentctl-chat and point .claude/skills at ../.agents/skills \
(or link .claude/skills/agentctl-chat to the same skill), or link the \
skill at user level for the harnesses this team runs, then rerun \
agentctl doctor";

/// The team root beside `registry`, when the registry has the name
/// setup gives a team's. An explicitly named registry elsewhere
/// doesn't claim a harness around it, so nothing here can say where
/// its agents look for skills.
pub(super) fn team_root(registry: &Path) -> Option<PathBuf> {
    (registry.file_name()? == ".agentctl")
        .then(|| registry.parent().map(Path::to_path_buf))
        .flatten()
}

/// Whether `SKILL.md` at `path` names the chat skill in its
/// frontmatter. `None` when the file can't be inspected at all, so
/// an unreadable skill isn't reported as the wrong one. Only a
/// regular file is opened, and only its head is read, because a
/// doctor run shouldn't hang on a pipe or swallow a huge file to
/// learn a name the first lines carry.
fn names_the_chat_skill(path: &Path) -> Option<bool> {
    let metadata = match fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    if !metadata.is_file() {
        return Some(false);
    }
    let mut head = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(65_536)
        .read_to_end(&mut head)
        .ok()?;
    let text = String::from_utf8_lossy(&head);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Some(false);
    }
    for line in lines {
        if line.trim_end() == "---" {
            break;
        }
        if let Some(value) = line.strip_prefix("name:") {
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix('"'))
                .or_else(|| {
                    value
                        .strip_prefix('\'')
                        .and_then(|rest| rest.strip_suffix('\''))
                })
                .unwrap_or(value);
            return Some(value == "agentctl-chat");
        }
    }
    Some(false)
}

/// What is wrong with one skill path, as a closed code beside the
/// sentence doctor prints. The link itself is part of the contract:
/// a copy reads correctly on the day it's made and goes stale at
/// the next update to the skill, which is the same silent drift the
/// check exists to catch.
fn problem(path: &Path) -> Option<(&'static str, &'static str)> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Some((
                "missing",
                "does not exist, so an agent started in the team root cannot \
                 load the agentctl-chat skill",
            ));
        }
        Err(_) => return Some(("unreadable", "cannot be inspected")),
    };
    if !metadata.file_type().is_symlink() {
        return Some((
            "not-a-link",
            "is not a link, and a copy goes stale when agent-utils updates",
        ));
    }
    let Ok(resolved) = fs::canonicalize(path) else {
        return Some(("broken-link", "is a link that does not resolve"));
    };
    if !resolved.is_dir() {
        return Some((
            "not-the-chat-skill",
            "does not resolve to a directory whose SKILL.md names agentctl-chat",
        ));
    }
    match names_the_chat_skill(&resolved.join("SKILL.md")) {
        Some(true) => None,
        Some(false) => Some((
            "not-the-chat-skill",
            "does not resolve to a directory whose SKILL.md names agentctl-chat",
        )),
        None => Some(("unreadable", "cannot be inspected")),
    }
}

/// One `chat-skill-link` finding per skill path a team under `root`
/// can't load the chat skill through, with `user` holding each
/// harness's user-level skill directory. A valid user-level link
/// covers a team path that doesn't exist, because that's how some
/// teams install the skill, but it doesn't excuse a team path
/// that's present and wrong: a copy or a broken link in the harness
/// can shadow the user one, and the operator should remove or
/// repair it rather than hear that everything is clean. When the
/// only attempt at a path is a bad user link, the row names that
/// link, since telling the operator the skill is missing would send
/// them looking in the wrong place.
pub(super) fn findings(root: &Path, user: &[(&str, PathBuf)]) -> Vec<Value> {
    let mut rows = Vec::new();
    for (relative, harnesses) in SKILL_PATHS {
        let Some((mut code, mut sentence)) = problem(&root.join(relative)) else {
            continue;
        };
        let mut detail = format!("a chat bridge serves this registry, but {relative} {sentence}");
        if code == "missing" {
            let attempts: Vec<(PathBuf, Option<(&str, &str)>)> = harnesses
                .iter()
                .filter_map(|harness| {
                    user.iter()
                        .find(|(name, _)| name == harness)
                        .map(|(_, directory)| {
                            let path = directory.join("agentctl-chat");
                            let found = problem(&path);
                            (path, found)
                        })
                })
                .collect();
            if attempts.iter().any(|(_, found)| found.is_none()) {
                continue;
            }
            match attempts
                .into_iter()
                .find(|(_, found)| found.is_some_and(|(code, _)| code != "missing"))
            {
                Some((path, Some((found_code, found_sentence)))) => {
                    code = found_code;
                    sentence = found_sentence;
                    detail = format!(
                        "a chat bridge serves this registry, but {relative} does \
                         not exist and the user-level {} {sentence}",
                        path.display()
                    );
                }
                _ => {
                    detail = format!(
                        "a chat bridge serves this registry, but {relative} does \
                         not exist and no user-level link covers it, so an agent \
                         started in the team root cannot load the agentctl-chat skill"
                    );
                }
            }
        }
        rows.push(json!({
            "finding": "chat-skill-link",
            "path": relative,
            "problem": code,
            "detail": detail,
            "remedy": REMEDY,
        }));
    }
    rows
}
