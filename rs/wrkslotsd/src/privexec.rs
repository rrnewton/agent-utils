//! One policy at every place wrkslotsd runs sudo (#2685
//! wrkslots-tests-reach-real-sudo), mirroring Python `wrkslots.privexec`.
//!
//! `WRKSLOTS_TEST_NO_SUDO=1` marks a test run (the Python test conftests set
//! it, and this binary inherits it from the tests that run it). While it is
//! set, every sudo exec site refuses BEFORE it runs anything, unless
//! `WRKSLOTS_ALLOW_ROOT_TESTS=1` opts in. Production never sets the marker.
//! This crate's own unit-test code (a `cfg(test)` build of the library)
//! counts as marked, since nothing sets the marker for `cargo test`; a unit
//! test that needs real sudo is `#[ignore]`d by name and runs only with the
//! opt-in. Not covered by that: integration-test binaries (they run the
//! release code) and Python children a unit test starts, which see only
//! their inherited environment.
//! A refusal is also recorded, when `WRKSLOTS_TEST_SUDO_CANARY_LOG` names a
//! file, as one JSON line `{argv, pid, site, test}`; the Python conftest fails
//! the test session when that file is not empty.

use std::io::Write as _;

pub(crate) const NO_SUDO_ENV: &str = "WRKSLOTS_TEST_NO_SUDO";
pub(crate) const ALLOW_ENV: &str = "WRKSLOTS_ALLOW_ROOT_TESTS";
pub(crate) const CANARY_ENV: &str = "WRKSLOTS_TEST_SUDO_CANARY_LOG";

/// How many argv elements a refusal and a canary line show.
const ARGV_SHOWN: usize = 12;

/// The refusal for running `argv` (a sudo command) at `site`, or None to
/// proceed. Each exec point passes the process environment
/// (`std::env::var`); its unit tests pass their own lookup. In this crate's
/// unit-test build every run counts as marked.
pub(crate) fn refusal_with(
    argv: &[String],
    site: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    refusal_in(argv, site, env, cfg!(test), true)
}

/// `refusal_with` for availability probes: asking the policy and
/// backing off is the compliant behaviour the guard forces, so a
/// probe refusal records no canary entry (execution sites record).
pub(crate) fn refusal_probe_with(
    argv: &[String],
    site: &str,
    env: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    refusal_in(argv, site, env, cfg!(test), false)
}

/// `refusal_with`, with whether this is a test build made explicit.
fn refusal_in(
    argv: &[String],
    site: &str,
    env: &dyn Fn(&str) -> Option<String>,
    test_build: bool,
    record_entry: bool,
) -> Option<String> {
    let env_marked = env(NO_SUDO_ENV).as_deref() == Some("1");
    if !(test_build || env_marked) || env(ALLOW_ENV).as_deref() == Some("1") {
        return None;
    }
    let context = if env_marked {
        format!("inside a test run ({NO_SUDO_ENV}=1)")
    } else {
        "inside a unit-test build".to_string()
    };
    let shown: Vec<String> = argv.iter().take(ARGV_SHOWN).cloned().collect();
    let more = argv.len() - shown.len();
    let mut command = shown
        .iter()
        .map(|word| crate::sandbox_exec::shlex_quote(word))
        .collect::<Vec<_>>()
        .join(" ");
    if more > 0 {
        command.push_str(&format!(" ... ({more} more)"));
    }
    if record_entry {
        record(&shown, site, env);
    }
    Some(format!(
        "privileged-exec-refused: {site} would run sudo ({command}) {context}; state: \
         nothing ran. remedy: root tests run only where the owner allows it, with \
         {ALLOW_ENV}=1"
    ))
}

/// Whether any word of `argv` runs sudo (its file name is `sudo`): a
/// privileged spec may be wrapped (systemd-run on a coordinator box).
pub(crate) fn runs_sudo(argv: &[String]) -> bool {
    argv.iter().any(|word| {
        std::path::Path::new(word)
            .file_name()
            .is_some_and(|name| name == "sudo")
    })
}

fn record(argv: &[String], site: &str, env: &dyn Fn(&str) -> Option<String>) {
    let Some(path) = env(CANARY_ENV).filter(|path| !path.is_empty()) else {
        return;
    };
    let line = serde_json::json!({
        "argv": argv,
        "pid": std::process::id(),
        "site": site,
        "test": env("PYTEST_CURRENT_TEST"),
    });
    // The refusal itself still stands if the record cannot be written; say so.
    use std::os::unix::fs::OpenOptionsExt as _;
    let written = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(&path)
        .and_then(|mut file| writeln!(file, "{line}"));
    if let Err(error) = written {
        eprintln!("wrkslotsd: WARNING: the sudo canary log {path} cannot be written: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect();
        move |key: &str| map.get(key).cloned()
    }

    fn argv(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn production_and_the_opt_in_proceed() {
        let command = argv(&["sudo", "-n", "true"]);
        assert_eq!(
            refusal_in(&command, "site", &lookup(&[]), false, true),
            None
        );
        assert_eq!(
            refusal_in(
                &command,
                "site",
                &lookup(&[(NO_SUDO_ENV, "1"), (ALLOW_ENV, "1")]),
                false,
                true
            ),
            None
        );
        assert_eq!(
            refusal_in(
                &command,
                "site",
                &lookup(&[(NO_SUDO_ENV, "0")]),
                false,
                true
            ),
            None
        );
    }

    #[test]
    fn a_test_build_refuses_without_the_marker_and_proceeds_only_with_the_opt_in() {
        let command = argv(&["sudo", "-n", "true"]);
        let refused = refusal_with(&command, "site", &lookup(&[])).unwrap();
        assert!(
            refused.contains("(sudo -n true) inside a unit-test build; state: nothing ran."),
            "{refused}"
        );
        assert_eq!(
            refusal_with(&command, "site", &lookup(&[(ALLOW_ENV, "1")])),
            None
        );
    }

    #[test]
    fn a_test_run_refuses_in_the_python_words_and_records_the_canary() {
        let dir = std::env::temp_dir().join(format!("privexec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("canary.jsonl");
        let _ = std::fs::remove_file(&log);
        let log_text = log.to_string_lossy().into_owned();
        let command = argv(&["/usr/bin/sudo", "-n", "--", "/usr/bin/id", "a b"]);
        let text = refusal_with(
            &command,
            "wrkslotsd example",
            &lookup(&[
                (NO_SUDO_ENV, "1"),
                (CANARY_ENV, &log_text),
                ("PYTEST_CURRENT_TEST", "t::x"),
            ]),
        )
        .unwrap();
        assert_eq!(
            text,
            "privileged-exec-refused: wrkslotsd example would run sudo (/usr/bin/sudo -n -- \
             /usr/bin/id 'a b') inside a test run (WRKSLOTS_TEST_NO_SUDO=1); state: nothing \
             ran. remedy: root tests run only where the owner allows it, with \
             WRKSLOTS_ALLOW_ROOT_TESTS=1"
        );
        let recorded: serde_json::Value =
            serde_json::from_str(std::fs::read_to_string(&log).unwrap().trim()).unwrap();
        assert_eq!(recorded["site"], "wrkslotsd example");
        assert_eq!(recorded["test"], "t::x");
        assert_eq!(recorded["argv"][4], "a b");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_probe_refusal_records_no_canary() {
        let dir = std::env::temp_dir().join(format!("privexec-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("canary.jsonl");
        let _ = std::fs::remove_file(&log);
        let log_text = log.to_string_lossy().into_owned();
        let command = argv(&["sudo", "-n", "true"]);
        let text = refusal_probe_with(
            &command,
            "wrkslotsd probe",
            &lookup(&[(NO_SUDO_ENV, "1"), (CANARY_ENV, &log_text)]),
        )
        .unwrap();
        assert!(
            text.contains("privileged-exec-refused: wrkslotsd probe"),
            "{text}"
        );
        assert!(
            !log.exists(),
            "a probe refusal must not record a canary entry"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_long_argv_is_shown_in_part() {
        let words: Vec<String> = (0..20).map(|index| format!("w{index}")).collect();
        let text = refusal_with(&words, "s", &lookup(&[(NO_SUDO_ENV, "1")])).unwrap();
        assert!(text.contains("w11 ... (8 more))"), "{text}");
        assert!(!text.contains("w12"), "{text}");
    }

    #[test]
    fn runs_sudo_finds_a_wrapped_sudo() {
        assert!(runs_sudo(&argv(&[
            "systemd-run",
            "--user",
            "/usr/bin/sudo",
            "-n",
            "x"
        ])));
        assert!(runs_sudo(&argv(&["sudo", "-n", "x"])));
        assert!(!runs_sudo(&argv(&["btrfs", "qgroup", "show", "/m"])));
    }
}
