//! Pluggable persistence backends for mergeable profile summaries.

// Pluggable UPLOAD + DOWNLOAD of the mergeable profile SUMMARY — the piece that closes the
// profiling feedback loop on EPHEMERAL CI.
//
// Port of `py/dagrun/sync.py`. On a persistent box the profile store accumulates so the
// planner improves over time; on ephemeral CI each runner starts empty, so nothing is fed back.
// This module lets the runner DOWNLOAD the accumulated summary at start (seeding the planner) and
// UPLOAD this run's contribution at the end, behind a small pluggable [`SyncBackend`] — the same
// "code against an abstraction" pattern as the cgroup / metrics protocols.
//
// Backends: [`LocalDirBackend`] (`local:<dir>`), [`GitBranchBackend`]
// (`git:<url>#<branch>[#<subdir>]`, the ATOMIC reference with retry-on-conflict RMW),
// [`GitHubArtifactsBackend`] (`github-artifacts:<name>[#<owner/repo>]`, NON-atomic — a concurrent
// contribution can occasionally be dropped, acceptable for a statistical summary).
//
// Each backend is scoped, like the CSV store, to ONE `(machine_id, container_class)` identity (the
// summary object it reads/writes is named per identity), so a heterogeneous fleet keeps one summary
// per homogeneous runner class.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::perflog::ProfileFileLock;
use crate::summary::{self, Summary};

/// A sync backend could not complete an upload/download; raised LOUDLY so the caller degrades
/// visibly rather than silently losing the feedback loop.
#[derive(Debug)]
pub struct SyncError(pub String);

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for SyncError {}

fn err<T>(msg: String) -> Result<T, SyncError> {
    Err(SyncError(msg))
}

/// *program* as a file to execute, never through an empty `PATH` entry.
///
/// These backends used to hand `gh`, `git` and `unzip` to a spawn as bare
/// names, so an empty entry ran the working directory's file. A name carrying a
/// slash stands as spelled; a bare one becomes the canonical first
/// executable in a nonempty entry, and a name no nonempty entry holds
/// refuses by name instead. Resolution happens in this process, so a
/// relative entry counts from this process's directory rather than from
/// the fresh checkout the git backend runs its child in, and the bytes
/// survive a non-UTF-8 directory rather than naming its decoy.
///
/// This is the file naming, not an identity: this edition still doesn't
/// resolve a GitHub command or read an account or a host, so a wrapper
/// first on `PATH` is what covers the artifacts backend, and that wrapper
/// applies the host rule where it reads the host.
fn program_in_path(program: &OsStr, path_env: &OsStr) -> Result<OsString, SyncError> {
    if program.is_empty() {
        return err(
            "an empty program name isn't a file to run; name an executable instead".to_string(),
        );
    }
    #[cfg(unix)]
    let slashed = {
        use std::os::unix::ffi::OsStrExt as _;
        program.as_bytes().contains(&b'/')
    };
    #[cfg(not(unix))]
    let slashed = program.to_string_lossy().contains('/');
    if slashed {
        return Ok(program.to_os_string());
    }
    for directory in std::env::split_paths(path_env) {
        if directory.as_os_str().is_empty() {
            continue;
        }
        if let Ok(resolved) = fs::canonicalize(directory.join(program)) {
            if is_executable_file(&resolved) {
                return Ok(resolved.into_os_string());
            }
        }
    }
    let program = program.to_string_lossy();
    err(format!(
        "{program} isn't in a nonempty PATH entry, so nothing here can name the file \
         to run; install it or put its directory on PATH. The bare name isn't \
         spawned instead, because an empty PATH entry would run the working \
         directory's ./{program}"
    ))
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
            return false;
        };
        // X_OK for this process, not any execute bit, as in pid_namespace.
        // SAFETY: `c_path` is a live NUL-terminated string.
        path.is_file() && unsafe { libc::access(c_path.as_ptr(), libc::X_OK) } == 0
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// The `PATH` a backend resolves against: the one a test named, else the
/// process's own, read per spawn so nothing has to mutate it under siblings.
fn path_env(named: &Option<OsString>) -> OsString {
    named
        .clone()
        .unwrap_or_else(|| std::env::var_os("PATH").unwrap_or_default())
}

fn program(named: &Option<OsString>, name: &str) -> Result<OsString, SyncError> {
    program_in_path(OsStr::new(name), &path_env(named))
}

/// How many times [`GitBranchBackend`] re-fetches + re-merges + re-pushes on a rejected push.
const DEFAULT_GIT_RETRIES: usize = 6;

/// The per-identity summary object name a backend reads/writes (mirrors the CSV store's per-machine
/// + per-container file naming).
pub fn summary_object_name(machine_id: &str, container_class: &str) -> String {
    format!("summary_{machine_id}_{container_class}.json")
}

/// Persistence boundary for downloading and publishing mergeable profile summaries.
pub trait SyncBackend {
    /// A short human label for logs (No Silent Failure: the caller prints where it synced).
    fn describe(&self) -> String;
    /// The current stored summary for the identity, or an EMPTY summary when none exists.
    fn download(&self, machine_id: &str, container_class: &str) -> Result<Summary, SyncError>;
    /// Merge `delta` into the stored summary of its identity and return the merged summary.
    fn publish(
        &self,
        delta: &Summary,
        reservoir_cap: usize,
        max_buckets: usize,
    ) -> Result<Summary, SyncError>;
}

// --------------------------------------------------------------------------- local directory

/// Store the summary as a file in a local directory (`local:<dir>`). `publish` is a read-merge-write
/// serialized by the persistent profile-store `flock` protocol, so concurrent local runs do
/// not lose a contribution.
pub struct LocalDirBackend {
    root: PathBuf,
}

impl LocalDirBackend {
    /// Create a backend rooted at `root`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn path(&self, machine_id: &str, container_class: &str) -> PathBuf {
        self.root
            .join(summary_object_name(machine_id, container_class))
    }
}

impl SyncBackend for LocalDirBackend {
    fn describe(&self) -> String {
        format!("local:{}", self.root.display())
    }

    fn download(&self, machine_id: &str, container_class: &str) -> Result<Summary, SyncError> {
        let path = self.path(machine_id, container_class);
        if !path.is_file() {
            return Ok(summary::empty(machine_id, container_class));
        }
        let text = fs::read_to_string(&path).map_err(|e| {
            SyncError(format!(
                "local backend: cannot read {}: {e}",
                path.display()
            ))
        })?;
        summary::from_json(&text)
            .map_err(|e| SyncError(format!("local backend: malformed {}: {e}", path.display())))
    }

    fn publish(
        &self,
        delta: &Summary,
        reservoir_cap: usize,
        max_buckets: usize,
    ) -> Result<Summary, SyncError> {
        fs::create_dir_all(&self.root).map_err(|e| {
            SyncError(format!(
                "local backend: cannot create {}: {e}",
                self.root.display()
            ))
        })?;
        let path = self.path(&delta.machine_id, &delta.container_class);
        let _lock = ProfileFileLock::acquire(&path).map_err(|error| {
            SyncError(format!(
                "local backend: cannot lock {}: {error}",
                path.display()
            ))
        })?;
        let base = self.download(&delta.machine_id, &delta.container_class)?;
        let merged = summary::merge(&base, delta, reservoir_cap, max_buckets)
            .map_err(|e| SyncError(format!("local backend: {e}")))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, summary::to_json(&merged))
            .map_err(|e| SyncError(format!("local backend: write failed: {e}")))?;
        fs::rename(&tmp, &path)
            .map_err(|e| SyncError(format!("local backend: rename failed: {e}")))?;
        Ok(merged)
    }
}

// --------------------------------------------------------------------------- git branch (atomic)

type BeforePush = Box<dyn Fn(usize) + Send + Sync>;

/// Atomic summary backend stored on a dedicated Git branch.
///
/// Publishing uses a private checkout and retries rejected pushes from a newly fetched tip, merging
/// the same delta on each attempt rather than overwriting concurrent contributions.
pub struct GitBranchBackend {
    url: String,
    branch: String,
    subdir: String,
    retries: usize,
    before_push: Option<BeforePush>,
    path_env: Option<OsString>,
}

impl GitBranchBackend {
    /// Create a Git-branch backend for a repository URL, branch, and optional summary subdirectory.
    pub fn new(
        url: impl Into<String>,
        branch: impl Into<String>,
        subdir: impl Into<String>,
    ) -> Self {
        let sd: String = subdir.into();
        let sd = sd.trim_matches('/').to_string();
        Self {
            url: url.into(),
            branch: branch.into(),
            subdir: if sd.is_empty() { ".".to_string() } else { sd },
            retries: DEFAULT_GIT_RETRIES,
            before_push: None,
            path_env: None,
        }
    }

    /// Test hook invoked with the attempt index immediately BEFORE each push, so a test can inject a
    /// conflicting push to exercise retry-on-conflict deterministically.
    pub fn with_before_push(mut self, hook: BeforePush) -> Self {
        self.before_push = Some(hook);
        self
    }

    fn rel(&self, machine_id: &str, container_class: &str) -> String {
        let name = summary_object_name(machine_id, container_class);
        if self.subdir == "." {
            name
        } else {
            format!("{}/{name}", self.subdir)
        }
    }

    fn git(&self, args: &[&str], cwd: &Path) -> Result<std::process::Output, SyncError> {
        Command::new(program(&self.path_env, "git")?)
            .args(args)
            .current_dir(cwd)
            .output()
            .map_err(|e| SyncError(format!("git {}: {e}", args.join(" "))))
    }

    fn git_ok(&self, args: &[&str], cwd: &Path) -> Result<std::process::Output, SyncError> {
        let out = self.git(args, cwd)?;
        if !out.status.success() {
            return err(format!(
                "git {} exited {:?}: {}",
                args.join(" "),
                out.status.code(),
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        Ok(out)
    }

    fn fresh_checkout(&self) -> Result<PathBuf, SyncError> {
        let work = unique_tmp_dir("dagrun-sync-git-")?;
        self.git_ok(&["init", "-q"], &work)?;
        self.git_ok(&["remote", "add", "origin", &self.url], &work)?;
        self.git_ok(&["config", "user.email", "dagrun@example.invalid"], &work)?;
        self.git_ok(&["config", "user.name", "dagrun"], &work)?;
        Ok(work)
    }

    fn fetch_branch(&self, work: &Path) -> Result<bool, SyncError> {
        let out = self.git(
            &["fetch", "-q", "--depth", "1", "origin", &self.branch],
            work,
        )?;
        Ok(out.status.success())
    }
}

impl SyncBackend for GitBranchBackend {
    fn describe(&self) -> String {
        if self.subdir == "." {
            format!("git-branch:{}#{}", self.url, self.branch)
        } else {
            format!("git-branch:{}#{}#{}", self.url, self.branch, self.subdir)
        }
    }

    fn download(&self, machine_id: &str, container_class: &str) -> Result<Summary, SyncError> {
        let work = self.fresh_checkout()?;
        let result = (|| {
            if !self.fetch_branch(&work)? {
                return Ok(summary::empty(machine_id, container_class));
            }
            let rel = self.rel(machine_id, container_class);
            let show = self.git(&["show", &format!("FETCH_HEAD:{rel}")], &work)?;
            if !show.status.success() {
                return Ok(summary::empty(machine_id, container_class));
            }
            let text = String::from_utf8_lossy(&show.stdout).to_string();
            summary::from_json(&text).map_err(|e| {
                SyncError(format!(
                    "git backend: malformed summary on {}: {e}",
                    self.branch
                ))
            })
        })();
        let _ = fs::remove_dir_all(&work);
        result
    }

    fn publish(
        &self,
        delta: &Summary,
        reservoir_cap: usize,
        max_buckets: usize,
    ) -> Result<Summary, SyncError> {
        let rel = self.rel(&delta.machine_id, &delta.container_class);
        let mut last_err = String::new();
        for attempt in 0..self.retries {
            let work = self.fresh_checkout()?;
            let result = (|| -> Result<Option<Summary>, SyncError> {
                let had = self.fetch_branch(&work)?;
                let base = if had {
                    self.git_ok(&["checkout", "-q", "-f", "FETCH_HEAD"], &work)?;
                    self.download(&delta.machine_id, &delta.container_class)?
                } else {
                    summary::empty(&delta.machine_id, &delta.container_class)
                };
                let merged = summary::merge(&base, delta, reservoir_cap, max_buckets)
                    .map_err(|e| SyncError(format!("git backend: {e}")))?;
                let target = work.join(&rel);
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)
                        .map_err(|e| SyncError(format!("git backend: mkdir failed: {e}")))?;
                }
                fs::write(&target, summary::to_json(&merged))
                    .map_err(|e| SyncError(format!("git backend: write failed: {e}")))?;
                self.git_ok(&["add", &rel], &work)?;
                let msg = format!(
                    "profile-summary: {}/{}",
                    delta.machine_id, delta.container_class
                );
                self.git_ok(&["commit", "-q", "-m", &msg], &work)?;
                if let Some(hook) = &self.before_push {
                    hook(attempt);
                }
                let push =
                    self.git(&["push", "origin", &format!("HEAD:{}", self.branch)], &work)?;
                if push.status.success() {
                    return Ok(Some(merged));
                }
                Err(SyncError(
                    String::from_utf8_lossy(&push.stderr).trim().to_string(),
                ))
            })();
            let _ = fs::remove_dir_all(&work);
            match result {
                Ok(Some(merged)) => return Ok(merged),
                Ok(None) => {}
                Err(e) => last_err = e.0,
            }
        }
        err(format!(
            "git backend: push to {} rejected after {} attempts (last: {last_err})",
            self.branch, self.retries
        ))
    }
}

fn unique_tmp_dir(prefix: &str) -> Result<PathBuf, SyncError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let path = std::env::temp_dir().join(format!("{prefix}{}-{nanos}", std::process::id()));
    fs::create_dir_all(&path)
        .map_err(|e| SyncError(format!("cannot create temp dir {}: {e}", path.display())))?;
    Ok(path)
}

// --------------------------------------------------------------------------- github actions artifacts

/// Non-atomic summary backend staged through GitHub Actions artifacts.
///
/// Downloads use the `gh` command. Publishing writes a merged summary to a local staging file for
/// a workflow artifact-upload step.
pub struct GitHubArtifactsBackend {
    name: String,
    repo: Option<String>,
    staging_dir: PathBuf,
    path_env: Option<OsString>,
}

impl GitHubArtifactsBackend {
    /// Create an artifact backend, inferring the repository from the environment when omitted.
    pub fn new(name: impl Into<String>, repo: Option<String>) -> Self {
        let repo = repo.or_else(|| std::env::var("GITHUB_REPOSITORY").ok());
        Self {
            name: name.into(),
            repo,
            staging_dir: PathBuf::from("."),
            path_env: None,
        }
    }

    fn require_repo(&self) -> Result<&str, SyncError> {
        self.repo.as_deref().ok_or_else(|| {
            SyncError(
                "github-artifacts backend: no repo — pass github-artifacts:<name>#<owner/repo> or \
                 set $GITHUB_REPOSITORY"
                    .to_string(),
            )
        })
    }
}

impl SyncBackend for GitHubArtifactsBackend {
    fn describe(&self) -> String {
        match &self.repo {
            Some(r) => format!("github-artifacts:{}#{r}", self.name),
            None => format!("github-artifacts:{}", self.name),
        }
    }

    fn download(&self, machine_id: &str, container_class: &str) -> Result<Summary, SyncError> {
        let repo = self.require_repo()?;
        let gh = program(&self.path_env, "gh")?;
        let listing = Command::new(&gh)
            .args([
                "api",
                &format!("repos/{repo}/actions/artifacts"),
                "--paginate",
            ])
            .output()
            .map_err(|e| SyncError(format!("github-artifacts backend: `gh api` failed: {e}")))?;
        if !listing.status.success() {
            return err(format!(
                "github-artifacts backend: listing artifacts failed: {}",
                String::from_utf8_lossy(&listing.stderr).trim()
            ));
        }
        let payload: serde_json::Value = serde_json::from_slice(&listing.stdout)
            .map_err(|e| SyncError(format!("github-artifacts backend: bad artifacts JSON: {e}")))?;
        let arts = match payload.get("artifacts").and_then(|v| v.as_array()) {
            Some(a) => a,
            None => return Ok(summary::empty(machine_id, container_class)),
        };
        let latest = select_latest_artifact(arts, &self.name);
        let artifact_id = match latest.and_then(|a| a.get("id")).and_then(|v| v.as_i64()) {
            Some(id) => id,
            None => return Ok(summary::empty(machine_id, container_class)),
        };
        let work = unique_tmp_dir("dagrun-sync-gha-")?;
        let result = (|| {
            let zip_path = work.join("artifact.zip");
            let zip = Command::new(&gh)
                .args([
                    "api",
                    &format!("repos/{repo}/actions/artifacts/{artifact_id}/zip"),
                ])
                .output()
                .map_err(|e| {
                    SyncError(format!("github-artifacts backend: download failed: {e}"))
                })?;
            if !zip.status.success() {
                return err(format!(
                    "github-artifacts backend: download of artifact {artifact_id} failed: {}",
                    String::from_utf8_lossy(&zip.stderr).trim()
                ));
            }
            fs::write(&zip_path, &zip.stdout).map_err(|e| {
                SyncError(format!("github-artifacts backend: write zip failed: {e}"))
            })?;
            let unzip = Command::new(program(&self.path_env, "unzip")?)
                .args(["-o", "-q"])
                .arg(&zip_path)
                .arg("-d")
                .arg(&work)
                .output()
                .map_err(|e| SyncError(format!("github-artifacts backend: `unzip` failed: {e}")))?;
            if !unzip.status.success() {
                return err(format!(
                    "github-artifacts backend: unzip failed: {}",
                    String::from_utf8_lossy(&unzip.stderr).trim()
                ));
            }
            let member = work.join(summary_object_name(machine_id, container_class));
            if !member.is_file() {
                return Ok(summary::empty(machine_id, container_class));
            }
            let text = fs::read_to_string(&member)
                .map_err(|e| SyncError(format!("github-artifacts backend: read failed: {e}")))?;
            summary::from_json(&text)
                .map_err(|e| SyncError(format!("github-artifacts backend: malformed summary: {e}")))
        })();
        let _ = fs::remove_dir_all(&work);
        result
    }

    fn publish(
        &self,
        delta: &Summary,
        reservoir_cap: usize,
        max_buckets: usize,
    ) -> Result<Summary, SyncError> {
        let base = self.download(&delta.machine_id, &delta.container_class)?;
        let merged = summary::merge(&base, delta, reservoir_cap, max_buckets)
            .map_err(|e| SyncError(format!("github-artifacts backend: {e}")))?;
        let path = self.staging_dir.join(summary_object_name(
            &delta.machine_id,
            &delta.container_class,
        ));
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                SyncError(format!(
                    "github-artifacts backend: staging mkdir failed: {e}"
                ))
            })?;
        }
        let mut file = fs::File::create(&path).map_err(|e| {
            SyncError(format!(
                "github-artifacts backend: staging write failed: {e}"
            ))
        })?;
        file.write_all(summary::to_json(&merged).as_bytes())
            .map_err(|e| {
                SyncError(format!(
                    "github-artifacts backend: staging write failed: {e}"
                ))
            })?;
        Ok(merged)
    }
}

/// Select the newest non-expired artifact with an exact matching name.
pub fn select_latest_artifact<'a>(
    artifacts: &'a [serde_json::Value],
    name: &str,
) -> Option<&'a serde_json::Value> {
    let mut best: Option<&serde_json::Value> = None;
    let mut best_created = String::new();
    for art in artifacts {
        if art.get("name").and_then(|v| v.as_str()) != Some(name) {
            continue;
        }
        if art
            .get("expired")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            continue;
        }
        let created = art.get("created_at").and_then(|v| v.as_str()).unwrap_or("");
        if best.is_none() || created > best_created.as_str() {
            best = Some(art);
            best_created = created.to_string();
        }
    }
    best
}

// --------------------------------------------------------------------------- spec parsing

/// Parse a `--profile-sync` specification into a concrete backend.
///
/// Supported forms are `local:<dir>`, `git:<url>#<branch>[#<subdir>]`, and
/// `github-artifacts:<name>[#<repo>]`.
pub fn parse_backend(spec: &str) -> Result<Box<dyn SyncBackend>, SyncError> {
    let (scheme, rest) = match spec.split_once(':') {
        Some(x) => x,
        None => {
            return err(format!(
                "invalid --profile-sync spec {spec:?}: expected '<scheme>:<...>' \
                 (local:, git:, github-artifacts:)"
            ))
        }
    };
    match scheme {
        "local" => {
            if rest.is_empty() {
                return err("invalid local spec: expected 'local:<dir>'".to_string());
            }
            Ok(Box::new(LocalDirBackend::new(rest)))
        }
        "git" => {
            let parts: Vec<&str> = rest.split('#').collect();
            if parts.len() < 2 || parts[0].is_empty() || parts[1].is_empty() {
                return err(
                    "invalid git spec: expected 'git:<url>#<branch>[#<subdir>]'".to_string()
                );
            }
            let subdir = if parts.len() >= 3 && !parts[2].is_empty() {
                parts[2]
            } else {
                "."
            };
            Ok(Box::new(GitBranchBackend::new(parts[0], parts[1], subdir)))
        }
        "github-artifacts" => {
            let (name, repo) = match rest.split_once('#') {
                Some((n, r)) => (n, Some(r.to_string())),
                None => (rest, None),
            };
            if name.is_empty() {
                return err(
                    "invalid github-artifacts spec: expected 'github-artifacts:<name>[#<owner/repo>]'"
                        .to_string(),
                );
            }
            Ok(Box::new(GitHubArtifactsBackend::new(name, repo)))
        }
        other => err(format!(
            "unknown --profile-sync scheme {other:?}: supported schemes are \
             local:, git:, github-artifacts:"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::summary::{self, DEFAULT_MAX_BUCKETS, DEFAULT_RESERVOIR_K};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    const MID: &str = "m";
    const CC: &str = "affinity8_cpu-max-max";

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let p =
            std::env::temp_dir().join(format!("dagrun-test-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&p).unwrap();
        p
    }

    fn delta(step: &str, elapsed: f64) -> Summary {
        let mut r = HashMap::new();
        r.insert("step".to_string(), step.to_string());
        r.insert("inner_jobs".to_string(), "1".to_string());
        r.insert("elapsed_s".to_string(), format!("{elapsed:.3}"));
        r.insert("peak_bytes".to_string(), "1000".to_string());
        r.insert("pct_other".to_string(), "0.000".to_string());
        summary::summary_from_rows(
            &[r],
            MID,
            CC,
            Some(8),
            DEFAULT_RESERVOIR_K,
            DEFAULT_MAX_BUCKETS,
        )
    }

    fn pub_delta(b: &dyn SyncBackend, step: &str, elapsed: f64) -> Summary {
        b.publish(
            &delta(step, elapsed),
            DEFAULT_RESERVOIR_K,
            DEFAULT_MAX_BUCKETS,
        )
        .unwrap()
    }

    #[test]
    fn parse_backend_dispatch_and_rejects() {
        assert_eq!(
            parse_backend("local:/tmp/x").unwrap().describe(),
            "local:/tmp/x"
        );
        assert!(parse_backend("git:/tmp/repo#data").is_ok());
        assert!(parse_backend("git:/tmp/repo#data#sub/dir").is_ok());
        assert!(parse_backend("github-artifacts:sum#o/r").is_ok());
        for spec in [
            "",
            "nonsense",
            "local:",
            "git:/tmp/repo",
            "git:#branch",
            "s3:",
            "s3:bucket/prefix",
            "bogus:x",
        ] {
            assert!(parse_backend(spec).is_err(), "{spec} should be rejected");
        }
    }

    #[test]
    fn select_latest_artifact_picks_newest_non_expired() {
        let arts: Vec<serde_json::Value> = serde_json::from_str(
            r#"[
            {"name":"sum","id":1,"created_at":"2026-01-01T00:00:00Z","expired":false},
            {"name":"sum","id":2,"created_at":"2026-02-01T00:00:00Z","expired":false},
            {"name":"sum","id":3,"created_at":"2026-03-01T00:00:00Z","expired":true},
            {"name":"other","id":4,"created_at":"2026-04-01T00:00:00Z","expired":false}]"#,
        )
        .unwrap();
        let latest = select_latest_artifact(&arts, "sum").unwrap();
        assert_eq!(latest.get("id").unwrap().as_i64(), Some(2));
        assert!(select_latest_artifact(&arts, "missing").is_none());
    }

    #[test]
    fn local_backend_roundtrip_and_accumulate() {
        let dir = unique_dir("local");
        let b = LocalDirBackend::new(dir.join("store"));
        assert_eq!(summary::summary_stats(&b.download(MID, CC).unwrap()).0, 0);
        pub_delta(&b, "g.a", 1.0);
        pub_delta(&b, "g.b", 2.0);
        let (buckets, total, _) = summary::summary_stats(&b.download(MID, CC).unwrap());
        assert_eq!((buckets, total), (2, 2));
        let _ = fs::remove_dir_all(&dir);
    }

    fn init_bare(path: &Path) -> String {
        Command::new(program(&None, "git").unwrap())
            .args(["init", "--bare", "-q"])
            .arg(path)
            .output()
            .unwrap();
        path.to_string_lossy().to_string()
    }

    #[test]
    fn git_backend_roundtrip_and_subdir() {
        let dir = unique_dir("git");
        let url = init_bare(&dir.join("bare.git"));
        let b = GitBranchBackend::new(url.clone(), "profile-data", ".");
        assert_eq!(summary::summary_stats(&b.download(MID, CC).unwrap()).0, 0);
        pub_delta(&b, "g.a", 1.0);
        assert_eq!(
            summary::summary_stats(&b.download(MID, CC).unwrap()),
            (1, 1, 1)
        );
        pub_delta(&b, "g.b", 2.0);
        assert_eq!(
            summary::summary_stats(&b.download(MID, CC).unwrap()),
            (2, 2, 1)
        );

        let url2 = init_bare(&dir.join("bare2.git"));
        let sub = GitBranchBackend::new(url2, "profile-data", "nested/profiles");
        pub_delta(&sub, "g.a", 1.0);
        assert_eq!(
            summary::summary_stats(&sub.download(MID, CC).unwrap()),
            (1, 1, 1)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_backend_retry_on_conflict_does_not_clobber() {
        let dir = unique_dir("gitconf");
        let url = init_bare(&dir.join("bare.git"));
        let url_for_hook = url.clone();
        let fired = Arc::new(AtomicBool::new(false));
        let fired_hook = Arc::clone(&fired);
        let hook: BeforePush = Box::new(move |_attempt| {
            // Simulate a concurrent contributor landing on the branch before our first push.
            if !fired_hook.swap(true, Ordering::SeqCst) {
                let concurrent = GitBranchBackend::new(url_for_hook.clone(), "profile-data", ".");
                pub_delta(&concurrent, "g.concurrent", 9.0);
            }
        });
        let ours = GitBranchBackend::new(url.clone(), "profile-data", ".").with_before_push(hook);
        let merged = pub_delta(&ours, "g.ours", 1.0);
        let steps: std::collections::BTreeSet<String> =
            merged.buckets.keys().map(|(s, _, _)| s.clone()).collect();
        assert_eq!(
            steps,
            ["g.concurrent".to_string(), "g.ours".to_string()]
                .into_iter()
                .collect()
        );
        assert!(fired.load(Ordering::SeqCst));
        let final_ = GitBranchBackend::new(url, "profile-data", ".")
            .download(MID, CC)
            .unwrap();
        let final_steps: std::collections::BTreeSet<String> =
            final_.buckets.keys().map(|(s, _, _)| s.clone()).collect();
        assert_eq!(final_steps.len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn sync_programs_never_come_from_an_empty_path_entry() {
        // The artifacts backend handed a bare `gh` to a spawn, so an
        // empty entry ran ./gh while Python's backend refused one.
        // Planted gh, git and unzip files in the working directory are
        // what make the refusal mean something — without them, deleting
        // the empty-entry skip would usually refuse in exactly the same
        // way — and a real artifact carries the download through the
        // second gh call and unzip, which an empty list never reached.
        // The working directory belongs to a child copy of this test
        // binary, since tests share this process's directory.
        use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
        use std::os::unix::fs::PermissionsExt as _;
        // The marker is what says this copy is the child, not the
        // variable alone: an ambient DAGRUN_SYNC_PATH_TEST_DIR used
        // to make the first copy run in whatever directory it named,
        // so a value without the parent's marker is ignored here and
        // overwritten for the child below.
        let child_dir = std::env::var_os("DAGRUN_SYNC_PATH_TEST_DIR")
            .map(PathBuf::from)
            .filter(|dir| dir.join(".sync-path-child").is_file());
        let Some(dir) = child_dir else {
            let dir = unique_dir("path");
            fs::write(dir.join(".sync-path-child"), "").unwrap();
            let output = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "sync::tests::sync_programs_never_come_from_an_empty_path_entry",
                    "--nocapture",
                ])
                .env("DAGRUN_SYNC_PATH_TEST_DIR", &dir)
                .current_dir(&dir)
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            );
            // Libtest exits 0 when a filter matches nothing, so the
            // exit alone would let a rename turn this vacuous in
            // silence: the child has to say it ran this one test.
            assert!(
                stdout.contains("running 1 test")
                    && stdout
                        .contains("sync::tests::sync_programs_never_come_from_an_empty_path_entry")
                    && stdout.contains("1 passed; 0 failed"),
                "the child didn't run exactly this test:\n{stdout}"
            );
            let _ = fs::remove_dir_all(&dir);
            return;
        };
        let record = dir.join("record");
        let stray = dir.join("stray");
        // A child writes each fake, since a sibling thread's fork can
        // otherwise hold this process's write descriptor and make the
        // backend's own exec fail with "Text file busy".
        let fake = |path: &Path, log: &Path, body: &str| {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = format!(
                "#!/bin/sh\nprintf '%s %s\\n' \"$0\" \"$*\" >> '{}'\n{body}",
                log.display()
            );
            let mut child = Command::new("/bin/sh")
                .args(["-c", "exec /bin/cat > \"$1\"", "sh"])
                .arg(path)
                .stdin(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(text.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success(), "writing {path:?}");
            fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
        };
        for name in ["gh", "git", "unzip"] {
            fake(&dir.join(name), &stray, "exit 0\n");
        }
        let summary_file = dir.join("summary.json");
        fs::write(&summary_file, summary::to_json(&delta("g.a", 1.0))).unwrap();
        let member = summary_object_name(MID, CC);
        fake(
            &dir.join("tools/gh"),
            &record,
            "case \"$2\" in\n  */zip) printf 'zip-bytes' ;;\n  *) printf '%s' \
             '{\"artifacts\":[{\"name\":\"sum\",\"id\":7,\
             \"created_at\":\"2026-02-01T00:00:00Z\",\"expired\":false}]}' ;;\nesac\n",
        );
        fake(
            &dir.join("tools/unzip"),
            &record,
            &format!("/bin/cp '{}' \"$5/{member}\"\n", summary_file.display()),
        );
        fake(
            &dir.join("tools/git"),
            &record,
            &format!(
                "if [ \"$1\" = show ]; then /bin/cat '{}'; fi\nexit 0\n",
                summary_file.display()
            ),
        );

        let mut backend = GitHubArtifactsBackend::new("sum", Some("o/r".into()));
        backend.path_env = Some(":/nope".into());
        let why = backend.download(MID, CC).unwrap_err().0;
        assert!(why.contains("gh isn't in a nonempty PATH"), "{why}");
        assert!(!record.exists() && !stray.exists());
        // gh on PATH and unzip only in the working directory: the
        // listing and the zip run, and then unzip refuses by name.
        fake(
            &dir.join("gh-only/gh"),
            &record,
            &format!("exec '{}' \"$@\"\n", dir.join("tools/gh").display()),
        );
        backend.path_env = Some(format!(":{}", dir.join("gh-only").display()).into());
        let why = backend.download(MID, CC).unwrap_err().0;
        assert!(why.contains("unzip isn't in a nonempty PATH"), "{why}");
        assert!(!stray.exists(), "the planted unzip ran");
        // The whole download, with the empty entry still in front.
        let _ = fs::remove_file(&record);
        backend.path_env = Some(format!(":{}", dir.join("tools").display()).into());
        assert_eq!(
            summary::summary_stats(&backend.download(MID, CC).unwrap()),
            (1, 1, 1)
        );
        let calls = fs::read_to_string(&record).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert_eq!(lines.len(), 3, "{calls}");
        assert!(
            lines[0].contains("tools/gh api repos/o/r/actions/artifacts --paginate"),
            "{calls}"
        );
        assert!(
            lines[1].contains("tools/gh api repos/o/r/actions/artifacts/7/zip"),
            "{calls}"
        );
        assert!(lines[2].contains("tools/unzip -o -q"), "{calls}");

        // The git backend resolves its git the same way, in a fresh
        // checkout whose directory isn't this one.
        let mut git = GitBranchBackend::new("unused", "profile-data", ".");
        git.path_env = Some(":/nope".into());
        let why = git.download(MID, CC).unwrap_err().0;
        assert!(why.contains("git isn't in a nonempty PATH"), "{why}");
        assert!(!stray.exists(), "the planted git ran");
        let _ = fs::remove_file(&record);
        git.path_env = Some(format!(":{}", dir.join("tools").display()).into());
        assert_eq!(
            summary::summary_stats(&git.download(MID, CC).unwrap()),
            (1, 1, 1)
        );
        let calls = fs::read_to_string(&record).unwrap();
        for want in [
            "tools/git init",
            "tools/git remote add",
            "tools/git fetch",
            "tools/git show FETCH_HEAD:",
        ] {
            assert!(calls.contains(want), "{want} not in {calls}");
        }
        assert!(!stray.exists());
        // A publish, not only a download: the tools git plants an
        // executable ./git in the fresh checkout on checkout, the way
        // a fetched branch carrying one would, and the add, commit and
        // push that run in that checkout behind the empty entry still
        // have to be the tools git. Python's backend ran the planted
        // file for exactly those calls before it resolved git here.
        fake(
            &dir.join("tools/git"),
            &record,
            &format!(
                "if [ \"$1\" = checkout ]; then printf '#!/bin/sh\\nprintf x >> {} \\n' \
                 > ./git; /bin/chmod 755 ./git; fi\n\
                 if [ \"$1\" = show ]; then exit 1; fi\nexit 0\n",
                stray.display()
            ),
        );
        let _ = fs::remove_file(&record);
        assert_eq!(
            summary::summary_stats(&pub_delta(&git, "g.b", 1.0)),
            (1, 1, 1)
        );
        let calls = fs::read_to_string(&record).unwrap();
        let lines: Vec<&str> = calls.lines().collect();
        assert!(
            lines.iter().all(|line| line.contains("tools/git ")),
            "{calls}"
        );
        for (line, want) in lines[lines.len() - 3..].iter().zip([
            "tools/git add ",
            "tools/git commit -q -m profile-summary: ",
            "tools/git push origin HEAD:profile-data",
        ]) {
            assert!(line.contains(want), "{want} not in {line}");
        }
        assert!(!stray.exists(), "the checkout's planted ./git ran");

        // Slash names stand, empty ones refuse, and a non-UTF-8 entry
        // names its own file rather than the replacement-character decoy.
        assert_eq!(
            program_in_path(OsStr::new("./gh"), OsStr::new(":/nope")).unwrap(),
            "./gh"
        );
        assert!(program_in_path(OsStr::new(""), OsStr::new("")).is_err());
        let mut bad = dir.clone().into_os_string().into_vec();
        bad.extend_from_slice(b"/bad-\xff");
        let bad = PathBuf::from(OsString::from_vec(bad));
        fake(&bad.join("git"), &record, "");
        fake(&dir.join("bad-\u{fffd}/git"), &stray, "");
        let resolved = program_in_path(OsStr::new("git"), bad.as_os_str()).unwrap();
        assert!(
            resolved.as_bytes().ends_with(b"bad-\xff/git"),
            "{resolved:?}"
        );
        // A relative entry counts from this process's directory, which
        // the child owns, so tools is right here.
        assert_eq!(
            program_in_path(OsStr::new("gh"), OsStr::new("tools")).unwrap(),
            fs::canonicalize(dir.join("tools/gh"))
                .unwrap()
                .into_os_string()
        );
    }
}
