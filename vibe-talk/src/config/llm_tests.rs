//! `[summaries.llm]` and configuration overlays. `#233 llm-summarizer`.
//!
//! In a file of its own so the section's tests sit beside nothing else's.

use super::*;

const BASE: &str = r#"
[discord]
bot_token = "file-discord-token"

[auth]
read_token = "read-token-that-is-long-enough"
write_token = "write-token-that-is-long-enough"

[[channels]]
id = "111"
label = "lead"
writable = true

[summaries]
threshold_chars = 500
"#;

fn load(extra: &str) -> Result<Config, ConfigError> {
    Config::from_toml_and_env(&format!("{BASE}\n{extra}"), &BTreeMap::new())
}

fn invalid_field(result: Result<Config, ConfigError>) -> String {
    match result {
        Err(ConfigError::Invalid { field, .. }) => field,
        Err(other) => panic!("expected an invalid field, got {other}"),
        Ok(_) => panic!("expected a refusal, got a configuration"),
    }
}

#[test]
fn an_anthropic_section_needs_only_a_key_file_and_takes_conservative_defaults() {
    let cfg = load("[summaries.llm]\napi_key_file = \"/run/secrets/model-key\"\n").expect("valid");
    let llm = cfg.summaries.llm.expect("the section is read");
    assert_eq!(llm.dialect, LlmDialect::Anthropic);
    assert_eq!(llm.base_url, DEFAULT_ANTHROPIC_BASE_URL);
    assert_eq!(llm.model, DEFAULT_LLM_MODEL);
    assert_eq!(llm.max_tokens, DEFAULT_LLM_MAX_TOKENS);
    assert_eq!(llm.timeout_secs, DEFAULT_LLM_TIMEOUT_SECS);
    assert_eq!(llm.requests_per_minute, DEFAULT_LLM_REQUESTS_PER_MINUTE);
    assert_eq!(llm.burst, DEFAULT_LLM_BURST);
    assert_eq!(
        llm.api_key_file.as_deref(),
        Some(Path::new("/run/secrets/model-key"))
    );
    // The rest of [summaries] is untouched by the subsection.
    assert_eq!(cfg.summaries.threshold_chars, 500);
    // ...and with no subsection there is no LLM summariser at all.
    assert_eq!(load("").expect("valid").summaries.llm, None);
}

#[test]
fn the_side_agent_model_comes_from_the_models_table_or_falls_back() {
    // `catchup-side-agent` on `#1324 per-kind-summarizer-model`: the side agent asks
    // [summaries.llm.models] side_agent when named, else `model`.
    let named = load(
        "[summaries.llm]\napi_key_file = \"/run/secrets/model-key\"\nmodel = \"small-model\"\n\
         [summaries.llm.models]\nside_agent = \"big-model\"\n",
    )
    .expect("valid");
    let llm = named.summaries.llm.expect("read");
    assert_eq!(
        llm.models.get(crate::config::SummaryKind::SideAgent),
        Some("big-model")
    );
    assert_eq!(llm.model_for(SummaryKind::SideAgent), "big-model");
    assert_eq!(
        llm.model, "small-model",
        "the summariser's own model is untouched"
    );

    let plain =
        load("[summaries.llm]\napi_key_file = \"/run/secrets/model-key\"\n").expect("valid");
    let llm = plain.summaries.llm.expect("read");
    assert!(!llm.models.any());
    assert_eq!(
        llm.model_for(SummaryKind::SideAgent),
        llm.model,
        "no override: the section's model"
    );
}

#[test]
fn the_catchup_window_defaults_to_150_and_zero_is_refused() {
    // `catchup-side-agent`.
    assert_eq!(
        load("").expect("valid").summaries.catchup_window_messages,
        150
    );
    let named = Config::from_toml_and_env(
        &format!("{BASE}catchup_window_messages = 25\n"),
        &BTreeMap::new(),
    )
    .expect("valid");
    assert_eq!(named.summaries.catchup_window_messages, 25);
    let err = Config::from_toml_and_env(
        &format!("{BASE}catchup_window_messages = 0\n"),
        &BTreeMap::new(),
    )
    .expect_err("zero covers nothing");
    assert!(
        matches!(&err, ConfigError::Invalid { field, .. } if field == "summaries.catchup_window_messages"),
        "{err}"
    );
}

#[test]
fn daily_summaries_are_off_by_default_and_their_bounds_are_refused_by_name() {
    // `#3233`: naming channels is the opt-in, asking a coding agent is a
    // separate one, and neither bound can be configured away.
    let plain = load("").expect("valid").summaries;
    assert!(plain.daily_channels.is_empty());
    assert_eq!(plain.daily_max_messages, DEFAULT_DAILY_MAX_MESSAGES);
    assert_eq!(plain.daily_glossary_terms, DEFAULT_DAILY_GLOSSARY_TERMS);
    assert_eq!(
        plain.daily_definition_request_envelopes,
        DEFAULT_DAILY_DEFINITION_REQUEST_ENVELOPES
    );
    assert_eq!(
        plain.daily_ask_coding_agent, None,
        "absent is Daily's default to settle, not off"
    );
    let named = load(
        "daily_channels = [\" lead \", \"*team*\"]\ndaily_max_messages = 250\n\
         daily_glossary_terms = 2\ndaily_ask_coding_agent = true\n\
         daily_definition_request_envelopes = 4\n",
    )
    .expect("valid")
    .summaries;
    assert_eq!(
        named.daily_channels,
        vec!["lead".to_owned(), "*team*".to_owned()]
    );
    assert_eq!(named.daily_max_messages, 250);
    assert_eq!(named.daily_glossary_terms, 2);
    assert_eq!(named.daily_ask_coding_agent, Some(true));
    assert_eq!(named.daily_definition_request_envelopes, 4);
    for (extra, field) in [
        ("daily_channels = [\" \"]\n", "summaries.daily_channels"),
        ("daily_max_messages = 0\n", "summaries.daily_max_messages"),
        (
            "daily_max_messages = 2001\n",
            "summaries.daily_max_messages",
        ),
        (
            "daily_glossary_terms = 11\n",
            "summaries.daily_glossary_terms",
        ),
        (
            "daily_channels = [\"lead\"]\ndaily_glossary_terms = 0\ndaily_ask_coding_agent = true\n",
            "summaries.daily_ask_coding_agent",
        ),
        (
            "daily_ask_coding_agent = true\n",
            "summaries.daily_ask_coding_agent",
        ),
        (
            "daily_definition_request_envelopes = 0\n",
            "summaries.daily_definition_request_envelopes",
        ),
        (
            "daily_definition_request_envelopes = 33\n",
            "summaries.daily_definition_request_envelopes",
        ),
    ] {
        assert_eq!(invalid_field(load(extra)), field, "{extra}");
    }
}

#[test]
fn per_channel_glossaries_parse_and_an_empty_rule_is_refused() {
    // `vibe-talk-discuss-glossary-per-channel` (#2069).
    let cfg = load(
        "catchup_warmup_files = [\"shared.md\"]\n\
         [[summaries.catchup_glossaries]]\nchannels = [\"*kernel*\"]\nfiles = [\"kernel-team.md\"]\n",
    )
    .expect("valid");
    assert_eq!(
        cfg.summaries.catchup_warmup_files,
        vec!["shared.md".to_owned()]
    );
    assert_eq!(
        cfg.summaries.catchup_glossaries,
        vec![ChannelGlossary {
            channels: vec!["*kernel*".to_owned()],
            files: vec!["kernel-team.md".to_owned()],
        }]
    );
    // Absent rules keep today's behaviour: no per-channel files at all.
    assert!(load("")
        .expect("valid")
        .summaries
        .catchup_glossaries
        .is_empty());
    let field = invalid_field(load(
        "[[summaries.catchup_glossaries]]\nchannels = []\nfiles = [\"kernel-team.md\"]\n",
    ));
    assert_eq!(field, "summaries.catchup_glossaries[0]");
}

#[test]
fn an_anthropic_section_without_a_key_file_is_refused_by_name() {
    let err = load("[summaries.llm]\ndialect = \"anthropic\"\n").expect_err("no key");
    assert!(
        matches!(&err, ConfigError::Missing(what) if what.contains("summaries.llm.api_key_file")),
        "{err}"
    );
}

#[test]
fn a_secret_written_inline_is_refused_and_never_repeated() {
    for (line, field) in [
        (
            "api_key = \"sk-inline-secret-value\"",
            "summaries.llm.api_key",
        ),
        (
            "bearer_token = \"sk-inline-secret-value\"",
            "summaries.llm.bearer_token",
        ),
    ] {
        let err = load(&format!(
            "[summaries.llm]\napi_key_file = \"/run/secrets/k\"\n{line}\n"
        ))
        .expect_err("an inline secret must be refused");
        assert!(
            matches!(&err, ConfigError::Invalid { field: f, .. } if f == field),
            "{err}"
        );
        assert!(
            err.to_string().contains("_file"),
            "say what to do instead: {err}"
        );
        assert!(!err.to_string().contains("sk-inline-secret-value"), "{err}");
    }
}

#[test]
fn a_vertex_section_needs_a_project_a_region_and_some_credential() {
    let cfg = load(
        "[summaries.llm]\ndialect = \"vertex\"\nproject = \"example-project\"\nregion = \
         \"us-east5\"\nbearer_token_command = [\"gcloud\", \"auth\", \"print-access-token\"]\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("read");
    assert_eq!(llm.dialect, LlmDialect::Vertex);
    assert_eq!(
        llm.base_url,
        "https://us-east5-aiplatform.googleapis.com/v1"
    );
    assert_eq!(llm.api_key_file, None, "no key unless one is configured");

    let global = load(
        "[summaries.llm]\ndialect = \"vertex\"\nproject = \"p\"\nregion = \"global\"\n\
         bearer_token_file = \"/run/secrets/token\"\n",
    )
    .expect("valid");
    assert_eq!(
        global.summaries.llm.expect("read").base_url,
        "https://aiplatform.googleapis.com/v1"
    );

    for (missing, text) in [
        (
            "project",
            "[summaries.llm]\ndialect = \"vertex\"\nregion = \"global\"\nbearer_token_file = \"/t\"\n",
        ),
        (
            "region",
            "[summaries.llm]\ndialect = \"vertex\"\nproject = \"p\"\nbearer_token_file = \"/t\"\n",
        ),
        (
            "credential",
            "[summaries.llm]\ndialect = \"vertex\"\nproject = \"p\"\nregion = \"global\"\n",
        ),
    ] {
        let err = load(text).expect_err(missing);
        assert!(matches!(err, ConfigError::Missing(_)), "{missing}: {err}");
    }

    // A gateway that authenticates by client certificate alone needs nothing else.
    let mtls = load(
        "[summaries.llm]\ndialect = \"vertex\"\nproject = \"p\"\nregion = \"global\"\n\
         base_url = \"https://gateway.example/v1\"\nclient_identity_file = \"/etc/identity.pem\"\n\
         ca_bundle_file = \"/etc/private-root.pem\"\n\
         [summaries.llm.extra_headers]\nX-Client-Name = \"vibe-talk\"\n",
    )
    .expect("valid");
    let llm = mtls.summaries.llm.expect("read");
    assert_eq!(llm.base_url, "https://gateway.example/v1");
    assert_eq!(
        llm.extra_headers.get("x-client-name").map(String::as_str),
        Some("vibe-talk"),
        "header names are lowercased"
    );
}

#[test]
fn settings_that_cannot_work_together_or_at_all_are_refused() {
    let key = "api_key_file = \"/run/secrets/k\"";
    let vertex = "dialect = \"vertex\"\nproject = \"p\"\nregion = \"global\"";
    for (field, text) in [
        ("summaries.llm.project", format!("{key}\nproject = \"p\"")),
        (
            "summaries.llm.bearer_token_command",
            format!(
                "{vertex}\nbearer_token_file = \"/t\"\nbearer_token_command = [\"gcloud\"]"
            ),
        ),
        (
            "summaries.llm.bearer_token_command",
            format!("{vertex}\nbearer_token_command = []"),
        ),
        ("summaries.llm.api_key_file", "api_key_file = \"secrets/k\"".to_owned()),
        (
            "summaries.llm.base_url",
            format!("{key}\nbase_url = \"http://models.example\""),
        ),
        (
            "summaries.llm.base_url",
            format!("{key}\nbase_url = \"https://user:pass@models.example\""),
        ),
        (
            "summaries.llm.base_url",
            format!("{key}\nbase_url = \"not a url\""),
        ),
        ("summaries.llm.model", format!("{key}\nmodel = \"../../admin\"")),
        (
            "summaries.llm.region",
            "dialect = \"vertex\"\nproject = \"p\"\nbearer_token_file = \"/t\"\nregion = \"us/../x\""
                .to_owned(),
        ),
        (
            "summaries.llm.extra_headers",
            format!("{key}\n[summaries.llm.extra_headers]\nx-api-key = \"smuggled\""),
        ),
        (
            "summaries.llm.extra_headers",
            format!("{key}\n[summaries.llm.extra_headers]\nAuthorization = \"Bearer x\""),
        ),
        ("summaries.llm.max_tokens", format!("{key}\nmax_tokens = 0")),
        ("summaries.llm.timeout_secs", format!("{key}\ntimeout_secs = 0")),
        (
            "summaries.llm.requests_per_minute",
            format!("{key}\nrequests_per_minute = 0"),
        ),
        ("summaries.llm.burst", format!("{key}\nburst = 0")),
    ] {
        // `extra_headers` is a table, so it must come after every plain key of the section.
        let text = match text.split_once("\n[") {
            Some((keys, table)) => format!("[summaries.llm]\n{keys}\n[{table}\n"),
            None => format!("[summaries.llm]\n{text}\n"),
        };
        assert_eq!(invalid_field(load(&text)), field, "{text}");
    }
    // Plain HTTP IS accepted to this machine: a local mock or a sidecar.
    let local = load(&format!(
        "[summaries.llm]\n{key}\nbase_url = \"http://127.0.0.1:18080/\""
    ))
    .expect("loopback http is fine");
    assert_eq!(
        local.summaries.llm.expect("read").base_url,
        "http://127.0.0.1:18080"
    );
}

#[test]
fn the_section_names_its_own_model_and_never_inherits_the_summaries_model() {
    // `summaries.model` was long documented as read by nothing, so it may hold a value from an
    // older summariser that no Messages API provider knows. Inheriting it would fail every call.
    let text = format!(
        "{BASE}\n[summaries.llm]\napi_key_file = \"/k\"\n",
        BASE = BASE.replace(
            "threshold_chars = 500",
            "threshold_chars = 500\nmodel = \"from-file\""
        )
    );
    let cfg = Config::from_toml_and_env(&text, &BTreeMap::new()).expect("valid");
    assert_eq!(cfg.summaries.llm.expect("read").model, DEFAULT_LLM_MODEL);
    let env = BTreeMap::from([(ENV_SUMMARY_MODEL.to_owned(), "from-env".to_owned())]);
    let cfg = Config::from_toml_and_env(&text, &env).expect("valid");
    assert_eq!(cfg.summaries.llm.expect("read").model, DEFAULT_LLM_MODEL);
    // The section's own model is the one used.
    let own = text.replace(
        "api_key_file = \"/k\"",
        "api_key_file = \"/k\"\nmodel = \"own\"",
    );
    let cfg = Config::from_toml_and_env(&own, &env).expect("valid");
    assert_eq!(cfg.summaries.llm.expect("read").model, "own");
}

#[test]
fn an_overlay_merges_table_by_table_and_replaces_what_it_names() {
    let overlay = r#"
[summaries]
target_chars = 120

[summaries.llm]
api_key_file = "/run/secrets/this-host-only"

[[channels]]
id = "222"
label = "this host's own"
"#;
    let merged =
        merge_overlays(BASE, &[("host.toml".to_owned(), overlay.to_owned())]).expect("merges");
    let cfg = Config::from_toml_and_env(&merged, &BTreeMap::new()).expect("valid");
    // A key the overlay sets in a table the base also has: merged, not replaced wholesale.
    assert_eq!(
        cfg.summaries.threshold_chars, 500,
        "the base's own key survives"
    );
    assert_eq!(cfg.summaries.target_chars, 120, "the overlay's key wins");
    assert!(
        cfg.summaries.llm.is_some(),
        "a subsection only the overlay has is added"
    );
    // An array is a value like any other: replaced, not appended to.
    assert_eq!(cfg.channels.len(), 1);
    assert_eq!(cfg.channels[0].id.as_str(), "222");
    // What the overlay does not mention is exactly as the base has it.
    assert_eq!(
        cfg.auth.read_token.expose(),
        "read-token-that-is-long-enough"
    );

    // Overlays apply in order, each over the last.
    let later = "[summaries]\ntarget_chars = 90\n".to_owned();
    let merged = merge_overlays(
        BASE,
        &[
            ("first.toml".to_owned(), overlay.to_owned()),
            ("second.toml".to_owned(), later),
        ],
    )
    .expect("merges");
    let cfg = Config::from_toml_and_env(&merged, &BTreeMap::new()).expect("valid");
    assert_eq!(cfg.summaries.target_chars, 90);
    assert!(cfg.summaries.llm.is_some());
}

#[test]
fn an_overlay_that_does_not_parse_is_reported_against_its_own_file() {
    let err = merge_overlays(BASE, &[("host.toml".to_owned(), "[summaries\n".to_owned())])
        .expect_err("not TOML");
    assert!(
        matches!(&err, ConfigError::Invalid { field, .. } if field.contains("host.toml")),
        "{err}"
    );
}

#[test]
fn layered_loading_reads_the_overlay_files_from_disk() {
    let dir = crate::testing::TempDir::new("config-overlay");
    let base = dir.path().join("shared.toml");
    let overlay = dir.path().join("this-host.toml");
    std::fs::write(&base, BASE).expect("write");
    std::fs::write(
        &overlay,
        "[summaries.llm]\ndialect = \"anthropic\"\napi_key_file = \"/run/secrets/k\"\n",
    )
    .expect("write");
    // The environment of the test process is read too, as `load` reads it; nothing in it can
    // name a summaries setting this test depends on, because none has an environment form.
    let cfg = Config::load_layered(Some(&base), std::slice::from_ref(&overlay)).expect("valid");
    assert_eq!(
        cfg.summaries.llm.expect("the overlay applied").dialect,
        LlmDialect::Anthropic
    );
    let cfg = Config::load_layered(Some(&base), &[]).expect("valid");
    assert_eq!(
        cfg.summaries.llm, None,
        "without the overlay the shared file has none"
    );
    let missing = dir.path().join("absent.toml");
    assert!(matches!(
        Config::load_layered(Some(&base), &[missing]),
        Err(ConfigError::Read { .. })
    ));
}

#[test]
fn an_overlay_that_names_the_llm_section_replaces_it_whole_and_inherits_no_key() {
    // The two-host case the overlay exists for: the shared file says anthropic with a key file,
    // and this host's overlay moves to a Vertex gateway. A key-by-key merge would have kept the
    // shared `api_key_file`, and the Anthropic key would have gone out as `x-api-key` to the
    // gateway on every call.
    let shared = format!(
        "{BASE}\n[summaries.llm]\ndialect = \"anthropic\"\n\
         api_key_file = \"/run/secrets/anthropic-api-key\"\nmax_tokens = 200\n"
    );
    let overlay = "[summaries.llm]\ndialect = \"vertex\"\n\
                   base_url = \"https://models.gateway.example/v1\"\nproject = \"my-project\"\n\
                   region = \"global\"\nclient_identity_file = \"/etc/vibe-talk/identity.pem\"\n";
    let merged = merge_overlays(
        &shared,
        &[("this-host.toml".to_owned(), overlay.to_owned())],
    )
    .expect("merges");
    let cfg = Config::from_toml_and_env(&merged, &BTreeMap::new()).expect("valid");
    let llm = cfg.summaries.llm.expect("the overlay's section");
    assert_eq!(llm.dialect, LlmDialect::Vertex);
    assert_eq!(
        llm.api_key_file, None,
        "the shared file's key was inherited by a section that never named one"
    );
    assert_eq!(
        llm.max_tokens, DEFAULT_LLM_MAX_TOKENS,
        "nothing of the shared section survives, not even what would have been harmless"
    );
    assert_eq!(llm.base_url, "https://models.gateway.example/v1");
    // Only that one table is taken whole: the rest of [summaries] still merges key by key.
    assert_eq!(cfg.summaries.threshold_chars, 500);

    // An overlay that writes PART of the section gets that part alone, and a part that cannot
    // stand alone is refused by name rather than quietly completed from the shared file.
    let merged = merge_overlays(
        &shared,
        &[(
            "this-host.toml".to_owned(),
            "[summaries.llm]\nmodel = \"claude-sonnet-4-5\"\n".to_owned(),
        )],
    )
    .expect("merges");
    let err = Config::from_toml_and_env(&merged, &BTreeMap::new()).expect_err("no key file");
    assert!(
        matches!(&err, ConfigError::Missing(what) if what.contains("api_key_file")),
        "{err}"
    );

    // ...and an overlay that does not mention the section leaves the shared one exactly as it is.
    let merged = merge_overlays(
        &shared,
        &[(
            "this-host.toml".to_owned(),
            "[summaries]\ntarget_chars = 120\n".to_owned(),
        )],
    )
    .expect("merges");
    let llm = Config::from_toml_and_env(&merged, &BTreeMap::new())
        .expect("valid")
        .summaries
        .llm
        .expect("the shared section");
    assert_eq!(llm.dialect, LlmDialect::Anthropic);
    assert_eq!(llm.max_tokens, 200);
}

#[test]
fn a_mistake_in_any_layer_is_reported_against_that_file_at_its_own_line() {
    // A value of the wrong type in an overlay: named, with the overlay's own line, not a line of
    // the merged text nobody has seen.
    let err = merge_overlays(
        BASE,
        &[(
            "this-host.toml".to_owned(),
            "# this host\n\n[summaries]\ntarget_chars = \"wide\"\n".to_owned(),
        )],
    )
    .expect_err("a string where a number goes");
    let ConfigError::Invalid { field, detail } = &err else {
        panic!("expected the overlay to be named: {err}");
    };
    assert!(field.contains("this-host.toml"), "{field}");
    assert!(detail.contains("line 4"), "{detail}");

    // An unknown key in an overlay is caught the same way.
    let err = merge_overlays(
        BASE,
        &[(
            "this-host.toml".to_owned(),
            "[summaries.llm]\napi_key_flie = \"/k\"\n".to_owned(),
        )],
    )
    .expect_err("a misspelt key");
    assert!(err.to_string().contains("api_key_flie"), "{err}");

    // And one in the base keeps the base's own line, though an overlay is in use.
    let broken = BASE.replace("threshold_chars = 500", "threshold_chars = \"many\"");
    let line = broken
        .lines()
        .position(|text| text.contains("\"many\""))
        .expect("the broken line")
        + 1;
    let err = merge_overlays(
        &broken,
        &[(
            "this-host.toml".to_owned(),
            "[summaries]\ntarget_chars = 120\n".to_owned(),
        )],
    )
    .expect_err("the base is broken");
    assert!(
        matches!(&err, ConfigError::Parse(_)) && err.to_string().contains(&format!("line {line}")),
        "{err}"
    );
}

#[test]
fn an_extra_header_named_like_a_credential_is_refused_and_its_value_never_repeated() {
    for name in [
        "cookie",
        "proxy-authorization",
        "x-goog-api-key",
        "x-auth-token",
        "x-client-secret",
        "X-Session-Id",
    ] {
        let text = format!(
            "[summaries.llm]\napi_key_file = \"/k\"\n[summaries.llm.extra_headers]\n\"{name}\" = \"hunter2-value\"\n"
        );
        let err = load(&text).expect_err(name);
        let said = err.to_string();
        assert!(
            said.contains("summaries.llm.extra_headers"),
            "{name}: {said}"
        );
        assert!(
            !said.contains("hunter2-value"),
            "{name}: the value was repeated: {said}"
        );
    }
    // A header that only identifies the caller is fine.
    let cfg = load(
        "[summaries.llm]\napi_key_file = \"/k\"\n[summaries.llm.extra_headers]\nx-client-name = \"vibe-talk\"\n",
    )
    .expect("valid");
    assert_eq!(
        cfg.summaries.llm.expect("read").extra_headers["x-client-name"],
        "vibe-talk"
    );
}

#[test]
fn a_meta_gateway_section_takes_its_own_defaults_and_no_other() {
    // `#1027 vibe-talk-spark-summarizer`. No default gateway and no default model: both are
    // named here, and the only credential is the client identity.
    let cfg = load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"test-gateway-model\"\n\
         client_identity_file = \"/run/secrets/identity.pem\"\n\
         ca_bundle_file = \"/run/secrets/ca.pem\"\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("the section is read");
    assert_eq!(llm.backend, LlmBackend::MetaGateway);
    assert_eq!(llm.base_url, "https://models.gateway.example/v1");
    assert_eq!(llm.model, "test-gateway-model");
    assert_eq!(llm.reasoning_effort, ReasoningEffort::DEFAULT);
    assert_eq!(llm.max_tokens, DEFAULT_META_GATEWAY_MAX_TOKENS);
    assert_eq!(llm.timeout_secs, DEFAULT_LLM_TIMEOUT_SECS);
    assert_eq!(llm.requests_per_minute, DEFAULT_LLM_REQUESTS_PER_MINUTE);
    assert_eq!(llm.burst, DEFAULT_LLM_BURST);
    assert_eq!(llm.project, None);
    assert_eq!(llm.region, None);
    assert_eq!(llm.api_key_file, None);
    assert_eq!(llm.bearer_token_file, None);
    assert_eq!(llm.bearer_token_command, None);
    assert_eq!(
        llm.client_identity_file.as_deref(),
        Some(Path::new("/run/secrets/identity.pem"))
    );
    // An effort and a budget of its own are taken as written.
    let cfg = load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"test-gateway-model\"\n\
         reasoning_effort = \"minimal\"\nmax_tokens = 512\n\
         client_identity_file = \"/run/secrets/identity.pem\"\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("read");
    assert_eq!(llm.reasoning_effort, ReasoningEffort::Minimal);
    assert_eq!(llm.max_tokens, 512);
    // …or no effort field at all, for a gateway model that refuses one.
    let cfg = load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"test-gateway-model\"\n\
         reasoning_effort = \"off\"\nclient_identity_file = \"/run/secrets/identity.pem\"\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("read");
    assert_eq!(llm.reasoning_effort, ReasoningEffort::Off);
    assert_eq!(llm.reasoning_effort.sent(), None);
    // …and the backend the section always meant still says so in so many words, with the
    // Messages defaults an existing deployment already runs on.
    let cfg =
        load("[summaries.llm]\nbackend = \"messages_api\"\napi_key_file = \"/run/secrets/k\"\n")
            .expect("valid");
    let llm = cfg.summaries.llm.expect("read");
    assert_eq!(llm.backend, LlmBackend::MessagesApi);
    assert_eq!(llm.dialect, LlmDialect::Anthropic);
    assert_eq!(llm.model, DEFAULT_LLM_MODEL);
    assert_eq!(llm.max_tokens, DEFAULT_LLM_MAX_TOKENS);
}

#[test]
fn each_llm_backend_refuses_the_others_keys_and_the_gateway_has_no_defaults_to_guess() {
    let gateway = "backend = \"meta_gateway\"\nbase_url = \"https://models.gateway.example/v1\"\n\
                   model = \"test-gateway-model\"\n\
                   client_identity_file = \"/run/secrets/identity.pem\"";
    for (field, text) in [
        (
            "summaries.llm.dialect",
            format!("{gateway}\ndialect = \"vertex\""),
        ),
        (
            "summaries.llm.api_key_file",
            format!("{gateway}\napi_key_file = \"/run/secrets/k\""),
        ),
        (
            "summaries.llm.project",
            format!("{gateway}\nproject = \"p\""),
        ),
        (
            "summaries.llm.bearer_token_file",
            format!("{gateway}\nbearer_token_file = \"/t\""),
        ),
        (
            "summaries.llm.reasoning_effort",
            "api_key_file = \"/run/secrets/k\"\nreasoning_effort = \"low\"".to_owned(),
        ),
    ] {
        assert_eq!(
            invalid_field(load(&format!("[summaries.llm]\n{text}\n"))),
            field,
            "{text}"
        );
    }
    for (setting, text) in [
        (
            "summaries.llm.base_url",
            "backend = \"meta_gateway\"\nmodel = \"test-gateway-model\"\n\
             client_identity_file = \"/run/secrets/identity.pem\"",
        ),
        (
            "summaries.llm.model",
            "backend = \"meta_gateway\"\nbase_url = \"https://models.gateway.example/v1\"\n\
             client_identity_file = \"/run/secrets/identity.pem\"",
        ),
        (
            "summaries.llm.client_identity_file",
            "backend = \"meta_gateway\"\nbase_url = \"https://models.gateway.example/v1\"\n\
             model = \"test-gateway-model\"",
        ),
    ] {
        let err = load(&format!("[summaries.llm]\n{text}\n")).expect_err(setting);
        assert!(
            matches!(&err, ConfigError::Missing(what) if what.contains(setting)),
            "{setting}: {err}"
        );
    }
}

#[test]
fn per_kind_models_fall_back_to_the_section_model() {
    // `#1324 per-kind-summarizer-model`.
    let cfg = load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"base-model\"\n\
         client_identity_file = \"/run/secrets/identity.pem\"\n\
         [summaries.llm.models]\nmessage = \"message-model\"\nside_agent = \"agent-model\"\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("read");
    assert_eq!(
        llm.model_for(crate::config::SummaryKind::Message),
        "message-model"
    );
    assert_eq!(
        llm.model_for(crate::config::SummaryKind::ThreadName),
        "base-model"
    );
    assert_eq!(
        llm.model_for(crate::config::SummaryKind::Digest),
        "base-model"
    );
    assert_eq!(
        llm.model_for(crate::config::SummaryKind::SideAgent),
        "agent-model"
    );
    let segment = llm.models_segment().expect("overrides named");
    assert!(segment.contains("message=message-model"), "{segment}");
    assert!(segment.contains("thread_name=base-model"), "{segment}");
    // No table at all: every kind is the section model and no segment is added.
    let cfg = load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"base-model\"\n\
         client_identity_file = \"/run/secrets/identity.pem\"\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("read");
    assert_eq!(llm.models_segment(), None);
    // An unknown kind and a malformed model are refused at load.
    assert!(load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"base-model\"\n\
         client_identity_file = \"/run/secrets/identity.pem\"\n\
         [summaries.llm.models]\nweekly = \"x\"\n",
    )
    .is_err());
    assert!(load(
        "[summaries.llm]\nbackend = \"meta_gateway\"\n\
         base_url = \"https://models.gateway.example/v1\"\nmodel = \"base-model\"\n\
         client_identity_file = \"/run/secrets/identity.pem\"\n\
         [summaries.llm.models]\nmessage = \"bad model!\"\n",
    )
    .is_err());
}

#[test]
fn a_claude_session_section_takes_its_defaults() {
    // `#1331 claude-session-summarizer`.
    let cfg = load("[summaries.llm]\nbackend = \"claude_session\"\n").expect("valid");
    let llm = cfg.summaries.llm.expect("the section is read");
    assert_eq!(llm.backend, LlmBackend::ClaudeSession);
    assert_eq!(llm.model, DEFAULT_CLAUDE_SESSION_MODEL);
    assert_eq!(llm.claude_program, "claude");
    assert_eq!(llm.pool_size, DEFAULT_CLAUDE_POOL_SIZE);
    assert_eq!(llm.recycle_turns, DEFAULT_CLAUDE_RECYCLE_TURNS);
    assert_eq!(llm.recycle_tokens, DEFAULT_CLAUDE_RECYCLE_TOKENS);
}

#[test]
fn claude_session_keys_are_refused_on_other_backends_and_vice_versa() {
    assert_eq!(
        invalid_field(load(
            "[summaries.llm]\napi_key_file = \"/k\"\npool_size = 2\n"
        )),
        "summaries.llm.pool_size"
    );
    assert_eq!(
        invalid_field(load(
            "[summaries.llm]\nbackend = \"claude_session\"\nbase_url = \"https://example.com\"\n"
        )),
        "summaries.llm.base_url"
    );
    assert_eq!(
        invalid_field(load(
            "[summaries.llm]\nbackend = \"claude_session\"\npool_size = 3\n"
        )),
        "summaries.llm.pool_size"
    );
}

#[test]
fn a_muse_exec_section_names_its_model_and_takes_harness_defaults() {
    // `#2964 vibe-talk-summariser-gateway-403`: red on the tree before the backend
    // existed, where `muse_exec` was not a backend a section could name at all.
    let cfg = load(
        "[summaries.llm]\nbackend = \"muse_exec\"\nmodel = \"small-muse-model\"\n\
         reasoning_effort = \"minimal\"\n[summaries.llm.models]\n\
         message = [\"small-muse-model\", \"stable-muse-model\"]\n",
    )
    .expect("valid");
    let llm = cfg.summaries.llm.expect("the section is read");
    assert_eq!(llm.backend, LlmBackend::MuseExec);
    assert_eq!(llm.backend.as_str(), "muse_exec");
    assert_eq!(llm.muse_program, "muse");
    assert_eq!(llm.pool_size, DEFAULT_MUSE_POOL_SIZE);
    assert_eq!(llm.reasoning_effort, ReasoningEffort::Minimal);
    assert_eq!(
        llm.chain_for(crate::config::SummaryKind::Message),
        vec![
            "small-muse-model".to_owned(),
            "stable-muse-model".to_owned()
        ]
    );
    // No model name is built in: a preview checkpoint is a deployment's choice,
    // and a section that names none must say so rather than ask a default.
    assert!(matches!(
        load("[summaries.llm]\nbackend = \"muse_exec\"\n"),
        Err(ConfigError::Missing(message)) if message.contains("summaries.llm.model")
    ));
}

#[test]
fn muse_exec_keys_are_refused_on_other_backends_and_vice_versa() {
    // `#2964 vibe-talk-summariser-gateway-403`.
    for (section, field) in [
        (
            "[summaries.llm]\napi_key_file = \"/k\"\nmuse_program = \"muse\"\n",
            "summaries.llm.muse_program",
        ),
        (
            "[summaries.llm]\nbackend = \"muse_exec\"\nmodel = \"m\"\n\
             client_identity_file = \"/identity.pem\"\n",
            "summaries.llm.client_identity_file",
        ),
        (
            "[summaries.llm]\nbackend = \"muse_exec\"\nmodel = \"m\"\nmax_tokens = 512\n",
            "summaries.llm.max_tokens",
        ),
        (
            "[summaries.llm]\nbackend = \"muse_exec\"\nmodel = \"m\"\nrecycle_turns = 10\n",
            "summaries.llm.recycle_turns",
        ),
        (
            "[summaries.llm]\nbackend = \"muse_exec\"\nmodel = \"m\"\npool_size = 5\n",
            "summaries.llm.pool_size",
        ),
        (
            "[summaries.llm]\nbackend = \"claude_session\"\nmuse_program = \"muse\"\n",
            "summaries.llm.muse_program",
        ),
    ] {
        assert_eq!(invalid_field(load(section)), field, "{section}");
    }
}

#[test]
fn model_chains_read_strings_and_lists_and_keep_order() {
    // `#1564`: a single string is a one-element chain; a list keeps its order.
    let single = load(
        "[summaries.llm]\napi_key_file = \"/k\"\n[summaries.llm.models]\nmessage = \"only-model\"\n",
    )
    .expect("valid");
    let llm = single.summaries.llm.expect("read");
    assert_eq!(
        llm.chain_for(crate::config::SummaryKind::Message),
        vec!["only-model".to_owned()]
    );
    let chained = load(
        "[summaries.llm]\napi_key_file = \"/k\"\n[summaries.llm.models]\n\
         message = [\"small-elk-internal\", \"muse-spark-1.4-internal\"]\n",
    )
    .expect("valid");
    let llm = chained.summaries.llm.expect("read");
    assert_eq!(
        llm.chain_for(crate::config::SummaryKind::Message),
        vec![
            "small-elk-internal".to_owned(),
            "muse-spark-1.4-internal".to_owned()
        ]
    );
    assert_eq!(
        llm.model_for(crate::config::SummaryKind::Message),
        "small-elk-internal"
    );
    // The cache segment renders the configured chain; a one-element chain is byte-identical
    // to the pre-chain form.
    assert!(llm
        .models_segment()
        .expect("segment")
        .contains("message=small-elk-internal>muse-spark-1.4-internal"));
    // An empty chain names nothing and is refused.
    assert!(
        load("[summaries.llm]\napi_key_file = \"/k\"\n[summaries.llm.models]\nmessage = []\n")
            .is_err()
    );
}

#[test]
fn multi_harness_backends_parse_in_order_with_cheapest_defaults() {
    let cfg = load(
        "[summaries.llm]\n\
         fallback_cooldown_seconds = 180\n\
         requests_per_minute = 7\n\
         burst = 2\n\
         [[summaries.llm.backends]]\n\
         backend = \"claude_session\"\n\
         [[summaries.llm.backends]]\n\
         backend = \"codex_session\"\n",
    )
    .expect("valid multi-harness failover config");
    let llm = cfg.summaries.llm.expect("llm configured");
    assert_eq!(llm.backends.len(), 2);
    assert_eq!(llm.backends[0].backend, LlmBackend::ClaudeSession);
    assert_eq!(llm.backends[0].model, DEFAULT_CLAUDE_SESSION_MODEL);
    assert_eq!(llm.backends[0].requests_per_minute, 7);
    assert_eq!(llm.backends[0].burst, 2);
    assert_eq!(llm.backends[1].backend, LlmBackend::CodexSession);
    assert_eq!(llm.backends[1].model, DEFAULT_CODEX_SESSION_MODEL);
    assert_eq!(llm.backends[1].requests_per_minute, 7);
    assert_eq!(llm.backends[1].burst, 2);
    assert_eq!(llm.fallback_cooldown_seconds, 180);
    assert_eq!(llm.backends[1].fallback_cooldown_seconds, 180);
}

#[test]
fn gemini_api_parses_standalone_and_in_three_provider_failover_chain() {
    let solo = load(
        "[summaries.llm]\n\
         backend = \"gemini_api\"\n\
         api_key_file = \"/run/secrets/gemini-key\"\n",
    )
    .expect("valid standalone gemini_api config");
    let llm = solo.summaries.llm.expect("llm configured");
    assert_eq!(llm.backend, LlmBackend::GeminiApi);
    assert_eq!(llm.model, DEFAULT_GEMINI_API_MODEL);
    assert_eq!(llm.base_url, DEFAULT_GEMINI_BASE_URL);

    // Missing api_key_file is refused.
    assert!(load("[summaries.llm]\nbackend = \"gemini_api\"\n").is_err());

    // URL userinfo (including password-only) is refused before logging.
    assert!(load(
        "[summaries.llm]\n\
         backend = \"gemini_api\"\n\
         api_key_file = \"/run/secrets/gemini-key\"\n\
         base_url = \"https://:secret@generativelanguage.googleapis.com/v1beta\"\n",
    )
    .is_err());

    // Three-provider failover chain: Codex -> Claude -> Gemini API.
    let chain = load(
        "[summaries.llm]\n\
         requests_per_minute = 15\n\
         [[summaries.llm.backends]]\n\
         backend = \"codex_session\"\n\
         [[summaries.llm.backends]]\n\
         backend = \"claude_session\"\n\
         [[summaries.llm.backends]]\n\
         backend = \"gemini_api\"\n\
         api_key_file = \"/run/secrets/gemini-key\"\n",
    )
    .expect("valid three-provider failover config");
    let chain_llm = chain.summaries.llm.expect("llm configured");
    assert_eq!(chain_llm.backends.len(), 3);
    assert_eq!(chain_llm.backends[0].backend, LlmBackend::CodexSession);
    assert_eq!(chain_llm.backends[1].backend, LlmBackend::ClaudeSession);
    assert_eq!(chain_llm.backends[2].backend, LlmBackend::GeminiApi);
    assert_eq!(chain_llm.backends[2].model, DEFAULT_GEMINI_API_MODEL);
}
