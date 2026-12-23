//! gh-paced's own command line: `status`, `classify`, the guides and help.
//!
//! The paced call itself lives in `cli.rs`, against a fake gh. Nothing here runs gh at all,
//! because these commands read local files or classify a line, and the paced lines this file
//! spells are refused before gh could start. JSON cases parse standard output once and whole,
//! so one stray line fails them.

use serde_json::Value;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

const BIN: &str = env!("CARGO_BIN_EXE_gh-paced");

struct Sandbox {
    dir: PathBuf,
}

impl Sandbox {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gh-paced-own-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("state")).unwrap();
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::write(dir.join("config.json"), "{}").unwrap();
        Self { dir }
    }

    fn command(&self) -> Command {
        let mut c = Command::new(BIN);
        c.env_clear()
            .env(
                "PATH",
                std::env::var("GH_PACED_TEST_PATH").unwrap_or_else(|_| "/usr/bin:/bin".into()),
            )
            .env("HOME", self.dir.join("home"))
            .env("GH_PACED_STATE_DIR", self.dir.join("state"))
            .env("GH_PACED_CONFIG", self.dir.join("config.json"))
            // Fake-only by construction: production defaults to /usr/bin/gh, so a
            // clean PATH alone wouldn't stop a line that stopped refusing early.
            .env("GH_PACED_REAL_GH", self.dir.join("no-such-gh"))
            .stdin(Stdio::null());
        c
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command().args(args).output().unwrap()
    }

    fn run_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = self.command();
        for (k, v) in env {
            c.env(k, v);
        }
        c.args(args).output().unwrap()
    }

    fn state(&self, account: &str, text: &str) {
        std::fs::write(self.dir.join("state").join(format!("{account}.json")), text).unwrap();
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8_lossy(&o.stdout).into_owned()
}

fn stderr(o: &Output) -> String {
    String::from_utf8_lossy(&o.stderr).into_owned()
}

fn keys(v: &Value) -> Vec<&str> {
    let mut out: Vec<&str> = v.as_object().unwrap().keys().map(String::as_str).collect();
    out.sort_unstable();
    out
}

/// One error document, parsed whole, with its needle on standard error too.
fn error(o: &Output, code: i32, command: Option<&str>, needle: &str) -> Value {
    assert_eq!(
        o.status.code(),
        Some(code),
        "stdout:{} stderr:{}",
        stdout(o),
        stderr(o)
    );
    let v: Value = serde_json::from_slice(&o.stdout)
        .unwrap_or_else(|e| panic!("{e}: stdout was {:?}", stdout(o)));
    assert_eq!(keys(&v), ["command", "error", "exit_code", "schema"], "{v}");
    assert_eq!(v["schema"], "gh-paced-error/v1");
    assert_eq!(v["command"], serde_json::json!(command), "{v}");
    assert_eq!(v["exit_code"], code, "{v}");
    assert!(
        v["error"].as_str().unwrap().contains(needle),
        "{v} lacks {needle:?}"
    );
    assert!(
        stderr(o).contains(needle),
        "stderr {:?} lacks {needle:?}",
        stderr(o)
    );
    v
}

#[test]
fn status_answers_json_on_both_sides_and_keeps_its_shape() {
    let sb = Sandbox::new("status-shape");
    for args in [
        &["--json", "status", "--account", "octocat"][..],
        &["status", "--account", "octocat", "--json"][..],
        &["status", "--json", "--account=octocat"][..],
    ] {
        let o = sb.run(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", stderr(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(
            keys(&v),
            [
                "account",
                "calls_since_refresh",
                "classes",
                "cooldown",
                "in_flight",
                "rate_limit",
                "recent",
                "state_file"
            ],
            "{v}"
        );
        assert_eq!(v["account"], "octocat");
    }
    // --all over nothing is still the established empty array.
    let o = sb.run(&["--json", "status", "--all"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        serde_json::from_slice::<Value>(&o.stdout).unwrap(),
        serde_json::json!([])
    );
    let o = sb.run(&["status", "--all"]);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("no account state"), "{}", stdout(&o));
}

#[test]
fn a_failed_account_is_named_instead_of_dropped() {
    let sb = Sandbox::new("status-bad");
    sb.state("aaa", r#"{"version":1,"buckets":{}}"#);
    sb.state("bbb", "{not json");
    sb.state("ccc", r#"{"version":1,"buckets":{}}"#);

    // One failed account used to answer null.
    let o = sb.run(&["status", "--account", "bbb", "--json"]);
    error(&o, 78, Some("status"), "status for bbb:");

    // --all used to drop it, leaving an array that looked complete. The good accounts keep
    // their shape and the document stands where the failed one does, in account order.
    let o = sb.run(&["--json", "status", "--all"]);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 3, "{v}");
    assert_eq!(rows[0]["account"], "aaa");
    assert_eq!(rows[1]["schema"], "gh-paced-error/v1");
    assert!(
        rows[1]["error"]
            .as_str()
            .unwrap()
            .contains("status for bbb:"),
        "{v}"
    );
    assert_eq!(rows[2]["account"], "ccc");
    assert!(stderr(&o).contains("status for bbb:"), "{}", stderr(&o));

    // Text still prints the accounts it could read, and doesn't claim there's no state when
    // every account failed.
    let o = sb.run(&["status", "--all"]);
    assert_eq!(o.status.code(), Some(78));
    assert!(stdout(&o).contains("account aaa"), "{}", stdout(&o));
    std::fs::remove_file(sb.dir.join("state/aaa.json")).unwrap();
    std::fs::remove_file(sb.dir.join("state/ccc.json")).unwrap();
    let o = sb.run(&["status", "--all"]);
    assert_eq!(o.status.code(), Some(78));
    assert!(!stdout(&o).contains("no account state"), "{}", stdout(&o));
}

#[test]
fn a_state_directory_that_cant_be_listed_isnt_empty() {
    let sb = Sandbox::new("status-listing");
    // A regular file where the directory belongs pins this without depending on who runs the
    // suite, since a chmod 000 directory would quietly list for root. The listing used to turn
    // every failure into no accounts, so --all answered a complete-looking [] at status 0 from
    // the diagnostic somebody runs when the state directory is exactly what's wrong.
    let file = sb.dir.join("state-file");
    std::fs::write(&file, "not a directory").unwrap();
    let file = file.to_string_lossy().into_owned();
    let env = [("GH_PACED_STATE_DIR", file.as_str())];
    error(
        &sb.run_env(&["--json", "status", "--all"], &env),
        78,
        Some("status"),
        "state directory: cannot list",
    );
    let o = sb.run_env(&["status", "--all"], &env);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    assert!(o.stdout.is_empty(), "{:?}", stdout(&o));
    assert!(stderr(&o).contains("cannot list"), "{}", stderr(&o));
    // The same directory named for one account already earned an error, and still does, so the
    // two spellings no longer disagree about whether anything is wrong.
    error(
        &sb.run_env(&["status", "--json", "--account", "aaa"], &env),
        78,
        Some("status"),
        "status for aaa:",
    );

    // A dangling link where the directory belongs lists as missing, and isn't a host where
    // nothing has run, so both spellings refuse it rather than reporting fresh or empty.
    let link = sb.dir.join("state-link");
    std::os::unix::fs::symlink(sb.dir.join("nowhere"), &link).unwrap();
    let link = link.to_string_lossy().into_owned();
    let env = [("GH_PACED_STATE_DIR", link.as_str())];
    error(
        &sb.run_env(&["--json", "status", "--all"], &env),
        78,
        Some("status"),
        "symbolic link",
    );
    error(
        &sb.run_env(&["status", "--json", "--account", "aaa"], &env),
        78,
        Some("status"),
        "symbolic link",
    );

    // A missing directory stays the established empty answer, and status creates nothing.
    let absent = sb.dir.join("absent");
    let absent_text = absent.to_string_lossy().into_owned();
    let env = [("GH_PACED_STATE_DIR", absent_text.as_str())];
    let o = sb.run_env(&["--json", "status", "--all"], &env);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        serde_json::from_slice::<Value>(&o.stdout).unwrap(),
        serde_json::json!([])
    );
    let o = sb.run_env(&["status", "--all"], &env);
    assert_eq!(o.status.code(), Some(0));
    assert!(stdout(&o).contains("no account state"), "{}", stdout(&o));
    assert!(!absent.exists(), "status created the state directory");
}

#[test]
fn a_cooldown_on_its_own_shows_its_account_and_a_dangling_link_isnt_fresh() {
    let sb = Sandbox::new("status-accounts");
    let state = sb.dir.join("state");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    sb.state("aaa", r#"{"version":1,"buckets":{}}"#);
    // The record designed to survive a damaged state file, on its own.
    std::fs::write(
        state.join("bbb.cooldown"),
        format!(
            r#"{{"until":{},"set_at":{now},"reason":"secondary rate limit","command":"pr view"}}"#,
            now + 3600.0
        ),
    )
    .unwrap();
    // Both files are still one account, and the files beside them aren't accounts at all.
    sb.state("ccc", r#"{"version":1,"buckets":{}}"#);
    std::fs::write(
        state.join("ccc.cooldown"),
        r#"{"until":1,"set_at":1,"reason":"old","command":"pr view"}"#,
    )
    .unwrap();
    std::fs::write(state.join("ggg.lock"), "").unwrap();
    std::fs::write(state.join("ggg.audit.jsonl"), "").unwrap();
    // A dangling link reads as NotFound, which is how a missing file reads, so it used to report
    // fresh full budgets; a directory named like a state file already failed, and still does.
    std::os::unix::fs::symlink(state.join("nowhere"), state.join("ddd.json")).unwrap();
    std::fs::create_dir(state.join("eee.json")).unwrap();
    std::os::unix::fs::symlink(state.join("nowhere"), state.join("fff.cooldown")).unwrap();

    let o = sb.run(&["--json", "status", "--all"]);
    assert_eq!(o.status.code(), Some(78), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    let rows = v.as_array().unwrap();
    assert_eq!(rows.len(), 6, "{v}");
    assert_eq!(rows[0]["account"], "aaa");
    assert_eq!(rows[1]["account"], "bbb", "{v}");
    assert_eq!(rows[1]["cooldown"]["reason"], "secondary rate limit");
    assert!(rows[1]["cooldown"]["remaining_secs"].as_f64().unwrap() > 0.0);
    assert_eq!(rows[2]["account"], "ccc");
    for (row, needle) in [
        (&rows[3], "status for ddd:"),
        (&rows[4], "status for eee:"),
        (&rows[5], "status for fff:"),
    ] {
        assert_eq!(row["schema"], "gh-paced-error/v1", "{v}");
        assert!(row["error"].as_str().unwrap().contains(needle), "{v}");
    }
    assert!(
        rows[3]["error"].as_str().unwrap().contains("symbolic link"),
        "{v}"
    );
    assert!(
        rows[5]["error"].as_str().unwrap().contains("symbolic link"),
        "{v}"
    );

    // Named on their own they answer the same way, and text shows the pause too.
    error(
        &sb.run(&["status", "--json", "--account", "ddd"]),
        78,
        Some("status"),
        "symbolic link",
    );
    let o = sb.run(&["status", "--all"]);
    assert_eq!(o.status.code(), Some(78));
    assert!(stdout(&o).contains("account bbb"), "{}", stdout(&o));
    assert!(stdout(&o).contains("COOLDOWN"), "{}", stdout(&o));
}

#[test]
fn status_and_classify_failures_are_documents() {
    let sb = Sandbox::new("failures");
    // The parser's own refusals, in every position the flag can stand.
    error(
        &sb.run(&["status", "--bogus", "--json"]),
        64,
        Some("status"),
        "unknown argument",
    );
    error(
        &sb.run(&["--json", "status", "--account"]),
        64,
        Some("status"),
        "needs a value",
    );
    error(
        &sb.run(&["status", "--json"]),
        64,
        Some("status"),
        "no account",
    );
    error(
        &sb.run(&["status", "--json", "--account", "not a login!"]),
        64,
        Some("status"),
        "not a valid GitHub login",
    );
    error(
        &sb.run(&["status", "--help", "--all", "--json"]),
        64,
        Some("status"),
        "--help stands alone",
    );
    error(
        &sb.run(&["classify", "--bogus", "--json", "--", "pr", "view"]),
        64,
        Some("classify"),
        "unknown argument",
    );
    error(
        &sb.run(&["--json", "classify"]),
        64,
        Some("classify"),
        "missing `--`",
    );
    error(
        &sb.run(&["classify", "--json", "--admin-allow-file"]),
        64,
        Some("classify"),
        "needs a value",
    );
    // --help beside the separator refuses too, with the flag before it.
    let o = sb.run(&["classify", "--json", "--help", "--", "pr", "view"]);
    error(&o, 64, Some("classify"), "--help stands alone");
    // An explicit empty allowlist used to leave the environment's or the default one in force.
    error(
        &sb.run(&[
            "classify",
            "--json",
            "--admin-allow-file=",
            "--",
            "pr",
            "view",
            "1",
        ]),
        64,
        Some("classify"),
        "needs a path",
    );
    error(
        &sb.run(&[
            "--account",
            "x",
            "--admin-allow-file",
            "",
            "--json",
            "--",
            "pr",
            "view",
        ]),
        64,
        None,
        "--json goes with status or classify",
    );
    let o = sb.run(&[
        "--account",
        "x",
        "--admin-allow-file=",
        "--",
        "pr",
        "view",
        "1",
    ]);
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(o.stdout.is_empty());
    assert!(stderr(&o).contains("needs a path"), "{}", stderr(&o));

    // A bad configuration is 78, and it can't mask a usage error any more.
    let bad = [("GH_PACED_WRITE_PER_HOUR", "lots")];
    error(
        &sb.run_env(&["status", "--json", "--all", "--account", "x"], &bad),
        64,
        Some("status"),
        "exclusive",
    );
    error(
        &sb.run_env(&["status", "--json", "--all"], &bad),
        78,
        Some("status"),
        "configuration:",
    );
    error(
        &sb.run_env(&["--json", "classify", "--", "pr", "view", "1"], &bad),
        78,
        Some("classify"),
        "configuration:",
    );
    // A state directory that isn't absolute.
    error(
        &sb.run_env(
            &["status", "--json", "--all"],
            &[("GH_PACED_STATE_DIR", "relative")],
        ),
        78,
        Some("status"),
        "state directory:",
    );

    // A flag that doesn't belong to the command can't spend the word behind it, so the exact
    // --json there still earns its document.
    error(
        &sb.run(&["status", "--real-gh", "--json"]),
        64,
        Some("status"),
        "unknown argument",
    );
    error(
        &sb.run(&["classify", "--account", "--json", "--", "pr", "view"]),
        64,
        Some("classify"),
        "unknown argument",
    );
    error(
        &sb.run(&["help", "--account", "--json"]),
        64,
        Some("help"),
        "at most one topic",
    );
    error(
        &sb.run(&["quickstart", "--account", "--json"]),
        64,
        Some("quickstart"),
        "takes no arguments",
    );
    // An empty allowlist variable counts as unset, where the explicit flag above refuses.
    let o = sb.run_env(
        &["classify", "--json", "--", "pr", "view", "1"],
        &[("GH_PACED_ADMIN_ALLOW_FILE", "  ")],
    );
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));

    // Without the exact flag, standard output stays empty.
    for args in [
        &["status", "--bogus"][..],
        &["status", "--json=true"][..],
        &["status", "--account", "--json"][..],
        &["classify", "--bogus", "--", "pr", "view", "--json"][..],
        &["quickstart", "--bogus"][..],
    ] {
        let o = sb.run(args);
        assert_eq!(o.status.code(), Some(64), "{args:?}: {}", stderr(&o));
        assert!(o.stdout.is_empty(), "{args:?} printed {:?}", stdout(&o));
    }
}

#[test]
fn classify_keeps_its_report_and_ghs_arguments_stay_ghs() {
    let sb = Sandbox::new("classify");
    for args in [
        &[
            "--json", "classify", "--", "pr", "view", "1", "--json", "state",
        ][..],
        &[
            "classify", "--json", "--", "pr", "view", "1", "--json", "state",
        ][..],
    ] {
        let o = sb.run(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", stderr(&o));
        let v: Value = serde_json::from_slice(&o.stdout).unwrap();
        assert_eq!(
            keys(&v),
            [
                "admin_allow",
                "alias",
                "class",
                "command",
                "cost",
                "reason",
                "refusal",
                "warnings"
            ],
            "{v}"
        );
        assert_eq!(v["class"], "read");
    }
    // Bare gh is a line worth classifying, and a refusal the report names stays in the report.
    let o = sb.run(&["classify", "--json", "--"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert_eq!(
        serde_json::from_slice::<Value>(&o.stdout).unwrap()["class"],
        "local"
    );
    let o = sb.run(&["classify", "--json", "--", "pr", "checks", "1", "--watch"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert!(v["refusal"].as_str().is_some_and(|r| !r.is_empty()), "{v}");
    // gh's --json alone doesn't make classify answer JSON.
    let o = sb.run(&["classify", "--", "pr", "view", "1", "--json", "state"]);
    assert_eq!(o.status.code(), Some(0), "{}", stderr(&o));
    assert!(stdout(&o).starts_with("class:"), "{}", stdout(&o));
}

#[test]
fn a_paced_call_refuses_json_before_gh_starts() {
    let sb = Sandbox::new("paced");
    // No real gh is configured here, so a line that got as far as looking for one would say so.
    for args in [
        &["--json", "--account", "x", "--", "auth", "token"][..],
        &["--account", "x", "--json", "--", "pr", "view", "1"][..],
        &["--json"][..],
        &["--json", "--drain", "x", "y", "err"][..],
    ] {
        let o = sb.run(args);
        error(&o, 64, None, "--json goes with status or classify");
        assert!(!stderr(&o).contains("real gh"), "{args:?}: {}", stderr(&o));
    }
    error(
        &sb.run(&["--bogus", "--json", "--", "pr", "view"]),
        64,
        None,
        "unknown argument",
    );
    error(
        &sb.run(&["--account", "x", "--json"]),
        64,
        None,
        "--json goes with",
    );
}

#[test]
fn guides_and_help_no_longer_drop_half_a_line() {
    let sb = Sandbox::new("guides");
    for (args, needle) in [
        (&["quickstart"][..], "quickstart"),
        (&["userguide"][..], "user guide"),
        (&["help", "status"][..], "gh-paced status:"),
        (&["help", "classify"][..], "gh-paced classify:"),
        (&["--json", "status", "--help"][..], "gh-paced status:"),
        (&["status", "--json", "--help"][..], "gh-paced status:"),
        (&["--json", "--help"][..], "USAGE"),
        (&["--json", "--version"][..], "gh-paced 0."),
        (&["--version", "--json"][..], "gh-paced 0."),
    ] {
        let o = sb.run(args);
        assert_eq!(o.status.code(), Some(0), "{args:?}: {}", stderr(&o));
        assert!(stdout(&o).contains(needle), "{args:?}: {}", stdout(&o));
    }
    error(
        &sb.run(&["quickstart", "--json"]),
        64,
        Some("quickstart"),
        "takes no arguments",
    );
    error(
        &sb.run(&["--json", "userguide"]),
        64,
        Some("userguide"),
        "takes no arguments",
    );
    error(
        &sb.run(&["help", "bogus", "--json"]),
        64,
        Some("help"),
        "at most one topic",
    );
    error(
        &sb.run(&["help", "status", "classify", "--json"]),
        64,
        Some("help"),
        "at most one topic",
    );
    error(
        &sb.run(&["--version", "--bogus", "--json"]),
        64,
        Some("version"),
        "after --version",
    );
    error(
        &sb.run(&["--help", "status", "--json"]),
        64,
        Some("help"),
        "after --help",
    );
    // No arguments still prints the help and fails, as it always has.
    let o = sb.run(&[]);
    assert_eq!(o.status.code(), Some(64));
    assert!(stdout(&o).contains("USAGE"));
}

#[test]
fn a_line_that_isnt_utf8_still_gets_its_document() {
    let sb = Sandbox::new("utf8");
    let bad = OsString::from_vec(vec![0xff, 0xfe]);
    let o = sb
        .command()
        .args(["status", "--json", "--account"])
        .arg(&bad)
        .output()
        .unwrap();
    error(&o, 64, Some("status"), "not valid UTF-8");
    // After the separator it's gh's argument, and gh-paced still refuses to classify it, in
    // text, because classify wasn't asked for JSON.
    let o = sb
        .command()
        .args(["classify", "--"])
        .arg(&bad)
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(64), "{}", stderr(&o));
    assert!(o.stdout.is_empty());
}
