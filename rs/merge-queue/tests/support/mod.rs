//! Shared fixtures: a bare "remote", a working clone that plays the developers, and a clone the
//! queue operates on, all in a private temporary directory.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;

/// A temporary directory removed on drop.
pub struct Fixture {
    /// Root of the fixture.
    pub root: PathBuf,
}

const IDENTITY: [(&str, &str); 7] = [
    ("GIT_AUTHOR_NAME", "Dev"),
    ("GIT_AUTHOR_EMAIL", "dev@example.com"),
    ("GIT_COMMITTER_NAME", "Dev"),
    ("GIT_COMMITTER_EMAIL", "dev@example.com"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
    // Marks a test run. Some hosts wrap git in a logger that starts a telemetry process for
    // every call unless TESTTMP is set; it outlives the call and costs several times the call's
    // own CPU, and these fixtures make tens of thousands of git calls.
    ("TESTTMP", "1"),
];

/// The merge-queue binary under test, always one that knows its source revision.
///
/// Donors refuse a binary without one. `validate` stamps what Cargo built; plain
/// `cargo test` (the older-Rust job) leaves no stamp. Then the same bytes get a second name
/// with a stamp beside it. It says dirty, because nothing here checked the build's inputs.
pub fn bin() -> &'static str {
    static BIN: OnceLock<String> = OnceLock::new();
    BIN.get_or_init(|| {
        let built = env!("CARGO_BIN_EXE_merge-queue");
        let run = |program: &str, args: &[&str]| {
            let out = Command::new(program)
                .args(args)
                .current_dir(env!("CARGO_MANIFEST_DIR"))
                .output()
                .unwrap();
            assert!(out.status.success(), "{program} {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap()
        };
        // An unstamped build also prints a commit line: "commit unknown ...".
        let has_revision = |program: &str| {
            run(program, &["--version"]).lines().any(|line| {
                line.strip_prefix("commit ")
                    .and_then(|s| s.split_whitespace().next())
                    .is_some_and(|id| id.len() == 40 && id.bytes().all(|b| b.is_ascii_hexdigit()))
            })
        };
        if has_revision(built) {
            return built.to_owned();
        }
        let hash = run("sha256sum", &[built])[..64].to_owned();
        let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let head = run("git", &["rev-parse", "HEAD"]);
        let home = tmp.join(format!("stamped-{hash}-{}", head.trim()));
        let named = home.join("merge-queue");
        if !named.is_file() {
            // Test binaries may run side by side: each prepares its own folder, one rename wins.
            let mine = tmp.join(format!("stamping-{}", std::process::id()));
            std::fs::create_dir_all(&mine).unwrap();
            std::fs::hard_link(built, mine.join("merge-queue")).unwrap();
            std::fs::write(
                mine.join("merge-queue.provenance"),
                format!("binary_sha256={hash}\ngit_head={}\ndirty=1\n", head.trim()),
            )
            .unwrap();
            if std::fs::rename(&mine, &home).is_err() {
                std::fs::remove_dir_all(&mine).unwrap();
            }
        }
        let named = named.to_str().unwrap();
        assert!(has_revision(named), "test binary lacks a readable stamp");
        named.to_owned()
    })
}

impl Fixture {
    /// Create a bare remote with one commit on `main`, a developer clone and a queue clone.
    pub fn new(tag: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let root = std::env::temp_dir().join(format!(
            "merge-queue-it-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let fixture = Self { root };
        git(
            &fixture.root,
            &["init", "-q", "--bare", "-b", "main", "remote.git"],
        );
        git(&fixture.root, &["clone", "-q", "remote.git", "dev"]);
        fixture.write("README", "base\n");
        fixture.write("shared.txt", "1\n2\n3\n4\n5\n");
        fixture.commit_all("base");
        git(&fixture.dev(), &["push", "-q", "origin", "HEAD:main"]);
        git(&fixture.root, &["clone", "-q", "remote.git", "queue"]);
        fixture
    }

    /// Developer clone.
    pub fn dev(&self) -> PathBuf {
        self.root.join("dev")
    }

    /// Queue clone.
    pub fn queue(&self) -> PathBuf {
        self.root.join("queue")
    }

    /// Bare remote.
    pub fn remote(&self) -> PathBuf {
        self.root.join("remote.git")
    }

    /// Write a file in the developer clone.
    pub fn write(&self, path: &str, text: &str) {
        let full = self.dev().join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(full, text).unwrap();
    }

    /// Commit everything in the developer clone.
    pub fn commit_all(&self, message: &str) {
        git(&self.dev(), &["add", "-A"]);
        git(&self.dev(), &["commit", "-q", "-m", message]);
    }

    /// Push a branch from `main` with one commit writing `files`; returns its head.
    pub fn branch(&self, name: &str, files: &[(&str, &str)]) -> String {
        self.branch_from(name, "main", files)
    }

    /// Push a branch from `from` with one commit writing `files`; returns its head.
    pub fn branch_from(&self, name: &str, from: &str, files: &[(&str, &str)]) -> String {
        git(&self.dev(), &["checkout", "-q", "-B", name, from]);
        for (path, text) in files {
            self.write(path, text);
        }
        self.commit_all(&format!("{name}: change"));
        git(
            &self.dev(),
            &["push", "-q", "-f", "origin", &format!("HEAD:{name}")],
        );
        let head = git(&self.dev(), &["rev-parse", "HEAD"]);
        git(&self.dev(), &["checkout", "-q", "main"]);
        head
    }

    /// The remote's current base commit.
    pub fn remote_main(&self) -> String {
        git(&self.remote(), &["rev-parse", "main"])
    }

    /// Run the merge-queue binary against the queue clone.
    pub fn mq(&self, args: &[&str]) -> Output {
        self.mq_env(args, &[])
    }

    /// Run the merge-queue binary with extra environment variables.
    pub fn mq_env(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut command = Command::new(bin());
        command.args(args).current_dir(self.queue());
        for (key, value) in IDENTITY {
            command.env(key, value);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        command.env_remove("MERGE_QUEUE_STATE");
        command.output().unwrap()
    }

    /// Run the binary and require success; returns stdout.
    pub fn mq_ok(&self, args: &[&str]) -> String {
        let output = self.mq(args);
        assert!(
            output.status.success(),
            "merge-queue {args:?} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Run git in `dir` with a fixed identity and no user configuration; panics on failure.
pub fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    command.arg("-C").arg(dir).args(args);
    for (key, value) in IDENTITY {
        command.env(key, value);
    }
    let output = command.output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// Write a donor job file as a donor or the sweep would: to a temporary file in
/// the same directory, then a rename, so a run listing the jobs never reads a
/// half-written record (#2608: an in-place rewrite stopped a run on "unreadable
/// ... EOF while parsing").
pub fn write_job(path: &Path, job: &serde_json::Value) {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_string_pretty(job).unwrap()).unwrap();
    std::fs::rename(&tmp, path).unwrap();
}
