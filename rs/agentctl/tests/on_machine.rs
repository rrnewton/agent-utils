//! `agentctl --on MACHINE`: a stand-in `ssh` runs the line in another home.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct World(PathBuf);

impl World {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("agentctl-on-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["bin", "there/.local/bin", "teams/machines"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        let world = Self(root);
        let root = world.0.display().to_string();
        world.program(
            "bin/ssh",
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > {root}/ssh.log\n\
                 [ -e {root}/gone ] && {{ echo 'connect to host 203.0.113.9 port 22' >&2; exit 255; }}\n\
                 for last; do :; done\nHOME={root}/there exec sh -c \"$last\"\n"
            ),
        );
        world.program(
            "there/.local/bin/agentctl",
            "#!/bin/sh\nprintf '<%s>' \"$@\"; echo; [ \"$3\" = status ] && exit 7; exit 0\n",
        );
        world.machine(r#", "registry": "/work/it's/.agentctl""#);
        world
    }

    fn machine(&self, more: &str) {
        std::fs::write(
            self.0.join("teams/machines/burst-1.json"),
            format!(r#"{{"name": "burst-1", "team": "crew", "ssh": "cloud-alias"{more}}}"#),
        )
        .unwrap();
    }

    fn program(&self, path: &str, text: &str) {
        use std::os::unix::fs::PermissionsExt as _;
        let path = self.0.join(path);
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn run(&self, words: &[&str]) -> (Option<i32>, String, String) {
        let path = format!("{}:/usr/bin:/bin", self.0.join("bin").display());
        let output: Output = Command::new(env!("CARGO_BIN_EXE_agentctl"))
            .args(words)
            .current_dir(&self.0)
            .env_clear()
            .env("HOME", &self.0)
            .env("PATH", path)
            .env("AGENT_TEAMS_STATE_DIR", self.0.join("teams"))
            .output()
            .unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        (
            output.status.code(),
            text(&output.stdout),
            text(&output.stderr),
        )
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn exists(root: &Path, name: &str) -> bool {
    root.join(name).exists()
}

#[test]
fn a_command_runs_there_and_an_unreachable_machine_is_no_dead_agent() {
    let world = World::new();
    let (code, out, error) = world.run(&["--on", "burst-1", "read", "cl a", "$(x);'"]);
    assert_eq!(
        out, "<--registry></work/it's/.agentctl><read><cl a><$(x);'>\n",
        "{error}"
    );
    assert_eq!(code, Some(0));
    let ssh = std::fs::read_to_string(world.0.join("ssh.log")).unwrap();
    assert!(
        ssh.contains("BatchMode=yes") && ssh.contains("\n-T\n--\ncloud-alias\n"),
        "{ssh}"
    );
    // The command's own exit status comes back.
    assert_eq!(world.run(&["--on=burst-1", "status", "cl-a"]).0, Some(7));

    std::fs::write(world.0.join("gone"), "").unwrap();
    let (code, out, error) = world.run(&["--on", "burst-1", "status", "cl-a"]);
    assert_eq!((code, out.as_str()), (Some(75), ""));
    assert!(
        error.contains("unreachable") && error.contains("nothing about its agents"),
        "{error}"
    );

    std::fs::remove_file(world.0.join("ssh.log")).unwrap();
    for words in [
        &["--on", "burst-2", "read", "cl-a"][..],
        &["--on", "burst-1", "send", "cl-a", "x"],
        &["--on", "burst-1", "start", "cl-b"],
        &["read", "cl-a", "--on", "burst-1"],
    ] {
        assert_eq!(world.run(words).0, Some(2), "{words:?}");
    }
    // Set up before the registry was recorded.
    world.machine("");
    let (code, _, error) = world.run(&["--on", "burst-1", "list"]);
    assert_eq!(code, Some(2));
    assert!(error.contains("machine add burst-1"), "{error}");
    assert!(!exists(&world.0, "ssh.log"), "no connection was opened");
}
