//! Pi's session JSONL.
//!
//! Pi 1.10.0 stores a session at
//! `~/.pi/agent/sessions/--<path>--/<timestamp>_<session-id>.jsonl`,
//! grouped by the working directory the session was created in. A
//! session id is only unique inside one directory (`--session-id`
//! reuses the current directory's session), so a lookup prefers the
//! agent's own directory and refuses to guess between several others.
//! Rows are a tree of entries; a `message` entry carries a user,
//! assistant or tool-result message whose content is a string or a
//! list of typed blocks, with the message timestamp in milliseconds.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{Decoder, Event, Hints, Located, Transcript, Via};

/// Pi.
pub struct Pi;

/// The [`Transcript`] of Pi.
pub static PI: Pi = Pi;

/// The directory name Pi gives the sessions of working directory
/// `cwd`: the path without its leading separator, with `/`, `\` and
/// `:` replaced by `-`, wrapped in `--`.
#[must_use]
pub fn session_directory_name(cwd: &Path) -> String {
    let text = cwd.to_string_lossy();
    let trimmed = text.trim_start_matches(['/', '\\']);
    format!("--{}--", trimmed.replace(['/', '\\', ':'], "-"))
}

fn matching(directory: &Path, suffix: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(directory)
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| {
                    path.is_file()
                        && path
                            .file_name()
                            .is_some_and(|name| name.to_string_lossy().ends_with(suffix))
                })
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

/// The session file for `id` under Pi's `sessions` directory. The
/// agent's own working-directory group wins; a flat file (a custom
/// `--session-dir`) and a single file in any other group also count.
/// Several candidates with nothing to choose between them return
/// `None`, because reading another directory's session would prove
/// deliveries that never happened.
#[must_use]
pub fn find_session(sessions: &Path, cwd: Option<&Path>, id: &str) -> Option<PathBuf> {
    if id.is_empty() || id.contains(['/', '\0']) {
        return None;
    }
    let suffix = format!("_{id}.jsonl");
    if let Some(cwd) = cwd {
        let own = matching(&sessions.join(session_directory_name(cwd)), &suffix);
        if let [only] = own.as_slice() {
            return Some(only.clone());
        }
        if !own.is_empty() {
            return None;
        }
    }
    let mut found = matching(sessions, &suffix);
    if let Ok(entries) = std::fs::read_dir(sessions) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                found.extend(matching(&path, &suffix));
            }
        }
    }
    match found.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// The sessions directory a Pi process uses: `PI_CODING_AGENT_SESSION_DIR`,
/// else `sessions` under `PI_CODING_AGENT_DIR`, else under `home/.pi/agent`.
/// `environment` reads one variable the way the launched process sees it.
#[must_use]
pub fn sessions_directory(
    home: Option<&Path>,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if let Some(dir) = environment("PI_CODING_AGENT_SESSION_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = environment("PI_CODING_AGENT_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("sessions"));
    }
    home.map(|home| home.join(".pi/agent/sessions"))
}

/// The text of one Pi message `content` value: the string itself, or
/// its `text` blocks joined by newlines. Thinking and tool calls are
/// not reply text.
#[must_use]
pub fn message_text(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.to_owned();
    }
    content
        .as_array()
        .into_iter()
        .flatten()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Whether an assistant message's `stopReason` ends the turn. A
/// `toolUse` message continues into its tool results, so it is
/// progress, not an ending.
#[must_use]
pub fn turn_ended(stop_reason: Option<&str>) -> bool {
    matches!(stop_reason, Some("stop" | "length" | "error" | "aborted"))
}

/// Pi's spelling of a caller's reasoning effort. Pi's levels are
/// `off, minimal, low, medium, high, xhigh, max`; passing a caller's
/// `none` through would silently become `minimal` (checked live
/// against RPC `set_thinking_level`), so the name is translated.
#[must_use]
pub fn thinking_level(effort: &str) -> &str {
    if effort == "none" {
        "off"
    } else {
        effort
    }
}

impl Transcript for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn locate(&self, hints: &Hints) -> Option<Located> {
        let id = hints.session_id()?;
        let suffix = format!("_{id}.jsonl");
        let held: Vec<PathBuf> = hints
            .open_files()
            .into_iter()
            .filter(|path| {
                path.file_name()
                    .is_some_and(|name| name.to_string_lossy().ends_with(&suffix))
            })
            .collect();
        if let [only] = held.as_slice() {
            return Some(Located {
                path: only.clone(),
                evidence: "the process holds its Pi session".into(),
            });
        }
        if !held.is_empty() {
            return None;
        }
        let home = hints.home_dir();
        let sessions = sessions_directory(home.as_deref(), &|name| hints.environment(name))?;
        let path = find_session(&sessions, hints.cwd.as_deref(), id)?;
        Some(Located {
            path,
            evidence: "the session id given, in Pi's sessions directory".into(),
        })
    }

    fn decoder(&self) -> Box<dyn Decoder> {
        Box::new(PiDecoder)
    }
}

struct PiDecoder;

impl Decoder for PiDecoder {
    fn feed(&mut self, line: &[u8], out: &mut Vec<Event>) {
        let Ok(value) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if value["type"] != "message" {
            return;
        }
        let message = &value["message"];
        let at = message["timestamp"].as_f64().map(|ms| ms / 1000.0);
        let text = message_text(&message["content"]);
        match message["role"].as_str() {
            Some("user") if !text.is_empty() => out.push(Event::Prompt {
                at,
                text,
                via: Via::Typed,
            }),
            Some("assistant") => {
                if !text.is_empty() {
                    out.push(Event::Text { at, text });
                }
                for block in message["content"].as_array().into_iter().flatten() {
                    if block["type"] == "toolCall" {
                        out.push(Event::ToolCall {
                            at,
                            id: block["id"].as_str().unwrap_or_default().into(),
                            name: block["name"].as_str().unwrap_or_default().into(),
                        });
                    }
                }
                if turn_ended(message["stopReason"].as_str()) {
                    out.push(Event::TurnEnd { at });
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_rows_decode_in_both_content_forms() {
        // The array form is a disposable live session's rows; the
        // string form is what Pi's session-format reference shows for
        // a plain user message, so a receipt must see both.
        let rows = br#"{"type":"session","version":3,"id":"s1","cwd":"/work"}
{"type":"message","message":{"role":"user","content":"say \"hi\"\nnow","timestamp":1797445681708}}
{"type":"message","message":{"role":"assistant","content":[{"type":"thinking","thinking":"x"},{"type":"toolCall","id":"c1","name":"bash","arguments":{}}],"stopReason":"toolUse","timestamp":1797445681710}}
{"type":"message","message":{"role":"toolResult","toolCallId":"c1","content":[{"type":"text","text":"output"}],"timestamp":1797445681712}}
{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"PI-PROBE-OK"}],"stopReason":"stop","timestamp":1797445681718}}"#;
        let events = crate::decode_all(&PI, rows);
        assert!(matches!(&events[0], Event::Prompt { text, .. } if text == "say \"hi\"\nnow"));
        assert!(
            matches!(&events[1], Event::ToolCall { id, name, .. } if id == "c1" && name == "bash")
        );
        assert!(matches!(&events[2], Event::Text { text, .. } if text == "PI-PROBE-OK"));
        assert!(matches!(events[3], Event::TurnEnd { .. }));
        assert_eq!(
            events.len(),
            4,
            "toolUse and tool results do not end a turn: {events:?}"
        );
        for reason in ["stop", "length", "error", "aborted"] {
            assert!(turn_ended(Some(reason)), "{reason}");
        }
        for reason in ["toolUse", "pending", "deferred"] {
            assert!(!turn_ended(Some(reason)), "{reason}");
        }
    }

    #[test]
    fn a_session_is_found_in_its_own_directory_and_ambiguity_refuses() {
        let root = std::env::temp_dir().join(format!(
            "pi-sessions-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let sessions = root.join("sessions");
        let own = sessions.join(session_directory_name(Path::new("/work/project")));
        let other = sessions.join(session_directory_name(Path::new("/elsewhere")));
        assert_eq!(
            session_directory_name(Path::new("/work/project")),
            "--work-project--"
        );
        for dir in [&own, &other] {
            std::fs::create_dir_all(dir).unwrap();
            std::fs::write(dir.join("2026-12-16T00-00-00_s1.jsonl"), "{}\n").unwrap();
        }
        // The same id in two directory groups: only the agent's own
        // group may answer, and without a cwd nothing may.
        assert_eq!(
            find_session(&sessions, Some(Path::new("/work/project")), "s1"),
            Some(own.join("2026-12-16T00-00-00_s1.jsonl"))
        );
        assert_eq!(find_session(&sessions, None, "s1"), None);
        // A flat custom session directory still works.
        std::fs::write(sessions.join("2026-12-16T00-00-00_s2.jsonl"), "{}\n").unwrap();
        assert!(find_session(&sessions, Some(Path::new("/work/project")), "s2").is_some());
        assert_eq!(find_session(&sessions, None, "../s1"), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn none_is_off_and_the_environment_moves_the_sessions() {
        assert_eq!(thinking_level("none"), "off");
        assert_eq!(thinking_level("xhigh"), "xhigh");
        let env = |name: &str| match name {
            "PI_CODING_AGENT_DIR" => Some("/cfg".to_owned()),
            _ => None,
        };
        assert_eq!(
            sessions_directory(Some(Path::new("/home/x")), &env),
            Some(PathBuf::from("/cfg/sessions"))
        );
        assert_eq!(
            sessions_directory(Some(Path::new("/home/x")), &|_| None),
            Some(PathBuf::from("/home/x/.pi/agent/sessions"))
        );
    }
}
