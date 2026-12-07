//! Replayable launch specifications kept in an agent record.
//!
//! A launch spec is what ran: the harness, the program, the exact argument vector after the
//! program, the working directory, the private profile whose environment values the launch used
//! (names only are stored), the slot policy, the workspace label, and the native conversation.
//! `start` writes one before the harness exists; `adopt` and `anchor` read it from the pinned
//! harness process's `/proc/PID/cmdline`. `revive` replays it with the conversation selector
//! replaced by an explicit resume; for a record started from a launch profile it first
//! rebuilds the argument vector from the profile's current definition (#1928), so a profile
//! edited after launch takes effect at the next revive, restart or restore instead of
//! replaying the stored arguments forever.
//!
//! The spec lives in the record under `launch_spec`. Both editions validate the same shape and
//! preserve the key through every lifecycle operation. A key a newer agentctl added to the spec
//! or to its `native_session` is read around and kept, since the spec is stored as written
//! (#813 agent-record-schema-forward-compat); a replay uses the fields this build knows.

use super::*;

pub(super) const SCHEMA: &str = "agentctl-launch-spec/v1";
/// Written only on a record whose launch arguments were changed with
/// `agentctl set` (#2558): a reader that does not know the override
/// rejects this schema name outright instead of silently launching
/// the profile's arguments.
pub(super) const SCHEMA_SET: &str = "agentctl-launch-spec/v2-set";
const SOURCES: [&str; 4] = ["start", "adopt", "anchor", "revive"];
/// Where the conversation came from: chosen by agentctl, reported by Herdr, read from the
/// harness's own argument vector, or supplied by the caller.
const NATIVE_SOURCES: [&str; 4] = ["asserted", "observed", "argv", "caller"];
const KEYS: [&str; 14] = [
    "schema",
    "source",
    "captured_at",
    "harness",
    "executable",
    "argv",
    "cwd",
    "profile",
    "environment_names",
    "slot",
    "slot_project",
    "slot_isolation",
    "workspace_label",
    "native_session",
];
const MAX_ARGUMENTS: usize = 512;
const MAX_ARGUMENT_BYTES: usize = 64 << 10;
const MAX_TOTAL_ARGUMENT_BYTES: usize = 256 << 10;

/// The fields of one new spec; `native_session` is `(value, source)`.
pub(super) struct SpecFields<'a> {
    pub source: &'a str,
    pub captured_at: f64,
    pub harness: &'a str,
    pub executable: Option<&'a str>,
    pub argv: &'a [String],
    pub cwd: &'a str,
    pub profile: Option<&'a str>,
    pub environment_names: &'a [String],
    pub slot: Option<&'a str>,
    pub slot_project: Option<&'a str>,
    pub slot_isolation: Option<&'a str>,
    pub boxed_source: Option<&'a str>,
    pub unboxed_reason: Option<&'a str>,
    pub slot_view: Option<&'a SlotView>,
    pub workspace_label: Option<&'a str>,
    pub native_session: Option<(&'a str, &'a str)>,
}

fn text(value: &Value) -> bool {
    value.as_str().is_some_and(valid_metadata_text)
}

fn optional_text(value: &Value) -> bool {
    value.is_null() || text(value)
}

pub(super) fn bounded_arguments(argv: &[String]) -> bool {
    argv.len() <= MAX_ARGUMENTS
        && argv
            .iter()
            .all(|item| valid_metadata_text(item) && item.len() <= MAX_ARGUMENT_BYTES)
        && argv.iter().map(String::len).sum::<usize>() <= MAX_TOTAL_ARGUMENT_BYTES
}

fn kind(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=64).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
}

/// Prove the spec's shape for a record of `harness`, or refuse. Keys beyond the known ones are
/// allowed and kept.
pub(super) fn validate(value: &Value, harness: &str, label: &str) -> Result<()> {
    let refuse = |detail: &str| fail(format!("invalid launch spec ({detail}) in {label}"));
    let Some(spec) = value.as_object() else {
        return Err(refuse("fields"));
    };
    if KEYS.iter().any(|key| !spec.contains_key(*key)) {
        return Err(refuse("fields"));
    }
    if spec["schema"] != SCHEMA && spec["schema"] != SCHEMA_SET
        || !spec["source"]
            .as_str()
            .is_some_and(|source| SOURCES.contains(&source))
    {
        return Err(refuse("schema or source"));
    }
    if !spec["captured_at"]
        .as_f64()
        .is_some_and(|captured| captured.is_finite() && captured >= 0.0)
    {
        return Err(refuse("capture time"));
    }
    if spec["harness"] != harness || !kind(harness) {
        return Err(refuse("harness"));
    }
    if !optional_text(&spec["executable"]) {
        return Err(refuse("executable"));
    }
    let argv = spec["argv"].as_array().and_then(|items| {
        items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    });
    if !argv.as_deref().is_some_and(bounded_arguments) {
        return Err(refuse("argv"));
    }
    if !spec["cwd"]
        .as_str()
        .is_some_and(|cwd| valid_metadata_text(cwd) && Path::new(cwd).is_absolute())
    {
        return Err(refuse("cwd"));
    }
    if !(spec["profile"].is_null() || spec["profile"].as_str().is_some_and(name_pattern)) {
        return Err(refuse("profile"));
    }
    let names = spec["environment_names"].as_array().and_then(|items| {
        items
            .iter()
            .map(|item| item.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
    });
    if !names.is_some_and(|names| {
        names.iter().all(|name| valid_environment_name(name))
            && names.windows(2).all(|pair| pair[0] < pair[1])
    }) {
        return Err(refuse("environment names"));
    }
    let slot = &spec["slot"];
    if !optional_text(slot) {
        return Err(refuse("slot"));
    }
    if !(spec["slot_project"].is_null()
        || spec["slot_project"].as_str().is_some_and(|project| {
            valid_metadata_text(project) && Path::new(project).is_absolute()
        }))
    {
        return Err(refuse("slot project"));
    }
    if !(spec["slot_isolation"].is_null()
        || spec["slot_isolation"]
            .as_str()
            .is_some_and(|isolation| SLOT_ISOLATIONS.contains(&isolation)))
    {
        return Err(refuse("slot isolation"));
    }
    if slot.is_null() && !(spec["slot_project"].is_null() && spec["slot_isolation"].is_null()) {
        return Err(refuse("slot policy without a slot"));
    }
    // #2889: boxed provenance and the per-launch view additions ride the
    // spec so revive replays the same box. Absent in older specs.
    if let Some(source) = spec.get("boxed_source") {
        if !source
            .as_str()
            .is_some_and(|value| ["flag", "profile", "team-default"].contains(&value))
        {
            return Err(refuse("boxed source"));
        }
        if slot.is_null() {
            return Err(refuse("boxed source without a slot"));
        }
    }
    if let Some(reason) = spec.get("unboxed_reason") {
        if !reason.as_str().is_some_and(|value| {
            [
                "explicit-opt-out",
                "not-configured",
                "headless",
                "remote",
                "adopted",
            ]
            .contains(&value)
        }) {
            return Err(refuse("unboxed reason"));
        }
        if !slot.is_null() {
            return Err(refuse("unboxed reason with a slot"));
        }
    }
    if let Some(view) = spec.get("slot_view") {
        let valid = view.as_object().is_some_and(|object| {
            object.keys().all(|key| {
                ["home_shared", "home_private", "read_write"].contains(&key.as_str())
            }) && object.values().all(|entries| {
                entries.as_array().is_some_and(|items| {
                    items.len() <= 64 && items.iter().all(|item| text(item))
                })
            })
        });
        if !valid {
            return Err(refuse("slot view"));
        }
        if slot.is_null() {
            return Err(refuse("slot view without a slot"));
        }
    }
    if !(spec["workspace_label"].is_null()
        || spec["workspace_label"]
            .as_str()
            .is_some_and(|label| valid_metadata_text(label) && label.len() <= 128))
    {
        return Err(refuse("workspace label"));
    }
    let native = &spec["native_session"];
    if !native.is_null() {
        let valid = native.as_object().is_some_and(|object| {
            object.get("agent").and_then(Value::as_str) == Some(harness)
                && object.get("value").is_some_and(text)
                && object
                    .get("source")
                    .and_then(Value::as_str)
                    .is_some_and(|source| NATIVE_SOURCES.contains(&source))
        });
        if !valid {
            return Err(refuse("native session"));
        }
    }
    Ok(())
}

/// Build one validated spec.
pub(super) fn build(fields: SpecFields<'_>) -> Result<Value> {
    let names = fields
        .environment_names
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let mut spec = json!({
        "schema": SCHEMA,
        "source": fields.source,
        "captured_at": fields.captured_at,
        "harness": fields.harness,
        "executable": fields.executable,
        "argv": fields.argv,
        "cwd": fields.cwd,
        "profile": fields.profile,
        "environment_names": names,
        "slot": fields.slot,
        "slot_project": fields.slot_project,
        "slot_isolation": fields.slot_isolation,
        "workspace_label": fields.workspace_label,
        "native_session": fields.native_session.map(|(value, source)| json!({
            "agent": fields.harness,
            "value": value,
            "source": source,
        })),
    });
    if let Some(source) = fields.boxed_source {
        spec["boxed_source"] = json!(source);
    }
    if let Some(reason) = fields.unboxed_reason {
        spec["unboxed_reason"] = json!(reason);
    }
    if let Some(view) = fields.slot_view {
        spec["slot_view"] = json!({
            "home_shared": view.home_shared,
            "home_private": view.home_private,
            "read_write": view.read_write,
        });
    }
    validate(&spec, fields.harness, "a new launch spec")?;
    Ok(spec)
}

/// Separate the conversation selectors from the rest, refusing anything ambiguous; each
/// harness's selectors live with its adapter (#574 harness-adapters).
fn split(harness: &str, argv: &[String]) -> Result<(Vec<String>, Vec<String>)> {
    crate::harness::adapter(harness)
        .and_then(|adapter| adapter.split_conversation(argv))
        .unwrap_or_else(|| {
            Err(format!(
                "launch specs replay Claude, Codex and Muse conversations, not {harness:?}"
            ))
        })
        .map_err(fail)
}

/// The one conversation the argument vector selects, or `None`; refuse a conflict.
pub(super) fn argv_conversation(harness: &str, argv: &[String]) -> Result<Option<String>> {
    let (values, _) = split(harness, argv)?;
    if values.iter().collect::<BTreeSet<_>>().len() > 1 {
        return Err(fail("recorded arguments select more than one conversation"));
    }
    Ok(values.into_iter().next())
}

/// The session a hand-resumed process proves: `actual` must be the recorded
/// arguments with exactly one resume selector appended (`resume <id>` for
/// Muse, `--resume <id>` for Claude). Anything else is an unrelated process.
pub(super) fn resumed_session(
    harness: &str,
    recorded: &[String],
    actual: &[String],
) -> Result<String> {
    let refusal = || fail("foreground process is not the recorded harness resumed");
    let (_, recorded_rest) = split(harness, recorded)?;
    let (sessions, actual_rest) = split(harness, actual)?;
    let distinct: BTreeSet<_> = sessions.iter().collect();
    if actual_rest != recorded_rest || distinct.len() != 1 {
        return Err(refusal());
    }
    let id = sessions.into_iter().next().unwrap();
    let tail = actual.len() >= 2 && actual[actual.len() - 1] == id;
    let tail = tail
        && match harness {
            "muse" => actual[actual.len() - 2] == "resume",
            "claude" => actual[actual.len() - 2] == "--resume",
            _ => false,
        };
    if !tail || !valid_metadata_text(&id) {
        return Err(refusal());
    }
    Ok(id)
}

/// The names of the flags whose spelling or associated value differs between two
/// argument vectors, apart from any conversation selectors: names only, never a
/// value, in sorted order (#1928). A flag's value is the text after `=`, or the
/// following token when it does not itself start with `-`.
pub(super) fn changed_flag_names(
    harness: &str,
    recorded: &[String],
    actual: &[String],
) -> Vec<String> {
    let flags = |argv: &[String]| -> BTreeMap<String, Vec<Option<String>>> {
        let mut map: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
        let mut index = 0;
        while index < argv.len() {
            let token = &argv[index];
            if token.starts_with('-') && token.len() > 1 {
                let (name, inline) = match token.split_once('=') {
                    Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                    None => (token.clone(), None),
                };
                let value = inline.or_else(|| {
                    argv.get(index + 1)
                        .filter(|next| !next.starts_with('-'))
                        .cloned()
                });
                if value.is_some() && !token.contains('=') {
                    index += 1;
                }
                map.entry(name).or_default().push(value);
            }
            index += 1;
        }
        map
    };
    let (Ok((_, recorded_rest)), Ok((_, actual_rest))) =
        (split(harness, recorded), split(harness, actual))
    else {
        return Vec::new();
    };
    let recorded_flags = flags(&recorded_rest);
    let actual_flags = flags(&actual_rest);
    recorded_flags
        .keys()
        .chain(actual_flags.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| recorded_flags.get(*name) != actual_flags.get(*name))
        .cloned()
        .collect()
}

/// Whether two argument vectors are the same launch apart from any
/// conversation selectors they name.
pub(super) fn same_launch_rest(harness: &str, recorded: &[String], actual: &[String]) -> bool {
    match (split(harness, recorded), split(harness, actual)) {
        (Ok((_, recorded_rest)), Ok((_, actual_rest))) => recorded_rest == actual_rest,
        _ => false,
    }
}

/// The recorded arguments with every selector replaced by one explicit resume.
pub(super) fn replay_arguments(
    harness: &str,
    argv: &[String],
    conversation: &str,
) -> Result<Vec<String>> {
    if !valid_metadata_text(conversation) {
        return Err(fail("a replay needs a nonempty native conversation id"));
    }
    let (_, rest) = split(harness, argv)?;
    let adapter = crate::harness::adapter(harness).expect("split accepted the harness");
    Ok(adapter.replay_arguments(rest, conversation))
}

/// The recorded arguments with every selector replaced by the start of a new conversation
/// `conversation`; refused for a harness that cannot be given a new conversation's ID.
pub(super) fn fresh_arguments(
    harness: &str,
    argv: &[String],
    conversation: &str,
) -> Result<Vec<String>> {
    if !valid_metadata_text(conversation) {
        return Err(fail(
            "a fresh start needs a nonempty native conversation id",
        ));
    }
    let (_, rest) = split(harness, argv)?;
    let adapter = crate::harness::adapter(harness).expect("split accepted the harness");
    adapter.fresh_arguments(rest, conversation).ok_or_else(|| {
        fail(format!(
            "{harness} cannot be started on a conversation ID agentctl chooses, so it cannot be revived fresh"
        ))
    })
}

/// Flag names with every value elided, for human-facing output (#1937).
pub(super) fn redacted_argv(argv: &[String], keep_program: bool) -> Vec<String> {
    argv.iter()
        .enumerate()
        .map(|(index, token)| {
            if keep_program && index == 0 {
                token.clone()
            } else if token.starts_with('-') && token != "-" {
                match token.split_once('=') {
                    Some((name, _value)) => format!("{name}=<set>"),
                    None => token.clone(),
                }
            } else {
                "<set>".to_owned()
            }
        })
        .collect()
}

/// Copy a status-shaped row with any launch argv redacted (#1937).
pub(super) fn redact_document(document: &Value) -> Value {
    let mut result = document.clone();
    if let Some(spec) = result.get_mut("launch_spec") {
        if let Some(argv) = spec.get("argv").and_then(Value::as_array) {
            let argv: Vec<String> = argv
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            spec["argv"] = json!(redacted_argv(&argv, false));
        }
    }
    if let Some(launch) = result.get_mut("launch") {
        if let Some(argv) = launch.get("argv").and_then(Value::as_array) {
            let argv: Vec<String> = argv
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            launch["argv"] = json!(redacted_argv(&argv, true));
        }
    }
    if let Some(arguments) = result.get("arguments").and_then(Value::as_array) {
        let arguments: Vec<String> = arguments
            .iter()
            .filter_map(|item| item.as_str().map(str::to_owned))
            .collect();
        result["arguments"] = json!(redacted_argv(&arguments, false));
    }
    // #2558: the effective/override views of the same vector redact too,
    // and so does a set report's "previous" vector.
    for key in ["effective_args", "args_override", "previous", "user_args"] {
        if let Some(arguments) = result.get(key).and_then(Value::as_array) {
            let arguments: Vec<String> = arguments
                .iter()
                .filter_map(|item| item.as_str().map(str::to_owned))
                .collect();
            result[key] = json!(redacted_argv(&arguments, false));
        }
    }
    // The last-change log carries the same vectors one level down (its
    // old and new base: profile argv, MCP config paths).
    if let Some(change) = result.get_mut("args_change").and_then(Value::as_object_mut) {
        for key in ["previous", "arguments"] {
            if let Some(arguments) = change.get(key).and_then(Value::as_array) {
                let arguments: Vec<String> = arguments
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect();
                change.insert(key.to_owned(), json!(redacted_argv(&arguments, false)));
            }
        }
    }
    result
}

/// Is the recorded program the harness itself, so Herdr's kind launch reproduces it?
pub(super) fn program_matches(harness: &str, executable: Option<&str>) -> bool {
    executable.is_none_or(|executable| {
        let name = Path::new(executable)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        name.strip_suffix(" (deleted)").unwrap_or(name) == harness
    })
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Read a spec from the pinned harness's own command line, or `None`.
    ///
    /// The conversation is, in order: one the caller names, the one Herdr reports, the one
    /// agentctl recorded at start, and the one the command line selects. A caller's
    /// conversation that contradicts Herdr's report is refused.
    pub(super) fn captured_launch_spec(
        &self,
        record: &AgentRecord,
        identity: Option<&CustomProcessIdentity>,
        source: &str,
        workspace_label: Option<&str>,
        session: Option<&str>,
    ) -> Result<Option<Value>> {
        let Some(identity) = identity else {
            return Ok(None);
        };
        let Some(argv) = self.client.process_command_line(identity) else {
            return Ok(None);
        };
        if argv.is_empty() || !bounded_arguments(&argv[1..]) {
            return Ok(None);
        }
        let reported = record.observed_session_value();
        if let (Some(session), Some(reported)) = (session, reported) {
            if session != reported {
                return Err(fail(format!(
                    "session {session:?} contradicts the session Herdr reports for {:?}",
                    record.name
                )));
            }
        }
        let selected = if matches!(record.harness.as_str(), "claude" | "codex" | "muse") {
            argv_conversation(&record.harness, &argv[1..]).unwrap_or(None)
        } else {
            None
        };
        let recorded = record
            .native_session
            .as_ref()
            .map(|native| native.value.as_str());
        let native = session
            .map(|value| (value, "caller"))
            .or_else(|| reported.map(|value| (value, "observed")))
            .or_else(|| recorded.map(|value| (value, "asserted")))
            .or_else(|| selected.as_deref().map(|value| (value, "argv")));
        build(SpecFields {
            source,
            captured_at: unix_seconds(),
            harness: &record.harness,
            executable: Some(&argv[0]),
            argv: &argv[1..],
            cwd: &record.cwd,
            profile: record.profile.as_deref(),
            environment_names: &record.environment_names,
            slot: record.slot.as_deref(),
            slot_project: record.slot_project.as_deref(),
            slot_isolation: record.slot_isolation.as_deref(),
            boxed_source: record.slot.as_deref().and(record.boxed_source.as_deref()),
            unboxed_reason: if record.slot.is_none() { record.unboxed_reason.as_deref() } else { None },
            slot_view: if record.slot.is_some() { record.slot_view.as_ref() } else { None },
            workspace_label,
            native_session: native,
        })
        .map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn replay_replaces_every_claude_selector_with_one_resume() {
        let argv = strings(&[
            "--dangerously-skip-permissions",
            "--session-id",
            "old",
            "--fork-session",
            "--model",
            "opus",
        ]);
        assert_eq!(
            argv_conversation("claude", &argv).unwrap().as_deref(),
            Some("old")
        );
        assert_eq!(
            replay_arguments("claude", &argv, "new").unwrap(),
            strings(&[
                "--resume",
                "new",
                "--dangerously-skip-permissions",
                "--model",
                "opus"
            ])
        );
        assert_eq!(
            argv_conversation("claude", &strings(&["--resume=one", "-rtwo"]))
                .unwrap_err()
                .to_string(),
            "recorded arguments select more than one conversation"
        );
        assert!(replay_arguments("claude", &strings(&["--resume", "--model", "x"]), "s").is_err());
        assert!(replay_arguments("claude", &strings(&["-cfoo"]), "s").is_err());
        assert_eq!(
            replay_arguments("claude", &strings(&["--continue", "-c"]), "s").unwrap(),
            strings(&["--resume", "s"])
        );
    }

    #[test]
    fn replay_keeps_codex_and_muse_selector_positions() {
        let codex = strings(&["resume", "old", "--no-alt-screen", "--model", "m"]);
        assert_eq!(
            replay_arguments("codex", &codex, "new").unwrap(),
            strings(&["resume", "new", "--no-alt-screen", "--model", "m"])
        );
        assert!(replay_arguments("codex", &strings(&["resume", "--last"]), "s").is_err());
        assert!(
            replay_arguments("codex", &strings(&["--model", "m", "resume", "x"]), "s").is_err()
        );
        assert_eq!(
            replay_arguments("muse", &strings(&["--model", "m", "resume", "old"]), "new").unwrap(),
            strings(&["--model", "m", "resume", "new"])
        );
        assert!(replay_arguments("bash", &[], "s").is_err());
    }

    #[test]
    fn specs_carry_boxed_provenance_and_view() {
        // #2889: boxed_source, unboxed_reason, and slot_view validate and
        // round-trip; contradictory combinations refuse.
        let view = SlotView {
            home_shared: strings(&["agent_scratch/lane"]),
            home_private: Vec::new(),
            read_write: strings(&["/reg"]),
        };
        let spec = build(SpecFields {
            source: "start",
            captured_at: 1.0,
            harness: "muse",
            executable: Some("/bin/muse"),
            argv: &[],
            cwd: "/slots/s1",
            profile: None,
            native_session: None,
            environment_names: &[],
            slot: Some("s1"),
            slot_project: Some("/project"),
            slot_isolation: Some("userns"),
            boxed_source: Some("team-default"),
            unboxed_reason: None,
            slot_view: Some(&view),
            workspace_label: None,
        })
        .unwrap();
        assert_eq!(spec["boxed_source"], "team-default");
        assert_eq!(spec["slot_view"]["home_shared"], json!(["agent_scratch/lane"]));
        let plain = build(SpecFields {
            source: "start",
            captured_at: 1.0,
            harness: "muse",
            executable: None,
            argv: &[],
            cwd: "/p",
            profile: None,
            native_session: None,
            environment_names: &[],
            slot: None,
            slot_project: None,
            slot_isolation: None,
            boxed_source: None,
            unboxed_reason: Some("explicit-opt-out"),
            slot_view: None,
            workspace_label: None,
        })
        .unwrap();
        assert_eq!(plain["unboxed_reason"], "explicit-opt-out");
        assert!(plain.get("boxed_source").is_none() && plain.get("slot_view").is_none());
        let mut bad = spec.clone();
        bad["boxed_source"] = json!("guess");
        assert!(validate(&bad, "muse", "test").is_err());
        let mut bad = plain.clone();
        bad["slot_view"] = json!({"home_shared": ["x"]});
        assert!(validate(&bad, "muse", "test").is_err());
        let mut bad = spec.clone();
        bad["unboxed_reason"] = json!("adopted");
        assert!(validate(&bad, "muse", "test").is_err());
    }

    #[test]
    fn specs_are_checked_and_bounded() {
        let argv = strings(&["--model", "m"]);
        let names = strings(&["B", "A", "A"]);
        let spec = build(SpecFields {
            source: "adopt",
            captured_at: 1.5,
            harness: "codex",
            executable: Some("/usr/bin/codex"),
            argv: &argv,
            cwd: "/work",
            profile: None,
            environment_names: &names,
            slot: None,
            slot_project: None,
            slot_isolation: None,
            boxed_source: None,
            unboxed_reason: None,
            slot_view: None,
            workspace_label: Some("project"),
            native_session: Some(("conversation", "argv")),
        })
        .unwrap();
        assert_eq!(spec["environment_names"], json!(["A", "B"]));
        validate(&spec, "codex", "test").unwrap();
        assert!(validate(&spec, "claude", "test").is_err());
        for (key, value) in [
            ("schema", json!("agentctl-launch-spec/v2")),
            ("source", json!("guess")),
            ("captured_at", json!(-1)),
            ("argv", json!([""])),
            ("cwd", json!("relative")),
            ("environment_names", json!(["B", "A"])),
            ("slot_isolation", json!("root")),
            (
                "native_session",
                json!({"agent": "codex", "value": "x", "source": "rumour"}),
            ),
        ] {
            let mut changed = spec.clone();
            changed[key] = value;
            assert!(
                validate(&changed, "codex", "test").is_err(),
                "accepted {key}"
            );
        }
        // Keys a newer agentctl added are allowed (#813); a missing known key is not.
        let mut extra = spec.clone();
        extra["unexpected"] = json!(true);
        extra["native_session"]["unexpected"] = json!(true);
        validate(&extra, "codex", "test").unwrap();
        let mut missing = spec.clone();
        missing.as_object_mut().unwrap().remove("workspace_label");
        assert!(validate(&missing, "codex", "test").is_err());
        let long = vec!["x".repeat(MAX_ARGUMENT_BYTES + 1)];
        assert!(!bounded_arguments(&long));
        assert!(program_matches(
            "claude",
            Some("/usr/local/bin/claude_code/claude (deleted)")
        ));
        assert!(!program_matches("claude", Some("/usr/bin/node")));
    }
}
