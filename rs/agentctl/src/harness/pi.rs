//! Pi (`pi`), a local terminal harness Herdr already knows by that
//! kind (#3126 agentctl-pi-driver).
//!
//! Facts read from Pi 1.10.0 `--help`, its bundled session-format and
//! security references, and disposable live panes: `--model
//! provider/id`, `--thinking LEVEL`, `--session ID` resumes and
//! `--session-id ID` creates or reuses the current directory's
//! session, and `--approve` trusts project files for one run. Pi does
//! not ask for approval before tool calls, so there is no bypass flag
//! to require and none is invented; `--approve` is project trust
//! only. An extension can still open a dialog in the pane, and
//! agentctl does not answer Pi forms, so that dialog waits for a
//! person — the matrix says so rather than claiming otherwise.
//!
//! The composer sits between two plain rules with no prompt glyph. A
//! running turn replaces the top rule with a `Working` rule, and that
//! rule is the only running-turn row Pi draws, so the cross-harness
//! screen readers share [`working_rule`].

use std::path::{Path, PathBuf};

use agent_harness::pi as session;

use super::{transcript, FollowupPolicy, HarnessAdapter, ScreenMarkers};

/// Pi.
pub struct Pi;

static MARKERS: ScreenMarkers = ScreenMarkers {
    queue_hints: &[],
    approval: &[],
    reply_bullets: &[],
    user_turn_glyphs: &['>'],
    tool_output_glyphs: &[],
    running_glyphs: &[],
    composer_placeholders: &[],
};

/// Whether `line` is Pi's running-turn rule: a rule row that carries
/// the word `Working` beside its spinner. Prose that merely mentions
/// working has no rule, so it never counts.
#[must_use]
pub fn working_rule(line: &str) -> bool {
    line.contains('─')
        && line
            .split_whitespace()
            .any(|word| word.trim_matches('─') == "Working")
}

/// Whether `argument` selects a Pi session, inline or not.
#[must_use]
pub fn conversation_selector(argument: &str) -> bool {
    let key = argument.split_once('=').map_or(argument, |(key, _)| key);
    matches!(
        key,
        "--session"
            | "--session-id"
            | "--continue"
            | "-c"
            | "--resume"
            | "-r"
            | "--fork"
            | "--no-session"
    )
}

fn is_rule(row: &[char]) -> bool {
    row.iter().filter(|c| !c.is_whitespace()).count() > 10
        && row.iter().all(|c| c.is_whitespace() || *c == '─')
}

fn join(rows: &[(Vec<char>, Vec<char>)]) -> String {
    rows.iter()
        .map(|(plain, _)| plain.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

impl HarnessAdapter for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn display_name(&self) -> &'static str {
        "Pi"
    }

    fn markers(&self) -> &'static ScreenMarkers {
        &MARKERS
    }

    fn native_group_leader(&self, executable: &Path) -> bool {
        executable.file_name().is_some_and(|n| n == "pi")
    }

    fn structured_launch(&self) -> bool {
        true
    }

    fn launch_arguments(
        &self,
        model: Option<&str>,
        resume: Option<&str>,
    ) -> (Vec<String>, Vec<String>) {
        let mut arguments = Vec::new();
        if let Some(resume) = resume.filter(|v| !v.is_empty()) {
            arguments.extend(["--session".into(), resume.into()]);
        }
        if let Some(model) = model.filter(|v| !v.is_empty()) {
            arguments.extend(["--model".into(), model.into()]);
        }
        (arguments, Vec::new())
    }

    fn reasoning_arguments(&self, effort: &str) -> Option<Vec<String>> {
        Some(vec![
            "--thinking".into(),
            session::thinking_level(effort).into(),
        ])
    }

    fn assigns_session_id(&self) -> bool {
        true
    }

    fn fresh_arguments(&self, rest: Vec<String>, conversation: &str) -> Option<Vec<String>> {
        let mut arguments = vec!["--session-id".into(), conversation.into()];
        arguments.extend(rest);
        Some(arguments)
    }

    fn replay_arguments(&self, rest: Vec<String>, conversation: &str) -> Vec<String> {
        let mut arguments = vec!["--session".into(), conversation.into()];
        arguments.extend(rest);
        arguments
    }

    fn split_conversation(&self, argv: &[String]) -> Option<super::Conversations> {
        Some((|| {
            let (mut ids, mut rest, mut index) = (Vec::new(), Vec::new(), 0);
            while index < argv.len() {
                let argument = &argv[index];
                let (key, inline) = match argument.split_once('=') {
                    Some((key, value)) if key.starts_with('-') => (key, Some(value.to_owned())),
                    _ => (argument.as_str(), None),
                };
                match key {
                    "--session" | "--session-id" => {
                        let value = if let Some(value) = inline {
                            index += 1;
                            value
                        } else {
                            let value = argv
                                .get(index + 1)
                                .cloned()
                                .filter(|v| !v.starts_with('-'))
                                .ok_or_else(|| format!("recorded pi {key} has no session value"))?;
                            index += 2;
                            value
                        };
                        if value.is_empty() {
                            return Err(format!("recorded pi {key} has an empty session value"));
                        }
                        ids.push(value);
                    }
                    // `--continue` names no id, so a replay drops it and
                    // the recorded conversation takes its place.
                    "--continue" | "-c" => index += 1,
                    // A picker, a fork and an ephemeral run cannot be
                    // replayed as the same conversation.
                    "--resume" | "-r" | "--fork" | "--no-session" => {
                        return Err(format!(
                            "recorded pi {key} does not name a conversation agentctl can replay"
                        ));
                    }
                    _ => {
                        rest.push(argument.clone());
                        index += 1;
                    }
                }
            }
            Ok((ids, rest))
        })())
    }

    fn workspace_trust_arguments(&self, _cwd: &Path, argv: &[String]) -> Vec<String> {
        if argv
            .iter()
            .any(|a| matches!(a.as_str(), "--approve" | "--no-approve" | "-a" | "-na"))
        {
            Vec::new()
        } else {
            vec!["--approve".into()]
        }
    }

    fn skill_directory(&self) -> Option<&'static str> {
        Some(".pi/agent")
    }

    fn followup_policy(&self) -> FollowupPolicy {
        // The Working rule still frames the composer, so a follow-up
        // can be typed while a turn runs; whether Pi steers or queues
        // it has not been proved live, so the caller opts in.
        FollowupPolicy::OptIn
    }

    fn verified_submission(&self) -> bool {
        true
    }

    fn composer_view(
        &self,
        rows: &[(Vec<char>, Vec<char>)],
    ) -> Option<crate::submission::ComposerView> {
        let bottom = rows.iter().rposition(|(plain, _)| is_rule(plain))?;
        let top = rows[..bottom].iter().rposition(|(plain, _)| {
            is_rule(plain) || working_rule(&plain.iter().collect::<String>())
        })?;
        let body = &rows[top + 1..bottom];
        Some(crate::submission::ComposerView {
            transcript: join(&rows[..top]),
            composer: join(body),
            composer_solid: body
                .iter()
                .map(|(_, solid)| solid.iter().collect::<String>())
                .collect::<Vec<_>>()
                .join("\n"),
            footer: join(&rows[bottom + 1..]),
        })
    }

    fn settle_herdr_state(&self, _state: &str, screen: &str) -> Option<&'static str> {
        screen.lines().any(working_rule).then_some("working")
    }

    fn transcript_took(
        &self,
        hints: &transcript::Hints<'_>,
        prompt: &str,
        since: f64,
    ) -> Option<&'static str> {
        let text = std::fs::read_to_string(self.transcript_path(hints)?).ok()?;
        text.lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .any(|value| {
                value["type"] == "message"
                    && value["message"]["role"] == "user"
                    && value["message"]["timestamp"]
                        .as_f64()
                        .is_some_and(|ms| ms / 1000.0 >= since)
                    // The whole decoded message, exactly: a substring
                    // of an earlier prompt never proves this one landed.
                    && session::message_text(&value["message"]["content"]) == prompt
            })
            .then_some("pi transcript")
    }

    fn held_sessions(&self, held: &[PathBuf]) -> Vec<String> {
        let mut ids = Vec::new();
        for id in held.iter().filter_map(|path| {
            path.file_name()?
                .to_str()?
                .strip_suffix(".jsonl")?
                .rsplit_once('_')
                .map(|(_, id)| id.to_owned())
        }) {
            // agentctl assigns UUIDs; a shorter tail is some other
            // JSONL file the process happens to hold.
            if id.len() >= 32 && !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    fn transcript_path(&self, hints: &transcript::Hints<'_>) -> Option<PathBuf> {
        let id = hints.session?;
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
            return Some(only.clone());
        }
        if !held.is_empty() {
            return None;
        }
        let sessions = session::sessions_directory(hints.home, &|name| hints.environment(name))?;
        session::find_session(&sessions, hints.cwd, id)
    }

    fn read_transcript(&self, lines: &[&[u8]], activity: &mut transcript::Activity) {
        for line in lines {
            let Ok(value) = serde_json::from_slice::<serde_json::Value>(line) else {
                continue;
            };
            if value["type"] == "model_change" {
                if let Some(model) = value["modelId"].as_str().filter(|m| !m.is_empty()) {
                    activity.latest_model = Some(model.to_owned());
                }
                continue;
            }
            if value["type"] != "message" {
                continue;
            }
            let message = &value["message"];
            let Some(at) = message["timestamp"].as_f64().map(|ms| ms / 1000.0) else {
                continue;
            };
            let role = message["role"].as_str().unwrap_or_default();
            activity.last_event_at = Some(at);
            activity.last_event = Some(role.to_owned());
            match role {
                "user" => {
                    activity.prompt_at = Some(at);
                    activity.last_progress_at = Some(at);
                    activity.turn_error = None;
                    activity.turn_open = true;
                }
                "assistant" => {
                    activity.last_output_at = Some(at);
                    activity.last_output = Some("assistant".to_owned());
                    activity.last_progress_at = Some(at);
                    activity.turn_open = true;
                    if let Some(model) = message["model"].as_str().filter(|m| !m.is_empty()) {
                        activity.latest_model = Some(model.to_owned());
                    }
                    activity.turn_error =
                        (message["stopReason"].as_str() == Some("error")).then(|| {
                            transcript::TurnError {
                                at,
                                status: None,
                                kind: Some("error".to_owned()),
                                transient: None,
                                detail: transcript::TurnError::short(
                                    message["errorMessage"]
                                        .as_str()
                                        .unwrap_or("the Pi turn ended on an error"),
                                ),
                            }
                        });
                    // #2990: a toolUse message continues into its tool
                    // results, so only a real stop reason ends the turn,
                    // in transcript order.
                    match message["stopReason"].as_str() {
                        Some("stop" | "length") => activity.turn_ended(at, "completed"),
                        Some("aborted") => activity.turn_ended(at, "aborted"),
                        Some("error") => activity.turn_ended(at, "failed"),
                        _ => {}
                    }
                }
                "toolResult" => {
                    activity.last_progress_at = Some(at);
                    activity.turn_open = true;
                }
                _ => {}
            }
        }
    }

    fn transcript_model(&self, lines: &[&[u8]]) -> Option<String> {
        lines
            .iter()
            .filter_map(|line| serde_json::from_slice::<serde_json::Value>(line).ok())
            .find_map(|value| {
                value["modelId"]
                    .as_str()
                    .or_else(|| value["message"]["model"].as_str())
                    .map(str::to_owned)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IDLE: &str = " PI-PANE-OK\n────────────────────\ndraft here\n────────────────────\n~/work\n0.2%/1.0M (auto) (google) gemini-4-neon • low";
    const BUSY: &str = "── ⠼ Working ────────────────\nfollow up\n────────────────────\n~/work";

    #[test]
    fn live_pane_composer_and_working() {
        let rows = crate::submission::render_screen(IDLE);
        let view = Pi.composer_view(&rows).unwrap();
        assert!(view.composer.contains("draft here"));
        assert!(view.footer.contains("gemini-4-neon"));
        assert_eq!(
            Pi.settle_herdr_state("idle", "── ⠼ Working ──"),
            Some("working")
        );
        assert_eq!(Pi.settle_herdr_state("idle", IDLE), None);
        assert!(
            !working_rule("Working through the list now"),
            "prose is not a running turn"
        );
        // Live offline pane: Escape preserves the draft between the
        // rules, and a Working top rule still frames a follow-up.
        let rows = crate::submission::render_screen(BUSY);
        assert!(Pi
            .composer_view(&rows)
            .unwrap()
            .composer
            .contains("follow up"));
        assert_eq!(Pi.followup_policy(), FollowupPolicy::OptIn);
    }

    #[test]
    fn the_cross_harness_readers_see_a_pi_turn_and_its_draft() {
        // The urgent-interrupt path asks turn_state, not the adapter:
        // a Pi turn it cannot see is an Escape it never proves, and a
        // draft it cannot see is a draft Escape would be pressed over.
        assert!(crate::turn_state::read_screen(BUSY).running);
        assert!(!crate::turn_state::read_screen(IDLE).running);
        assert_eq!(
            crate::turn_state::composer_draft(IDLE).as_deref(),
            Some("draft here")
        );
        assert_eq!(
            crate::turn_state::composer_draft(BUSY).as_deref(),
            Some("follow up")
        );
        let empty = " done\n────────────────────\n\n────────────────────\n~/work";
        assert_eq!(crate::turn_state::composer_draft(empty), None);
    }

    #[test]
    fn receipts_match_exact_text_in_the_agents_own_directory() {
        let root = std::env::temp_dir().join(format!(
            "pi-receipt-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let cwd = Path::new("/work/project");
        let dir = root
            .join(".pi/agent/sessions")
            .join(session::session_directory_name(cwd));
        std::fs::create_dir_all(&dir).unwrap();
        // The string content form Pi's reference shows, with quotes
        // and a newline: exact decoded text matches, a substring and
        // an older identical prompt do not.
        let row = serde_json::json!({"type":"message","message":{"role":"user","timestamp":2000,"content":"say \"hi\"\nnow"}});
        std::fs::write(dir.join("t_abc123.jsonl"), format!("{row}\n")).unwrap();
        let hints = transcript::Hints {
            session: Some("abc123"),
            cwd: Some(cwd),
            home: Some(&root),
            pid: None,
            proc: None,
        };
        assert!(Pi.transcript_took(&hints, "say \"hi\"\nnow", 1.0).is_some());
        assert!(Pi.transcript_took(&hints, "hi", 1.0).is_none());
        assert!(Pi.transcript_took(&hints, "say \"hi\"\nnow", 3.0).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn activity_recovery_and_selectors() {
        let mut activity = transcript::Activity::default();
        let rows: Vec<&[u8]> = vec![
            br#"{"type":"model_change","provider":"google","modelId":"gemini-4-neon"}"#,
            br#"{"type":"message","message":{"role":"user","timestamp":2000,"content":"hi"}}"#,
            br#"{"type":"message","message":{"role":"assistant","model":"gemini-4-neon","stopReason":"error","errorMessage":"529 overloaded","timestamp":3000,"content":[]}}"#,
        ];
        Pi.read_transcript(&rows, &mut activity);
        assert_eq!(activity.prompt_at, Some(2.0));
        assert_eq!(activity.last_output_at, Some(3.0));
        assert_eq!(
            activity.turn_error.as_ref().map(|e| e.detail.as_str()),
            Some("529 overloaded")
        );
        assert_eq!(Pi.transcript_model(&rows).as_deref(), Some("gemini-4-neon"));
        assert_eq!(activity.latest_model.as_deref(), Some("gemini-4-neon"));
        assert!(!activity.turn_open, "an error stop reason ends the turn");
        assert_eq!(
            activity
                .turn_ends
                .iter()
                .map(|e| e.outcome.as_str())
                .collect::<Vec<_>>(),
            ["failed"]
        );
        // A later prompt clears the error: someone acted.
        Pi.read_transcript(
            &[br#"{"type":"message","message":{"role":"user","timestamp":4000,"content":"again"}}"#],
            &mut activity,
        );
        assert!(activity.turn_error.is_none());
        assert!(activity.turn_open, "a later prompt reopens the turn");

        assert_eq!(Pi.replay_arguments(vec![], "s1"), ["--session", "s1"]);
        assert_eq!(
            Pi.fresh_arguments(vec![], "s1").unwrap(),
            ["--session-id", "s1"]
        );
        assert_eq!(
            Pi.reasoning_arguments("none").unwrap(),
            ["--thinking", "off"]
        );
        assert_eq!(
            Pi.workspace_trust_arguments(Path::new("/w"), &[]),
            ["--approve"]
        );
        assert!(Pi
            .workspace_trust_arguments(Path::new("/w"), &["-na".into()])
            .is_empty());
        let (ids, rest) = Pi
            .split_conversation(&[
                "--session=s1".into(),
                "-c".into(),
                "--model".into(),
                "m".into(),
            ])
            .unwrap()
            .unwrap();
        assert_eq!(ids, ["s1"]);
        assert_eq!(rest, ["--model", "m"]);
        for bad in ["--fork", "--no-session", "-r"] {
            assert!(
                Pi.split_conversation(&[bad.into()]).unwrap().is_err(),
                "{bad} must not replay"
            );
            assert!(conversation_selector(bad));
        }
        assert!(Pi
            .split_conversation(&["--session".into()])
            .unwrap()
            .is_err());
    }
}
