//! `agentctl orientation` and the registry's verdict words (owner
//! 358), through the real binary.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-orientation-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&root).unwrap();
        Self { root }
    }

    fn run(&self, registry: &str, args: &[&str], agent: Option<&str>) -> Output {
        let mut command = Command::new(env!("CARGO_BIN_EXE_agentctl"));
        command
            .arg("--registry")
            .arg(self.root.join(registry))
            .args(["--herdr-bin", "/definitely/missing/herdr"])
            .args(args)
            .env("HOME", &self.root)
            .env_remove("AGENTCTL_AGENT")
            .env_remove("AGENTCTL_RELAY_CALLER");
        if let Some(agent) = agent {
            command.env("AGENTCTL_AGENT", agent);
        }
        command.output().unwrap()
    }

    fn entries(&self, registry: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.root.join(registry))
            .map(|entries| {
                entries
                    .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

const BLANK: &str = "You are an agent managed through agentctl.\n\n\
    When you stop working on an assignment, open your reply with one of two words. \
    DONE: means the work is finished and someone can check it. BLOCKED: means you \
    can't go further, including when you're waiting on a test run, a review or a \
    decision; say what you're waiting on in the same line. Don't write DONE: for work \
    that's merely paused, and don't invent other state words. Progress notes while \
    you're still working need no such line.\n\n\
    Message other agents with agentctl send, never by typing into their terminal. \
    Messages to your manager use --queue-only unless you need proof of delivery in \
    this turn. Where watch-agents runs, send no completion message: your verdict, \
    reply, and handoff are the report, with the idle episode as backstop. Still send \
    for a question, or when no watcher runs. A successful send means the message \
    arrived, not that anyone acted on it; agentctl adv delivery receipt NAME ID says \
    where a message ended.\n\n\
    Run agentctl orientation to read this again.\n";

#[test]
fn an_unknown_caller_gets_the_whole_text_and_nothing_is_written() {
    let scratch = Scratch::new("blank");
    // No registry at all, and a name no record answers to: the same
    // blanks, exit 0, and no directory created to say so.
    for agent in [None, Some("nobody")] {
        let output = scratch.run("missing", &["orientation"], agent);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8(output.stdout).unwrap(), BLANK);
    }
    assert!(!scratch.root.join("missing").exists());

    // The registry's own words, still read-only.
    let registry = scratch.root.join("registry");
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join("settings.json"),
        r#"{"done_markers": ["FINISHED:", "STUCK:"]}"#,
    )
    .unwrap();
    let output = scratch.run("registry", &["orientation"], None);
    assert!(output.status.success(), "{output:?}");
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.contains("FINISHED: means the work is finished"),
        "{text}"
    );
    assert!(text.contains("STUCK: means you can't go further"), "{text}");
    assert!(!text.contains("DONE:"), "{text}");
    assert_eq!(scratch.entries("registry"), ["settings.json"]);

    // A damaged settings file is the default, never a failure.
    fs::write(registry.join("settings.json"), "not json").unwrap();
    let output = scratch.run("registry", &["orientation"], None);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), BLANK);
}

#[test]
fn a_pinned_done_marker_warns_that_the_registry_owns_the_words() {
    let scratch = Scratch::new("watch");
    let registry = scratch.root.join("registry");
    fs::create_dir_all(registry.join("agents")).unwrap();
    fs::write(
        registry.join("settings.json"),
        r#"{"done_markers": ["FINISHED:", "STUCK:"]}"#,
    )
    .unwrap();
    let state = scratch.root.join("state").to_string_lossy().into_owned();
    let output = scratch.run(
        "registry",
        &[
            "watch-agents",
            "--once",
            "--check-only",
            "--coordinator",
            "coordinator",
            "--state-dir",
            &state,
            "--done-marker",
            "DONE:",
        ],
        None,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr
            .contains("--done-marker overrides the registry's done_markers for this watcher only"),
        "{stderr}"
    );
    // Without the pin there's nothing to warn about.
    let output = scratch.run(
        "registry",
        &[
            "watch-agents",
            "--once",
            "--check-only",
            "--coordinator",
            "coordinator",
            "--state-dir",
            &state,
        ],
        None,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!stderr.contains("--done-marker overrides"), "{stderr}");
}

#[test]
fn unusable_words_warn_from_settings_and_refuse_when_pinned() {
    let scratch = Scratch::new("unusable");
    let registry = scratch.root.join("registry");
    fs::create_dir_all(registry.join("agents")).unwrap();
    // A present but unusable key: the default whole on stdout, the
    // warning on stderr, exit 0 — the drift isn't silent, and a help
    // command still never fails.
    fs::write(
        registry.join("settings.json"),
        r#"{"done_markers": ["FINISHED:", " STUCK:"]}"#,
    )
    .unwrap();
    let output = scratch.run("registry", &["orientation"], None);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(String::from_utf8(output.stdout).unwrap(), BLANK);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(stderr.contains("done_markers"), "{stderr}");
    assert!(stderr.contains("using DONE: and BLOCKED:"), "{stderr}");
    // The watcher logs the same warning at the top of its pass.
    let state = scratch.root.join("state").to_string_lossy().into_owned();
    let watch = |extra: &[&str]| {
        let mut args = vec![
            "watch-agents",
            "--once",
            "--check-only",
            "--coordinator",
            "coordinator",
            "--state-dir",
            &state,
        ];
        args.extend_from_slice(extra);
        scratch.run("registry", &args, None)
    };
    let output = watch(&[]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(stderr.contains("done_markers"), "{stderr}");
    // Pinned words the parsers couldn't match are a usage error (2),
    // never a fallback, and nothing starts.
    for pinned in [
        vec!["--done-marker", "*DONE:"],
        vec!["--done-marker", "DONE:", "--done-marker", "DONE:"],
        vec!["--done-marker", " DONE:"],
    ] {
        let output = watch(&pinned);
        assert_eq!(output.status.code(), Some(2), "{pinned:?} {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(stderr.contains("--done-marker is unusable"), "{stderr}");
    }
}
