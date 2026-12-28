//! `agentctl solo` in its own home: what `set` writes, a second registry
//! meets, and `clear` ends. No terminal is ever reached.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::{json, Value};

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("agentctl-solo-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("bin")).unwrap();
        Self(home)
    }

    fn run(&self, registry: &str, words: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_agentctl"))
            .arg("--registry")
            .arg(self.0.join(registry))
            .args(words)
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", self.0.join("bin"))
            .output()
            .unwrap()
    }

    fn report(&self, registry: &str, words: &[&str]) -> Value {
        let output = self.run(registry, words);
        assert!(output.status.success(), "{words:?}: {output:?}");
        serde_json::from_slice(&output.stdout).unwrap()
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn start(home: &Home, registry: &str, name: &str) -> (Option<i32>, String) {
    let cwd = home.0.display().to_string();
    let words = [
        "start",
        name,
        "--cwd",
        &cwd,
        "--harness",
        "codex",
        "--effort",
        "medium",
        "--harness-arg=--yolo",
    ];
    let output = home.run(registry, &words);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn set_holds_in_every_registry_until_clear() {
    let home = Home::new();
    let file = home.0.join(".config/agentctl/machine.json");
    assert_eq!(home.report("one", &["solo"])["solo"], Value::Null);
    assert!(!file.exists(), "showing writes nothing");

    let report = home.report("one", &["solo", "set", "only"]);
    assert_eq!(report["solo"]["agent"], "only");
    assert_eq!(report["other_running_agents"], json!([]));
    assert_eq!(mode(&file), 0o600);
    for (registry, name) in [("one", "other"), ("two", "other"), ("two", "only")] {
        let (code, error) = start(&home, registry, name);
        assert_eq!(code, Some(1), "{registry}/{name}: {error}");
        assert!(error.contains("this login is solo"), "{error}");
        assert!(!home.0.join(registry).join("agents").join(name).exists());
    }
    // The one agent gets past the limit; this home merely has no terminal.
    let (_, error) = start(&home, "one", "only");
    assert!(!error.contains("this login is solo"), "{error}");

    // A damaged file keeps everybody out until someone clears it.
    std::fs::write(&file, "{").unwrap();
    let (code, error) = start(&home, "one", "only");
    assert_eq!(code, Some(1), "{error}");
    assert!(error.contains("cannot be judged"), "{error}");
    assert!(!home.run("one", &["solo"]).status.success());
    home.report("one", &["solo", "clear"]);
    let (_, error) = start(&home, "one", "other");
    assert!(!error.contains("this login is solo"), "{error}");
}
