//! The executor seam: host processes, or one ephemeral digest-pinned
//! container per attempt with the supervisor outside it (#3008
//! job-farm-prototype; design in
//! `ai_docs/plans/2026-12-12-job-farm-containers-wan.md`).
//!
//! A submitter names a profile, never an image, mount, network, or
//! runtime. The worker never pulls, so registry credentials stay in the
//! runtime's own auth store and never enter farmd records, argv, or logs.
//! Containers get no network, no runtime socket, a read-only root, and
//! exactly the attempt work directory (writable) and verified checkout
//! (read-only). Only the ID the runtime recorded for the attempt farmd
//! spawned is ever stopped or removed — never a name search or a prune.
//! Docker shares the CLI shape and is unproven live; a deterministic OCI
//! runner whose limits are not enforced is discovered and refused.

use crate::*;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

fn host_kind() -> String {
    "host".into()
}
fn pids_default() -> u64 {
    512
}

/// How one worker profile runs. `host` (default), `podman`, `docker`, or
/// `oci-runner` (doctor/inspect only; jobs refuse, limits unenforced).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Executor {
    /// Executor kind.
    #[serde(default = "host_kind")]
    pub kind: String,
    /// Digest-pinned image `name@sha256:<64 hex>`; tags refuse.
    #[serde(default)]
    pub image: Option<String>,
    /// Runtime binary; defaults to the kind for podman/docker, required
    /// for `oci-runner` (this tree settles no name for it).
    #[serde(default)]
    pub binary: Option<String>,
    /// Container pids limit (default 512).
    #[serde(default = "pids_default")]
    pub pids: u64,
    /// Podman only: isolated storage directory (holds `root/` and
    /// `run/`), so a worker need not share the operator's store.
    #[serde(default)]
    pub storage_root: Option<PathBuf>,
}

impl Default for Executor {
    fn default() -> Self {
        Executor {
            kind: host_kind(),
            image: None,
            binary: None,
            pids: pids_default(),
            storage_root: None,
        }
    }
}

/// `name@sha256:<64 lowercase hex>` with no tag on the last component.
/// A registry port (`host:5000/img@sha256:...`) is not a tag.
pub fn digest_pinned(image: &str) -> bool {
    let Some((name, digest)) = image.split_once('@') else {
        return false;
    };
    let last = name.rsplit('/').next().unwrap_or("");
    !name.is_empty()
        && !name.contains(char::is_whitespace)
        && !name.starts_with('-')
        && !last.is_empty()
        && !last.contains(':')
        && digest.len() == 71
        && digest.starts_with("sha256:")
        && digest[7..]
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

impl Executor {
    /// Runtime binary name or path.
    pub fn binary(&self) -> String {
        self.binary.clone().unwrap_or_else(|| self.kind.clone())
    }
    /// Validate one profile's executor at config load.
    pub fn validate(&self, profile: &str, argv: &[String]) -> Result<(), String> {
        let bad = |why: String| Err(format!("bad-config: profile {profile}: {why}"));
        match self.kind.as_str() {
            "host" => {
                if self.image.is_some() || self.binary.is_some() || self.storage_root.is_some() {
                    return bad("host executor takes no image, binary, or storage_root".into());
                }
            }
            "podman" | "docker" | "oci-runner" => {
                let image = self.image.as_deref().unwrap_or("");
                if !digest_pinned(image) {
                    return bad(format!(
                        "image-not-digest-pinned: {image:?}, want name@sha256:<64 hex>, no tag"
                    ));
                }
                if !(1..=65_536).contains(&self.pids) {
                    return bad(format!("pids {} out of 1..=65536", self.pids));
                }
                if !argv.first().is_some_and(|a| a.starts_with('/')) {
                    return bad("container argv[0] must be an absolute in-container path".into());
                }
                if self.kind == "oci-runner" && self.binary.is_none() {
                    return bad("oci-runner needs an explicit binary path".into());
                }
                if self.kind != "podman" && self.storage_root.is_some() {
                    return bad("storage_root is podman only".into());
                }
                if self.storage_root.as_ref().is_some_and(|p| !p.is_absolute()) {
                    return bad("storage_root must be absolute".into());
                }
                if self
                    .binary
                    .as_ref()
                    .is_some_and(|b| b.is_empty() || b.starts_with('-'))
                {
                    return bad("bad runtime binary".into());
                }
            }
            other => return bad(format!("unknown executor kind {other:?}")),
        }
        Ok(())
    }
    fn base_args(&self) -> Vec<String> {
        match (&self.kind[..], &self.storage_root) {
            ("podman", Some(root)) => vec![
                "--root".into(),
                root.join("root").to_string_lossy().into_owned(),
                "--runroot".into(),
                root.join("run").to_string_lossy().into_owned(),
            ],
            _ => vec![],
        }
    }
    fn command(&self, args: &[String]) -> Command {
        let mut c = Command::new(self.binary());
        c.args(self.base_args()).args(args);
        if self.storage_root.is_some() {
            // An inherited store config would contradict the isolated
            // root this profile configured.
            c.env_remove("CONTAINERS_STORAGE_CONF")
                .env_remove("CONTAINERS_CONF_OVERRIDE");
        }
        c
    }
    /// One bounded runtime CLI call: overall deadline, capped output,
    /// its own process group so a hung CLI cannot outlive the call.
    fn call(&self, args: &[String]) -> Result<(bool, String), String> {
        let mut cmd = self.command(args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "runtime-absent: {} binary {:?}: {e}",
                self.kind,
                self.binary()
            )
        })?;
        let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        fn drain(r: &mut dyn Read) -> String {
            let mut b = Vec::new();
            let _ = r.take(2_097_153).read_to_end(&mut b);
            String::from_utf8_lossy(&b).into_owned()
        }
        let t = std::thread::spawn(move || drain(&mut out));
        let te = std::thread::spawn(move || drain(&mut err));
        let deadline = Instant::now() + Duration::from_secs(15);
        let status = loop {
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => {
                    let pid = child.id() as i32;
                    if pid > 1 {
                        unsafe { libc::kill(-pid, libc::SIGKILL) };
                    }
                    let _ = child.wait();
                    return Err(format!("runtime-timeout: {} {:?}", self.kind, args.first()));
                }
            }
        };
        let stdout = t.join().unwrap_or_default();
        let stderr = te.join().unwrap_or_default();
        Ok((
            status.success(),
            if status.success() {
                stdout
            } else {
                format!("{stdout}{stderr}")
            },
        ))
    }
}

/// What doctor and preflight learn from a runtime.
#[derive(Debug, Default)]
pub struct RuntimeInfo {
    /// Version string, as reported.
    pub version: String,
    /// Rootless, where the runtime says so.
    pub rootless: bool,
    /// Storage root, where reported.
    pub storage: String,
    /// Storage driver, where reported.
    pub driver: String,
    /// Host architecture, normalised (`amd64`, `arm64`).
    pub arch: String,
}

fn norm_arch(a: &str) -> String {
    match a {
        "x86_64" => "amd64".into(),
        "aarch64" => "arm64".into(),
        other => other.into(),
    }
}

impl Executor {
    fn info(&self) -> Result<RuntimeInfo, String> {
        let args: Vec<String> = match self.kind.as_str() {
            "podman" => ["info", "--format", "json"].map(String::from).into(),
            "docker" => ["info", "--format", "{{json .}}"].map(String::from).into(),
            _ => return Err(format!("{} has no info call here", self.kind)),
        };
        let (ok, out) = self.call(&args)?;
        if !ok {
            return Err(format!(
                "runtime-unavailable: {} info: {}",
                self.kind,
                truncate_str(&clean_text(out.trim()), 500)
            ));
        }
        let v: serde_json::Value = serde_json::from_str(&out)
            .map_err(|e| format!("runtime-unavailable: {} info is not JSON: {e}", self.kind))?;
        let s = |p: &[&str]| {
            p.iter()
                .fold(&v, |x, k| &x[*k])
                .as_str()
                .unwrap_or("")
                .to_string()
        };
        Ok(if self.kind == "podman" {
            RuntimeInfo {
                version: s(&["version", "Version"]),
                rootless: v["host"]["security"]["rootless"].as_bool().unwrap_or(false),
                storage: s(&["store", "graphRoot"]),
                driver: s(&["store", "graphDriverName"]),
                arch: norm_arch(&s(&["host", "arch"])),
            }
        } else {
            RuntimeInfo {
                version: s(&["ServerVersion"]),
                rootless: v["SecurityOptions"].as_array().is_some_and(|a| {
                    a.iter()
                        .any(|x| x.as_str().is_some_and(|x| x.contains("rootless")))
                }),
                storage: s(&["DockerRootDir"]),
                driver: s(&["Driver"]),
                arch: norm_arch(&s(&["Architecture"])),
            }
        })
    }
    fn image_present(&self, info: &RuntimeInfo) -> Result<String, String> {
        let image = self.image.clone().unwrap_or_default();
        let (ok, out) = self.call(&["image".into(), "inspect".into(), image.clone()])?;
        if !ok {
            return Err(format!(
                "image-absent: {image} is not in the {} store and farmd never pulls: {}",
                self.kind,
                truncate_str(&clean_text(out.trim()), 300)
            ));
        }
        let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
        let d = if v.is_array() { &v[0] } else { &v };
        let digest = image.split_once('@').map(|x| x.1).unwrap_or("");
        let named = d["Digest"].as_str() == Some(digest)
            || d["RepoDigests"]
                .as_array()
                .is_some_and(|a| a.iter().any(|x| x.as_str() == Some(&image)));
        if !named {
            return Err(format!(
                "image-digest-mismatch: store does not name {image}"
            ));
        }
        let arch = norm_arch(d["Architecture"].as_str().unwrap_or(""));
        if !arch.is_empty() && arch != info.arch {
            return Err(format!(
                "image-arch-mismatch: image {arch}, host {}",
                info.arch
            ));
        }
        if d["Os"].as_str().is_some_and(|o| o != "linux") {
            return Err(format!("image-os-mismatch: {:?}", d["Os"]));
        }
        Ok(format!(
            "image {image} present ({} bytes, {arch})",
            d["Size"].as_u64().unwrap_or(0)
        ))
    }
    /// Preflight one container attempt: present, rootless, pinned image
    /// present for this architecture. Failure is could-not-run by name,
    /// never a pull, a tag, or a host fallback.
    pub fn preflight(&self) -> Result<RuntimeInfo, String> {
        if self.kind == "oci-runner" {
            return Err("oci-runner-unenforced-limits: its memory setting does not enforce a bound, its CPU count is a presented shape, and it has no pids limit; jobs refuse until an outer cgroup enforces declared resources".into());
        }
        let info = self.info()?;
        if !info.rootless {
            return Err(format!(
                "runtime-rootful: {} is not rootless; farmd runs as the normal user and a rootful socket is root authority",
                self.kind
            ));
        }
        self.image_present(&info)?;
        Ok(info)
    }
    /// Doctor lines for one executor. Runs no job, pulls nothing, starts
    /// no container; every missing capability is a named line.
    pub fn doctor(&self, label: &str) -> Vec<String> {
        let mut lines = vec![format!("{label}: executor {}", self.kind)];
        match self.kind.as_str() {
            "host" => lines.push(
                "  host processes, proven process group; accident boundary, trusted code only"
                    .into(),
            ),
            "oci-runner" => {
                let image = self.image.clone().unwrap_or_default();
                match self.call(&["oci".into(), "inspect".into(), image.clone()]) {
                    Ok((true, out)) => lines.extend(
                        out.lines()
                            .take(6)
                            .map(|l| format!("  {}", truncate_str(&clean_text(l), 200))),
                    ),
                    Ok((false, out)) => lines.push(format!(
                        "  image-absent or inspect refused: {}",
                        truncate_str(&clean_text(out.trim()), 300)
                    )),
                    Err(e) => lines.push(format!("  {e}")),
                }
                lines.push(format!("  binary {:?}; jobs refuse: oci-runner-unenforced-limits (memory not enforced, CPU a presented shape, no pids limit)", self.binary()));
            }
            _ => {
                match self.info() {
                    Err(e) => lines.push(format!("  {e}")),
                    Ok(info) => {
                        lines.push(format!(
                            "  {} {} binary {:?} rootless={} arch={} storage={} driver={}",
                            self.kind,
                            info.version,
                            self.binary(),
                            info.rootless,
                            info.arch,
                            info.storage,
                            info.driver
                        ));
                        if !info.rootless {
                            lines.push("  runtime-rootful: jobs refuse".into());
                        }
                        if self.kind == "docker" {
                            lines.push("  docker is a fake-CLI contract in tests, unproven live in this tree".into());
                        }
                        if self.image.is_some() {
                            lines.push(format!(
                                "  {}",
                                self.image_present(&info).unwrap_or_else(|e| e)
                            ));
                        }
                        lines.push("  capabilities: no network, read-only root, cap-drop ALL, CPU/memory/pids limits; no enforced disk quota, farmd never pulls or prunes".into());
                    }
                }
            }
        }
        lines
    }
}

/// A recorded container: the runtime that made it and the cidfile the
/// runtime wrote its ID into. The only container farmd may stop.
pub struct Container {
    ex: Executor,
    cidfile: PathBuf,
}

/// What the worker spawns for one attempt.
pub struct Plan {
    /// Program (host argv[0] or the runtime binary).
    pub program: Command,
    /// The recorded container, for container profiles.
    pub container: Option<Container>,
}

#[derive(Serialize, Deserialize)]
struct Recorded {
    executor: Executor,
}

impl Container {
    fn id(&self) -> Option<String> {
        let id = std::fs::read_to_string(&self.cidfile).ok()?;
        let id = id.trim().to_string();
        // Runtime IDs are hex; anything else in the file is not an ID
        // farmd may signal by.
        (id.len() >= 12 && id.chars().all(|c| c.is_ascii_hexdigit())).then_some(id)
    }
    fn gone(&self, id: &str) -> bool {
        !matches!(
            self.ex
                .call(&["container".into(), "inspect".into(), id.into()]),
            Ok((true, _))
        )
    }
    /// Remove the recorded container after a natural exit; proof text.
    pub fn finish(&self) -> String {
        let Some(id) = self.id() else {
            return "no container ID was recorded".into();
        };
        let _ = self.ex.call(&["rm".into(), "-f".into(), id.clone()]);
        format!("removed recorded container {id}; gone: {}", self.gone(&id))
    }
    /// Stop the recorded container: grace, then kill, then remove. If
    /// the runtime never recorded an ID, only the CLI's own proven group
    /// is stopped and the reason says custody is unproven.
    pub fn stop(&self, child: &mut Child, pid: i32) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut id = self.id();
        while id.is_none() && Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
            id = self.id();
        }
        let Some(id) = id else {
            return format!(
                "no container ID recorded, custody unproven; {}",
                crate::worker::stop_group(child, pid)
            );
        };
        let _ = self
            .ex
            .call(&["stop".into(), "-t".into(), "1".into(), id.clone()]);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && !matches!(child.try_wait(), Ok(Some(_))) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !matches!(child.try_wait(), Ok(Some(_))) {
            let _ = self.ex.call(&["kill".into(), id.clone()]);
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline && !matches!(child.try_wait(), Ok(Some(_))) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if !matches!(child.try_wait(), Ok(Some(_))) {
            // The CLI itself is wedged; its group is farmd's own spawn.
            let _ = crate::worker::stop_group(child, pid);
        }
        let _ = self.ex.call(&["rm".into(), "-f".into(), id.clone()]);
        format!(
            "stopped recorded container {id} (stop -t 1, then kill if needed); gone: {}",
            self.gone(&id)
        )
    }
}

/// Remove containers a dead worker recorded in its attempt directories,
/// by recorded ID only. Called before a worker claims anything; one
/// worker owns a state directory, as attempt directories already assumed.
pub fn reap_recorded(state_dir: &Path) {
    let Ok(entries) = std::fs::read_dir(state_dir.join("attempts")) else {
        return;
    };
    for e in entries.flatten() {
        let dir = e.path();
        let Ok(text) = std::fs::read_to_string(dir.join("container.json")) else {
            continue;
        };
        if let Ok(r) = serde_json::from_str::<Recorded>(&text) {
            if matches!(r.executor.kind.as_str(), "podman" | "docker") {
                let c = Container {
                    ex: r.executor,
                    cidfile: dir.join("container.id"),
                };
                if c.id().is_some() {
                    eprintln!("farmd worker: reaping {}: {}", dir.display(), c.finish());
                }
            }
        }
        let _ = std::fs::remove_file(dir.join("container.json"));
        let _ = std::fs::remove_file(dir.join("container.id"));
    }
}

/// Build the spawn plan for one attempt, preflighting a container
/// profile. `argv` is the profile template; placeholders expand to host
/// paths for `host` and to `/work` and `/checkout` in a container.
pub fn plan(
    ex: &Executor,
    argv: &[String],
    job: &Job,
    attempt: &Path,
    work: &Path,
    checkout: &Path,
) -> Result<Plan, String> {
    let expand = |w: &str, c: &str| -> Vec<String> {
        argv.iter()
            .map(|a| {
                a.replace("{checkout}", c)
                    .replace("{work}", w)
                    .replace("{job_id}", &job.id)
            })
            .collect()
    };
    if ex.kind == "host" {
        let argv = expand(&work.to_string_lossy(), &checkout.to_string_lossy());
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        return Ok(Plan {
            program: c,
            container: None,
        });
    }
    let r = &job.spec.resources;
    if r.cpus == 0 || r.memory_bytes < 8 * 1024 * 1024 {
        return Err(format!(
            "container-limits-undeclared: cpus {} memory_bytes {} (want cpus >= 1, memory >= 8 MiB)",
            r.cpus, r.memory_bytes
        ));
    }
    ex.preflight()?;
    if [work, checkout, attempt]
        .iter()
        .any(|p| p.to_string_lossy().contains([':', ',']))
    {
        return Err("container-path-unmountable: attempt path contains ':' or ','".into());
    }
    let cidfile = attempt.join("container.id");
    let _ = std::fs::remove_file(&cidfile);
    // Recorded before spawn, so a dead worker's successor can remove
    // exactly this attempt's container and nothing else.
    std::fs::write(
        attempt.join("container.json"),
        serde_json::to_string(&Recorded {
            executor: ex.clone(),
        })
        .unwrap(),
    )
    .map_err(|e| format!("record container runtime: {e}"))?;
    let argv = expand("/work", "/checkout");
    let tmpfs = (r.memory_bytes / 4).clamp(8 * 1024 * 1024, 256 * 1024 * 1024);
    let mut args: Vec<String> = [
        "run",
        "--pull=never",
        "--network=none",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt",
        "no-new-privileges",
    ]
    .map(String::from)
    .into();
    args.extend([
        format!("--cpus={}", r.cpus),
        format!("--memory={}", r.memory_bytes),
        format!("--pids-limit={}", ex.pids),
        format!("--tmpfs=/tmp:rw,noexec,nosuid,nodev,size={tmpfs}"),
        "--cidfile".into(),
        cidfile.to_string_lossy().into_owned(),
        "-v".into(),
        format!("{}:/work:rw", work.display()),
        "-v".into(),
        format!("{}:/checkout:ro", checkout.display()),
        "--workdir".into(),
        "/work".into(),
    ]);
    if ex.kind == "podman" {
        // The work directory stays owned by the worker's user.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        args.extend(["--userns=keep-id".into(), format!("--user={uid}:{gid}")]);
    }
    args.extend([
        "--entrypoint".into(),
        argv[0].clone(),
        ex.image.clone().unwrap_or_default(),
    ]);
    args.extend(argv[1..].iter().cloned());
    Ok(Plan {
        program: ex.command(&args),
        container: Some(Container {
            ex: ex.clone(),
            cidfile,
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_only() {
        let d = "a".repeat(64);
        assert!(digest_pinned(&format!("localhost/x@sha256:{d}")));
        assert!(digest_pinned(&format!("host:5000/x@sha256:{d}")));
        for bad in [
            "localhost/x:latest".to_string(),
            "localhost/x".into(),
            format!("localhost/x:v1@sha256:{d}"),
            format!("localhost/x@sha256:{}", "A".repeat(64)),
            format!("localhost/x@sha256:{}", "a".repeat(63)),
            format!("-v@sha256:{d}"),
            format!("localhost/x@md5:{d}"),
        ] {
            assert!(!digest_pinned(&bad), "{bad}");
        }
    }
}
