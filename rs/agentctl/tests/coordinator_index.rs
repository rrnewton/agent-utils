//! `agentctl coordinator prune-index` through the real binary (#724
//! agentctl-test-host-index): host-wide, so it runs with no registry in the
//! working directory, no Herdr, and a `--registry` it must neither create
//! nor auto-migrate. Every index here is a fixture named by
//! `$AGENTCTL_COORDINATOR_INDEX_DIR`; the real index is never touched.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct Scratch {
    root: PathBuf,
}

impl Scratch {
    fn new(label: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "agentctl-coordinator-index-cli-{label}-{}-{}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        for directory in ["", "cwd", "home"] {
            fs::create_dir_all(root.join(directory)).expect("create scratch directory");
        }
        Self { root }
    }

    fn registry(&self, name: &str) -> String {
        self.root.join(name).display().to_string()
    }

    /// A proved v1 index entry for `registry`, under the hash name
    /// `coordinator set` writes, carrying a token no report may print.
    fn entry(&self, index: &Path, registry: &str) -> PathBuf {
        fs::create_dir_all(index).expect("create fixture index");
        let digest = Sha256::digest(registry.as_bytes());
        let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
        let path = index.join(format!("{hex}.json"));
        let entry = json!({
            "schema": "agentctl-coordinator-index/v1",
            "registry": registry,
            "name": "coordinator",
            "token": "SENTINEL-TOKEN-724",
        });
        fs::write(&path, entry.to_string()).expect("write index entry");
        path
    }

    fn run(&self, index: &Path, registry: &Path, arguments: &[&str]) -> Output {
        let home = self.root.join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_agentctl"));
        command
            .current_dir(self.root.join("cwd"))
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join(".config"))
            .env("XDG_CACHE_HOME", home.join(".cache"))
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("XDG_STATE_HOME", home.join(".local/state"))
            .env("AGENTCTL_COORDINATOR_INDEX_DIR", index);
        for name in [
            "AGENTCTL_REGISTRY",
            "AGENTCTL_LAYOUT_AUTO_MIGRATE",
            "AGENT_UTILS_CHECKOUT",
            "AGENTCTL_RELAY_HOST",
            "AGENTCTL_AGENT",
            "AGENTCTL_TERM_BACKEND",
            "HERDR_SOCKET_PATH",
            "HERDR_PANE_ID",
            "AGENTCLOUD_SESSION_ID",
        ] {
            command.env_remove(name);
        }
        command
            .arg("--registry")
            .arg(registry)
            .arg("--herdr-bin")
            .arg(self.root.join("missing-herdr"))
            .args(["coordinator", "prune-index"])
            .args(arguments)
            .stdin(Stdio::null())
            .output()
            .expect("run agentctl")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::set_permissions(self.root.join("index"), fs::Permissions::from_mode(0o700));
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn report(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "stdout is not one JSON document ({error}): {} / {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn names(directory: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(directory)
        .expect("list directory")
        .map(|entry| {
            entry
                .expect("directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn prune_index_previews_then_deletes_without_a_registry_or_herdr() {
    let scratch = Scratch::new("main");
    let index = scratch.root.join("index");
    let gone = scratch.registry("gone");
    let gone_path = scratch.entry(&index, &gone);
    let live = scratch.registry("live");
    fs::create_dir(&live).expect("live registry");
    let live_path = scratch.entry(&index, &live);
    // The caller's registry is layout 1, private, with one agent a writing
    // command would auto-migrate: prune-index must leave it exactly alone.
    let caller = scratch.root.join("caller");
    fs::create_dir_all(caller.join("worker")).expect("layout-1 registry");
    fs::write(caller.join("worker/agent.json"), "{}").expect("layout-1 record");
    for directory in [&caller, &caller.join("worker")] {
        fs::set_permissions(directory, fs::Permissions::from_mode(0o700))
            .expect("private layout-1 directory");
    }

    let preview = scratch.run(&index, &caller, &[]);
    assert_eq!(
        preview.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&preview.stderr)
    );
    let shown = report(&preview);
    assert_eq!(
        shown["schema"],
        json!("agentctl-coordinator-index-prune/v1")
    );
    assert_eq!(shown["index"], json!(index.display().to_string()));
    assert_eq!(shown["apply"], json!(false));
    assert_eq!(
        shown["would_remove"],
        json!([{"path": gone_path.display().to_string(), "registry": gone}])
    );
    assert_eq!(
        shown["kept"],
        json!([{
            "path": live_path.display().to_string(),
            "registry": live,
            "reason": "registry-exists",
        }])
    );
    assert_eq!(shown["failed"], json!([]));
    assert_eq!(shown["ignored"], json!([]));
    assert!(
        !String::from_utf8_lossy(&preview.stdout).contains("SENTINEL-TOKEN-724"),
        "no entry token is printed"
    );
    assert!(gone_path.is_file(), "a preview deletes nothing");
    assert_eq!(names(&caller), ["worker"], "no auto-migration on preview");

    let applied = scratch.run(&index, &caller, &["--apply"]);
    assert_eq!(
        applied.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&applied.stderr)
    );
    let done = report(&applied);
    assert_eq!(done["apply"], json!(true));
    assert_eq!(
        done["removed"],
        json!([{"path": gone_path.display().to_string(), "registry": gone}])
    );
    assert!(done.get("would_remove").is_none(), "{done}");
    assert_eq!(done["kept"], shown["kept"]);
    assert_eq!(done["failed"], json!([]));
    assert!(fs::symlink_metadata(&gone_path).is_err());
    assert!(live_path.is_file());
    assert_eq!(names(&caller), ["worker"], "no auto-migration on apply");
    assert_eq!(
        fs::read(caller.join("worker/agent.json")).expect("layout-1 record stays"),
        b"{}"
    );
    assert_eq!(
        names(&scratch.root.join("cwd")),
        Vec::<String>::new(),
        "nothing is created in the working directory"
    );
}

#[test]
fn prune_index_absent_failed_unreadable_and_usage_exits() {
    let scratch = Scratch::new("edges");
    let absent = scratch.root.join("absent-index");
    let no_registry = scratch.root.join("no-registry");
    for (arguments, key) in [(&[][..], "would_remove"), (&["--apply"][..], "removed")] {
        let output = scratch.run(&absent, &no_registry, arguments);
        assert_eq!(
            output.status.code(),
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let shown = report(&output);
        assert_eq!(shown[key], json!([]));
        assert_eq!(shown["kept"], json!([]));
        assert_eq!(shown["failed"], json!([]));
        assert_eq!(shown["ignored"], json!([]));
        assert!(fs::symlink_metadata(&absent).is_err(), "index not created");
        assert!(
            fs::symlink_metadata(&no_registry).is_err(),
            "nothing is created at the --registry path"
        );
    }

    // A read-only index: exit 1, the failure named, the entry still there.
    let index = scratch.root.join("index");
    let gone = scratch.registry("gone");
    let gone_path = scratch.entry(&index, &gone);
    fs::set_permissions(&index, fs::Permissions::from_mode(0o500)).expect("read-only index");
    let output = scratch.run(&index, &no_registry, &["--apply"]);
    fs::set_permissions(&index, fs::Permissions::from_mode(0o700)).expect("restore index mode");
    assert_eq!(output.status.code(), Some(1), "{}", report(&output));
    let shown = report(&output);
    assert_eq!(shown["removed"], json!([]));
    assert_eq!(shown["failed"].as_array().expect("failed rows").len(), 1);
    assert_eq!(
        shown["failed"][0]["path"],
        json!(gone_path.display().to_string())
    );
    assert!(gone_path.is_file());

    // An index that cannot be listed fails whole; a bad flag is usage.
    let file = scratch.root.join("index-file");
    fs::write(&file, "not a directory").expect("index file");
    assert_eq!(
        scratch.run(&file, &no_registry, &["--apply"]).status.code(),
        Some(75)
    );
    assert_eq!(
        scratch
            .run(&absent, &no_registry, &["--bogus"])
            .status
            .code(),
        Some(2)
    );
}
