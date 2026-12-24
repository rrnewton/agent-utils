//! Project config (`local-ci-hub.toml`): the committed example loads
//! verbatim, Python-edition defaults and refusals hold, and the
//! binary's read side runs from a TOML config end to end.

use local_ci_hub::project_config::ProjectConfig;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn example_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("local-ci-hub.example.toml")
}

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_COUNT", "2")
        .env("GIT_CONFIG_KEY_0", "user.email")
        .env("GIT_CONFIG_VALUE_0", "t@example.com")
        .env("GIT_CONFIG_KEY_1", "user.name")
        .env("GIT_CONFIG_VALUE_1", "t")
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} failed");
}

fn hub(args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .args(args)
        .output()
        .expect("binary runs")
}

#[test]
fn example_config_loads_verbatim() {
    let config = ProjectConfig::load(&example_path()).expect("example config loads");
    assert!(config.loaded);
    assert_eq!(config.name, "example");
    assert_eq!(config.team, "team");
    assert_eq!(config.validate_command, vec!["make", "validate"]);
    assert_eq!(config.admission_slots, 2);
    assert_eq!(config.publish, "none");
    assert_eq!(config.provider, "none");
    assert_eq!(config.qualifying, vec!["local-ledger-pass"]);
    assert!(config.require_full_evidence);
    assert!(config.ledger_dir_explicit);
    assert!(config.ledger_dir.ends_with("ci-ledger"));
    assert!(config.counted_repos.is_empty());
}

#[test]
fn python_fixture_shape_parses() {
    // The shape py/tests/test_local_ci_hub.py writes for its toy repo,
    // including the inline location table.
    let text = "[project]\nname=\"toy\"\n[validate]\n\
        command=[\"/bin/sh\",\"-c\",\"true\"]\nadmission_slots=2\n\
        [ledger]\nteam=\"toy\"\npublish=\"none\"\nlocation={path=\"ci-ledger\"}\n\
        [remote]\nprovider=\"none\"\n\
        [receipt]\nqualifying=[\"local-ledger-pass\"]\nrequire_full_evidence=false\n\
        [land]\nstate_dir=\"ignored/local-ci-hub\"\n";
    let config = ProjectConfig::from_toml(text, Path::new("/proj")).expect("fixture parses");
    assert_eq!(config.name, "toy");
    assert_eq!(config.team, "toy");
    assert_eq!(config.ledger_dir, Path::new("/proj/ci-ledger"));
    assert!(!config.require_full_evidence);
    assert_eq!(config.state_dir, Path::new("/proj/ignored/local-ci-hub"));
    assert_eq!(config.producer, "local-ci-hub");
    assert_eq!(config.admission_kinds, vec!["host-limits-live"]);
}

#[test]
fn counted_repo_set_unions_aliases_and_repo() {
    let text = "[project]\nrepo=\"main-repo\"\n\
        [ledger]\ncounted_repos=[\"counted\"]\nrepo_aliases=[\"alias\"]\nrepo=\"ledger-repo\"\n";
    let config = ProjectConfig::from_toml(text, Path::new("/proj")).expect("parses");
    // [project] repo wins over [ledger] repo, as in the Python loader.
    assert_eq!(config.repo.as_deref(), Some("main-repo"));
    let set = config.counted_repo_set();
    assert_eq!(
        set.iter().map(String::as_str).collect::<Vec<_>>(),
        vec!["alias", "counted", "main-repo"]
    );
    let bare = ProjectConfig::from_toml("", Path::new("/proj")).expect("empty parses");
    assert!(bare.counted_repo_set().is_empty());
}

#[test]
fn empty_document_keeps_python_defaults() {
    let config = ProjectConfig::from_toml("", Path::new("/proj")).expect("empty parses");
    assert_eq!(config.name, "example");
    assert_eq!(config.validate_command, vec!["make", "validate"]);
    assert_eq!(config.admission_slots, 2);
    assert_eq!(config.team, "team");
    assert_eq!(config.ledger_dir, Path::new("/proj/ci-ledger"));
    assert!(!config.ledger_dir_explicit);
    assert_eq!(config.qualifying, vec!["local-ledger-pass"]);
}

#[test]
fn refusals_are_named() {
    let root = Path::new("/proj");
    let unknown =
        ProjectConfig::from_toml("[bogus]\nx=1\n", root).expect_err("unknown section must refuse");
    assert!(unknown.contains("invalid project config"), "{unknown}");
    let unknown_key = ProjectConfig::from_toml("[project]\nsurprise=1\n", root)
        .expect_err("unknown key must refuse");
    assert!(
        unknown_key.contains("invalid project config"),
        "{unknown_key}"
    );
    let bad_rule = ProjectConfig::from_toml("[receipt]\nqualifying=[\"magic\"]\n", root)
        .expect_err("unknown qualifying rule must refuse");
    assert!(bad_rule.contains("unknown qualifying rules"), "{bad_rule}");
    let remote = ProjectConfig::from_toml("[receipt]\nqualifying=[\"remote-pass\"]\n", root)
        .expect_err("remote-pass without provider must refuse");
    assert!(remote.contains("remote.provider is none"), "{remote}");
    let digest = ProjectConfig::from_toml("[receipt]\ndigest_command=[\"sha256sum\"]\n", root)
        .expect_err("delegated digest must refuse");
    assert!(digest.contains("digest_command is refused"), "{digest}");
}

#[test]
fn discovery_order_matches_python() {
    let base = std::env::temp_dir().join(format!(
        "local-ci-hub-discover-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("ci")).unwrap();
    assert_eq!(ProjectConfig::discover(&base), None);
    std::fs::write(base.join("ci/local-ci-hub.toml"), "").unwrap();
    assert_eq!(
        ProjectConfig::discover(&base),
        Some(base.join("ci/local-ci-hub.toml"))
    );
    std::fs::write(base.join("local-ci-hub.toml"), "").unwrap();
    assert_eq!(
        ProjectConfig::discover(&base),
        Some(base.join("local-ci-hub.toml")),
        "the root file wins over ci/, as in the Python loader"
    );
    let _ = std::fs::remove_dir_all(&base);
}

fn qualifying_row(commit: &str) -> String {
    format!(
        "{{\"run_id\":\"run-1\",\"commit\":\"{commit}\",\"commit_anchored\":true,\"tree_dirty\":false,\
         \"profile\":\"full\",\"selection_mode\":\"full\",\"result\":\"pass\",\"schema_version\":5,\
         \"failures\":0,\"executed_tests\":10,\"passed_tests\":10,\"filtered_tests\":0,\
         \"gates_run\":5,\"gates_expected\":5,\"checks\":5,\"host\":\"host-1\",\
         \"finished_at\":\"2026-11-01T00:01:00Z\",\"base_sha\":\"{commit}\",\"base_tree\":\"{commit}\",\
         \"coverage\":{{\"planned_test_nodes\":3,\"executed_test_nodes\":3,\"zero_executed_nodes\":[],\"absent_nodes\":[]}}}}"
    )
}

#[test]
fn toml_config_drives_receipt_verify_end_to_end() {
    let repo = std::env::temp_dir().join(format!(
        "local-ci-hub-toml-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("ledger/team-a/host-1")).unwrap();
    git(&repo, &["init", "-q", "-b", "main", "."]);
    let commit = "a".repeat(40);
    let line = [
        "{\"schema\":\"validate-ledger/v1\",\"event_id\":\"e1\",\"event_type\":\"run.result\",",
        "\"emitted_at\":\"2026-11-01T00:01:00Z\",\"team\":\"team-a\",\"host\":\"host-1\",\"run_id\":\"run-1\",",
        "\"producer\":{\"source\":\"observed\",\"tool\":\"fixture\",\"tool_version\":\"1\"},",
        "\"commit\":\"",
        commit.as_str(),
        "\",\"outcome\":\"pass\",\"legacy_row\":",
        qualifying_row(&commit).as_str(),
        "}",
    ]
    .concat();
    std::fs::write(
        repo.join("ledger/team-a/host-1/2026-11.jsonl"),
        format!("{line}\n"),
    )
    .unwrap();
    // The project config steers --repo through its explicit ledger
    // location; no --repo flag is passed below.
    std::fs::write(
        repo.join("local-ci-hub.toml"),
        "[project]\nname=\"toy\"\n[ledger]\nteam=\"team-a\"\nlocation={path=\".\"}\n",
    )
    .unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "toy: ledger"]);

    let config_arg = format!("--config={}", repo.join("local-ci-hub.toml").display());
    let out = hub(&[
        config_arg.clone(),
        "receipt".into(),
        "verify".into(),
        commit.clone(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.starts_with("qualified: "), "{text}");

    let missing = "b".repeat(40);
    let out = hub(&[config_arg, "receipt".into(), "verify".into(), missing]);
    assert_eq!(out.status.code(), Some(2), "no-result exits 2");

    let out = hub(&["quickstart".into()]);
    assert_eq!(out.status.code(), Some(0));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("receipt verify HEAD"), "{text}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn commit_verdict_labels_never_call_a_targeted_pass() {
    let repo = std::env::temp_dir().join(format!(
        "local-ci-hub-cv-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("ledger/team-a/host-1")).unwrap();
    git(&repo, &["init", "-q", "-b", "main", "."]);
    let whole_commit = "a".repeat(40);
    let targeted_commit = "b".repeat(40);
    let envelope = |id: &str, commit: &str, legacy: String| {
        [
            "{\"schema\":\"validate-ledger/v1\",\"event_id\":\"",
            id,
            "\",\"event_type\":\"run.result\",",
            "\"emitted_at\":\"2026-11-01T00:01:00Z\",\"team\":\"team-a\",\"host\":\"host-1\",\"run_id\":\"run-1\",",
            "\"producer\":{\"source\":\"observed\",\"tool\":\"fixture\",\"tool_version\":\"1\"},",
            "\"commit\":\"",
            commit,
            "\",\"outcome\":\"pass\",\"legacy_row\":",
            legacy.as_str(),
            "}",
        ]
        .concat()
    };
    let targeted_legacy = qualifying_row(&targeted_commit)
        .replace("\"profile\":\"full\"", "\"profile\":\"only-portable\"")
        .replace("\"selection_mode\":\"full\"", "\"selection_mode\":\"only\"");
    let lines = format!(
        "{}\n{}\n",
        envelope("e1", &whole_commit, qualifying_row(&whole_commit)),
        envelope("e2", &targeted_commit, targeted_legacy),
    );
    std::fs::write(repo.join("ledger/team-a/host-1/2026-11.jsonl"), lines).unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "toy: ledger"]);
    let repo_arg = format!("--repo={}", repo.display());

    // Whole pass: PASS, exit 0.
    let out = hub(&[
        repo_arg.clone(),
        "ledger".into(),
        "commit-verdict".into(),
        whole_commit[..12].to_owned(),
    ]);
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.starts_with("PASS"), "{text}");
    assert!(text.contains("whole=1"), "{text}");

    // Targeted pass: TARGETED-ONLY, exit 4, never PASS.
    let out = hub(&[
        repo_arg.clone(),
        "ledger".into(),
        "commit-verdict".into(),
        targeted_commit.clone(),
    ]);
    assert_eq!(out.status.code(), Some(4));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.starts_with("TARGETED-ONLY"), "{text}");

    // Unknown id: NO-VERDICT, exit 3, and it outranks a PASS beside it.
    let out = hub(&[
        repo_arg,
        "ledger".into(),
        "commit-verdict".into(),
        whole_commit[..12].to_owned(),
        "c".repeat(40),
    ]);
    assert_eq!(out.status.code(), Some(3));
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("NO-VERDICT"), "{text}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn green_hours_measures_a_toy_history() {
    let repo = std::env::temp_dir().join(format!(
        "local-ci-hub-gh-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    let _ = std::fs::remove_dir_all(&repo);
    std::fs::create_dir_all(repo.join("runs")).unwrap();
    std::fs::create_dir_all(repo.join("artifacts")).unwrap();
    let git_at = |args: &[&str], when: &str| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .env("GIT_AUTHOR_DATE", when)
            .env("GIT_COMMITTER_DATE", when)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .status()
            .expect("git runs");
        assert!(status.success(), "git {args:?} failed");
    };
    git_at(
        &["init", "-q", "-b", "main", "."],
        "2026-10-29T00:00:00+00:00",
    );
    let times = [
        "2026-10-29T00:00:00+00:00",
        "2026-10-29T06:00:00+00:00",
        "2026-10-29T12:00:00+00:00",
    ];
    let mut shas: Vec<String> = Vec::new();
    for (index, when) in times.iter().enumerate() {
        std::fs::write(repo.join("f.txt"), format!("{index}\n")).unwrap();
        git_at(&["add", "f.txt"], when);
        git_at(&["commit", "-q", "-m", &format!("c{index}")], when);
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .expect("rev-parse");
        shas.push(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    git_at(
        &["update-ref", "refs/remotes/origin/main", shas[2].as_str()],
        times[2],
    );
    let run = |name: &str, target: &str, status: &str, finished: &str| {
        std::fs::write(
            repo.join(format!("runs/{name}.json")),
            format!(
                "{{\"kind\":\"validate\",\"selection_mode\":\"full\",\"target\":\"{target}\",\
                 \"final_validate_status\":\"{status}\",\"finished_at\":\"{finished}\",\
                 \"started_at\":\"{finished}\"}}"
            ),
        )
        .unwrap();
    };
    run("r-pass", &shas[0], "PASSED", "2026-10-29T02:00:00Z");
    run("r-fail", &shas[2], "FAILED", "2026-10-29T13:00:00Z");
    std::fs::write(
        repo.join("local-ci-hub.toml"),
        "[project]\nname=\"toy\"\n[metrics]\nruns_dir=\"runs\"\nartifacts_dir=\"artifacts\"\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .current_dir(&repo)
        .args([
            "metrics",
            "green-hours",
            "--from",
            "2026-10-29T00:00:00Z",
            "--to",
            "2026-10-29T20:00:00Z",
        ])
        .output()
        .expect("binary runs");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("green_hours=6.00"), "{text}");
    assert!(text.contains("red_hours=8.00"), "{text}");
    assert!(text.contains("unknown_hours=6.00"), "{text}");
    assert!(text.contains("current_streak: state=RED"), "{text}");
    let _ = std::fs::remove_dir_all(&repo);
}

#[test]
fn green_time_renders_from_a_toy_store() {
    let dir = std::env::temp_dir().join(format!(
        "local-ci-hub-gt-cli-{}",
        std::process::id()
            ^ (std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u32)
                .unwrap_or(0))
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("store")).unwrap();
    let a = "a".repeat(40);
    let b = "b".repeat(40);
    std::fs::write(
        dir.join("store/gha-runs.csv"),
        format!(
            "repo,run_id,run_attempt,workflow_id,workflow_name,event,head_branch,head_sha,pull_requests,status,conclusion,created_at,run_started_at,updated_at,queue_s,run_s,html_url,display_title,runner_s,jobs_n,jobs_src\n\
             owner/repo,1,1,1,CI,push,main,{a},,completed,success,2026-11-01T00:00:00Z,2026-11-01T00:00:00Z,2026-11-01T01:00:00Z,0,0,,t,,,\n\
             owner/repo,2,1,1,CI,push,main,{b},,completed,failure,2026-11-01T03:00:00Z,2026-11-01T03:00:00Z,2026-11-01T04:00:00Z,0,0,,t,,,\n"
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("local-ci-hub.toml"),
        "[project]\nname=\"toy\"\n[metrics]\nstore_dir=\"store\"\nrepo=\"owner/repo\"\nworkflows=[\"CI\"]\n",
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_local-ci-hub"))
        .current_dir(&dir)
        .args(["metrics", "green-time", "--json"])
        .output()
        .expect("binary runs");
    assert_eq!(
        out.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("\"green_pct\": 100.0"), "{text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_extension_selects_the_format() {
    let out = hub(&[
        "--config=nowhere.yaml".into(),
        "ledger".into(),
        "rows".into(),
    ]);
    assert_eq!(out.status.code(), Some(2));
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        text.contains(".toml project config or a .json deployment config"),
        "{text}"
    );
}

#[test]
fn validate_headroom_and_scope_config_parses_and_validates() {
    let root = Path::new("/proj");
    let defaults = ProjectConfig::from_toml("", root).expect("empty parses");
    assert_eq!(defaults.mem_available_floor_bytes, 0);
    assert_eq!(defaults.max_loadavg_1m, None);
    assert_eq!(defaults.scope_command, None);
    assert!(defaults.scope_commands.is_empty());

    let configured = ProjectConfig::from_toml(
        "[validate]\n\
         command = [\"make\", \"validate\"]\n\
         mem_available_floor_bytes = 4294967296\n\
         max_loadavg_1m = 12.5\n\
         scope_command = [\"python3\", \"scripts/validation_scope.py\"]\n\
         [validate.scope_commands]\n\
         engine = [\"make\", \"validate-engine\"]\n\
         regular = [\"make\", \"validate\"]\n",
        root,
    )
    .expect("configured headroom + scope parses");
    assert_eq!(configured.mem_available_floor_bytes, 4_294_967_296);
    assert_eq!(configured.max_loadavg_1m, Some(12.5));
    assert_eq!(
        configured.scope_command,
        Some(vec![
            "python3".to_owned(),
            "scripts/validation_scope.py".to_owned()
        ])
    );
    assert_eq!(
        configured.scope_commands.get("engine"),
        Some(&vec!["make".to_owned(), "validate-engine".to_owned()])
    );

    let bad_load = ProjectConfig::from_toml("[validate]\nmax_loadavg_1m = 0.0\n", root)
        .expect_err("non-positive max_loadavg_1m must refuse");
    assert!(bad_load.contains("max_loadavg_1m"), "{bad_load}");

    let empty_scope_cmd = ProjectConfig::from_toml("[validate]\nscope_command = []\n", root)
        .expect_err("empty scope_command must refuse");
    assert!(
        empty_scope_cmd.contains("scope_command"),
        "{empty_scope_cmd}"
    );

    let empty_override = ProjectConfig::from_toml("[validate.scope_commands]\nengine = []\n", root)
        .expect_err("empty scope_commands entry must refuse");
    assert!(
        empty_override.contains("scope_commands"),
        "{empty_override}"
    );
}
