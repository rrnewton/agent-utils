//! The executor seam: host processes, or one ephemeral digest-pinned
//! container per attempt with the supervisor outside it (design in
//! `ai_docs/plans/2026-12-12-job-farm-containers-wan.md`).
//!
//! A submitter names a profile, never an image, mount, network, or
//! runtime. The worker never pulls, so registry credentials stay in the
//! runtime's own auth store and never enter farmd records, argv, or logs.
//! Containers get the profile's network mode (`none` by default), no runtime
//! socket, a read-only root, a bounded tmpfs `/tmp`, and exactly two
//! host bind mounts: the attempt work directory (writable) and the
//! verified checkout (read-only). Container disk has no hard quota.
//! Only the ID the runtime recorded for the attempt farmd
//! spawned is ever stopped or removed — never a name search or a prune.
//! Docker shares the CLI shape and is unproven live; a deterministic OCI
//! runner whose limits are not enforced is discovered and refused.

use crate::*;
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd};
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
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:/-".contains(c))
        && !name.starts_with('-')
        && !last.is_empty()
        && !last.contains(':')
        && digest.len() == 71
        && digest.starts_with("sha256:")
        && digest[7..]
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// Pinned pasta egress (see `plan`): no forwarding, no host mapping.
const EGRESS_PASTA: &str = "--network=pasta:--no-map-gw,--map-host-loopback,none,\
--map-guest-addr,none,-t,none,-u,none,-T,none,-U,none";

/// The non-empty local-unix value of a runtime host variable, if it
/// has one: `unix://` (the runtime's own local socket) or
/// `unix:///absolute/path`. Anything else is not a local endpoint.
fn local_host(name: &str) -> Option<String> {
    let s = std::env::var(name).ok()?;
    (s == "unix://"
        || s.strip_prefix("unix://")
            .is_some_and(|p| p.starts_with('/')))
    .then_some(s)
}

/// Podman's endpoint pin, as a sealed memfd: the
/// `CONTAINERS_CONF_OVERRIDE` farmd hands every Podman call, loaded
/// after every settled containers.conf. Checked against the real
/// CLI: a default connection or `active_service` alone stays local,
/// but `engine.remote=true` moves a bare call to that service
/// (`--remote=false` does not undo it), and `engine.env` smuggling
/// `CONTAINER_HOST`/`CONTAINER_CONNECTION` beats even a process
/// `CONTAINER_HOST` — so remote off and engine env empty, while the
/// rest of the operator's settled config still applies. A validated
/// `CONTAINER_HOST` still selects its local unix service over this.
/// A memfd, not a file: this seam has no state directory, and a temp
/// file's lifetime (cleanup, reaping under a long-lived worker) has
/// no owner here. Sealed so no call can rewrite the pin for the next.
fn podman_pin() -> Result<i32, String> {
    static PIN: std::sync::OnceLock<Result<std::fs::File, String>> = std::sync::OnceLock::new();
    let bad = |e: std::io::Error| format!("runtime-endpoint-pin: containers.conf override: {e}");
    match PIN.get_or_init(|| {
        let fd = unsafe {
            libc::memfd_create(
                c"farmd-containers.conf".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if fd < 0 {
            return Err(bad(std::io::Error::last_os_error()));
        }
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        // pasta_options empty too: settled config must not widen the
        // egress shape farmd pins on the command line (port forwarding
        // or a host mapping included). Client-side only, which is why
        // egress refuses under CONTAINER_HOST (see `network_arg`).
        f.write_all(b"[engine]\nremote=false\nenv=[]\n[network]\npasta_options=[]\n")
            .map_err(&bad)?;
        let seals =
            libc::F_SEAL_SEAL | libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
        if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
            return Err(bad(std::io::Error::last_os_error()));
        }
        Ok(f)
    }) {
        Ok(f) => Ok(f.as_raw_fd()),
        Err(e) => Err(e.clone()),
    }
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
    /// Inherited environment that could move this runtime off the box.
    /// Mount sources, the cidfile, and the recorded ID are local paths
    /// and local custody: a `tcp://`/`ssh://` daemon would interpret
    /// the mounts on another machine (or mount nothing farmd wrote),
    /// and "no such container" from that daemon would falsely prove a
    /// local container removed. So a non-unix host, and a named
    /// context/connection whose endpoint farmd cannot see, refuse by
    /// name rather than being quietly scrubbed into a different daemon
    /// than the one that may have made the container. A local unix
    /// socket — how rootless Docker is usually reached — is kept.
    fn ambient_error(&self) -> Option<String> {
        let (host, selector) = match self.kind.as_str() {
            "docker" => ("DOCKER_HOST", "DOCKER_CONTEXT"),
            "podman" => ("CONTAINER_HOST", "CONTAINER_CONNECTION"),
            _ => return None,
        };
        if std::env::var_os(host).is_some_and(|v| !v.is_empty()) && local_host(host).is_none() {
            return Some(format!(
                "runtime-remote-refused: {host} does not name a local unix socket (unix:///path); farmd mounts and container custody are local"
            ));
        }
        if let Some(v) = std::env::var_os(selector) {
            // Docker's `default` context is the local socket by
            // definition; any other name may resolve remotely.
            if !matches!(v.to_str(), Some(""))
                && !(self.kind == "docker" && v.to_str() == Some("default"))
            {
                return Some(format!(
                    "runtime-remote-refused: {selector} names a runtime endpoint farmd cannot prove local; unset it or point {host} at a local unix socket"
                ));
            }
        }
        None
    }
    /// One runtime CLI command with its endpoint pinned local.
    /// `ambient_error` refuses a remote endpoint named in the
    /// environment, but a persisted one has no variable to refuse:
    /// Docker's `currentContext` in `$DOCKER_CONFIG`/`~/.docker`, or
    /// Podman's settled `engine.remote`/`engine.env`. So the command
    /// itself carries the endpoint — callers check `ambient_error`
    /// first, and only a validated unix host is ever carried.
    fn command(&self, args: &[String]) -> Result<Command, String> {
        let mut c = Command::new(self.binary());
        c.args(self.base_args()).args(args);
        match self.kind.as_str() {
            "docker" => match local_host("DOCKER_HOST") {
                // DOCKER_HOST outranks every context, persisted or
                // not; pinned alone so nothing else can be read as
                // the endpoint.
                Some(host) => {
                    c.env("DOCKER_HOST", host).env_remove("DOCKER_CONTEXT");
                }
                // The built-in `default` context is the local socket
                // by definition and outranks `currentContext`; the
                // config directory stays, it is the auth store.
                None => {
                    c.env_remove("DOCKER_HOST").env("DOCKER_CONTEXT", "default");
                }
            },
            "podman" => {
                // An inherited containers.conf can add default volumes
                // (a third mount farmd never declared) or a remote
                // service behind the profile's back, and an inherited
                // connections file names services farmd never chose;
                // the operator's settled config files still apply,
                // under farmd's own override pin (see `podman_pin`).
                let fd = podman_pin()?;
                c.env_remove("CONTAINERS_CONF")
                    .env_remove("PODMAN_CONNECTIONS_CONF")
                    .env_remove("CONTAINER_CONNECTION")
                    .env("CONTAINERS_CONF_OVERRIDE", format!("/proc/self/fd/{fd}"));
                unsafe {
                    c.pre_exec(move || {
                        let f = libc::fcntl(fd, libc::F_GETFD);
                        if f < 0 || libc::fcntl(fd, libc::F_SETFD, f & !libc::FD_CLOEXEC) < 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                match local_host("CONTAINER_HOST") {
                    Some(host) => {
                        c.env("CONTAINER_HOST", host);
                    }
                    // Removed, not left empty: Podman reads the mere
                    // presence of CONTAINER_HOST as remote.
                    None => {
                        c.env_remove("CONTAINER_HOST");
                    }
                }
                if self.storage_root.is_some() {
                    // An inherited store config would contradict the
                    // isolated root this profile configured.
                    c.env_remove("CONTAINERS_STORAGE_CONF");
                }
            }
            _ => {}
        }
        Ok(c)
    }
    /// One bounded runtime CLI call: an overall deadline covering the
    /// child and its pipes, capped output, its own process group so a
    /// hung CLI cannot outlive the call. Pipes are nonblocking and read
    /// here rather than in threads: a CLI that exits leaving a helper
    /// holding stdout cannot stretch the call past the child's exit
    /// (only bytes already in the pipe are taken), and thread exhaustion
    /// cannot panic a stop into an unwind.
    fn call(&self, args: &[String]) -> Result<(bool, String), String> {
        // Before any call, custody included: a remote daemon's
        // "no such container" proves nothing about the local one.
        if let Some(e) = self.ambient_error() {
            return Err(e);
        }
        let mut cmd = self.command(args)?;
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
        for fd in [out.as_raw_fd(), err.as_raw_fd()] {
            unsafe {
                let f = libc::fcntl(fd, libc::F_GETFL);
                libc::fcntl(fd, libc::F_SETFL, f | libc::O_NONBLOCK);
            }
        }
        // Keep the cap, discard the rest so a verbose CLI never blocks
        // on a full pipe. False once nothing is available now.
        fn pump(r: &mut dyn Read, kept: &mut Vec<u8>) -> bool {
            let mut buf = [0u8; 8192];
            let mut any = false;
            // Bounded per pump, so an endless writer still meets the
            // caller's deadline check.
            for _ in 0..64 {
                match r.read(&mut buf) {
                    Ok(0) => return any,
                    Ok(n) => {
                        any = true;
                        let room = 2_097_153usize.saturating_sub(kept.len());
                        kept.extend_from_slice(&buf[..n.min(room)]);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => return any,
                }
            }
            any
        }
        let (mut ob, mut eb) = (Vec::new(), Vec::new());
        let deadline = Instant::now() + Duration::from_secs(15);
        let timeout = |child: &mut Child| {
            let pid = child.id() as i32;
            if pid > 1 {
                unsafe { libc::kill(-pid, libc::SIGKILL) };
            }
            let _ = child.wait();
            format!("runtime-timeout: {} {:?}", self.kind, args.first())
        };
        let status = loop {
            pump(&mut out, &mut ob);
            pump(&mut err, &mut eb);
            match child.try_wait() {
                Ok(Some(s)) => break s,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                _ => return Err(timeout(&mut child)),
            }
        };
        // Bytes the child left in the pipes, not a wait for EOF: a
        // helper holding a pipe open (or writing forever) is bounded
        // by the same deadline.
        while pump(&mut out, &mut ob) | pump(&mut err, &mut eb) {
            if Instant::now() >= deadline {
                return Err(timeout(&mut child));
            }
        }
        let (stdout, stderr) = (
            String::from_utf8_lossy(&ob).into_owned(),
            String::from_utf8_lossy(&eb).into_owned(),
        );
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
    /// Cgroup version as reported (`v2` Podman, `2` Docker).
    pub cgroup_version: String,
    /// Delegated cgroup controllers, where reported (Podman; Docker
    /// info does not list them).
    pub cgroup_controllers: Vec<String>,
}

impl RuntimeInfo {
    /// Why declared CPU/memory/pids limits would not be enforced,
    /// if so: rootless cgroup v1 has no CPU limit, and a controller
    /// the runtime does not carry cannot bound anything. `cpuset`
    /// counts only where the profile opted in: the default quota
    /// needs no cpuset controller, and a runtime without one is not
    /// refused for a set nobody asked for.
    fn limits_error(&self, kind: &str, cpuset: bool) -> Option<String> {
        if !matches!(self.cgroup_version.as_str(), "v2" | "2") {
            return Some(format!(
                "runtime-cgroup-unsupported: {kind} cgroup version {:?}, want v2 (rootless v1 does not enforce CPU limits)",
                self.cgroup_version
            ));
        }
        if kind == "podman" {
            let want: &[&str] = if cpuset {
                &["cpuset", "cpu", "memory", "pids"]
            } else {
                &["cpu", "memory", "pids"]
            };
            let missing: Vec<&str> = want
                .iter()
                .copied()
                .filter(|c| !self.cgroup_controllers.iter().any(|x| x == c))
                .collect();
            if !missing.is_empty() {
                return Some(format!(
                    "runtime-controllers-missing: podman cgroup controllers {:?} lack {missing:?}",
                    self.cgroup_controllers
                ));
            }
        }
        None
    }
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
                cgroup_version: s(&["host", "cgroupVersion"]),
                cgroup_controllers: v["host"]["cgroupControllers"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x.as_str().map(String::from))
                            .collect()
                    })
                    .unwrap_or_default(),
            }
        } else {
            RuntimeInfo {
                version: s(&["ServerVersion"]),
                rootless: v["SecurityOptions"].as_array().is_some_and(|a| {
                    // The exact entry, not a substring: a seccomp
                    // profile named e.g. rootless-hardened is rootful.
                    a.iter().any(|x| x.as_str() == Some("name=rootless"))
                }),
                storage: s(&["DockerRootDir"]),
                driver: s(&["Driver"]),
                arch: norm_arch(&s(&["Architecture"])),
                cgroup_version: s(&["CgroupVersion"]),
                cgroup_controllers: vec![],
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
                "image-digest-mismatch: store does not name {image}{}",
                if self.kind == "docker" {
                    " (a locally built Docker image has no RepoDigests; it must arrive by digest)"
                } else {
                    ""
                }
            ));
        }
        // An image VOLUME is a third, writable, persistent mount the
        // read-only root does not bound and attempt retention cannot
        // see; refusing it here works for both runtimes.
        if d["Config"]["Volumes"]
            .as_object()
            .is_some_and(|v| !v.is_empty())
        {
            return Err(format!(
                "image-volumes: {image} declares volumes {:?}; an attempt gets exactly /work and /checkout",
                d["Config"]["Volumes"]
                    .as_object()
                    .map(|v| v.keys().collect::<Vec<_>>())
                    .unwrap_or_default()
            ));
        }
        let arch = norm_arch(d["Architecture"].as_str().unwrap_or(""));
        if arch.is_empty() || arch != info.arch {
            return Err(format!(
                "image-arch-mismatch: image {arch:?}, host {}",
                info.arch
            ));
        }
        if d["Os"].as_str() != Some("linux") {
            return Err(format!("image-os-mismatch: {:?}", d["Os"]));
        }
        Ok(format!(
            "image {image} present ({} bytes, {arch})",
            d["Size"].as_u64().unwrap_or(0)
        ))
    }
    /// Preflight one container attempt: present, rootless, pinned image
    /// present for this architecture, the `cpuset` controller too
    /// where the profile opted in. Failure is could-not-run by name,
    /// never a pull, a tag, or a host fallback.
    pub fn preflight(&self, cpuset: bool) -> Result<RuntimeInfo, String> {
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
        if let Some(e) = info.limits_error(&self.kind, cpuset) {
            return Err(e);
        }
        self.image_present(&info)?;
        Ok(info)
    }
    /// Doctor lines for one executor, and whether jobs could run here
    /// (the CLI exits nonzero when any report is unhealthy). Runs no
    /// job, pulls nothing, starts no container; the gaps it can see
    /// are named lines. It does not prove SSH, the server, Git, a
    /// profile program, or a real job.
    pub fn doctor(&self, label: &str, network: &str, cpuset: bool) -> (Vec<String>, bool) {
        let mut healthy = self.kind == "host";
        let mut lines = vec![format!("{label}: executor {}", self.kind)];
        match self.kind.as_str() {
            "host" => lines.push(format!(
                "  host processes, proven process group recorded for a successor when ungoverned (setsid descendants and the no-successor window survive it); {}; cpuset {}; accident boundary, trusted code only",
                if network == "host" {
                    "host network (administrator-configured)"
                } else {
                    "Unix sockets only (seccomp)"
                },
                if cpuset { "opted in" } else { "off" }
            )),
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
                            "  {} {} binary {:?} rootless={} arch={} storage={} driver={} cgroup={} controllers={:?}",
                            self.kind,
                            info.version,
                            self.binary(),
                            info.rootless,
                            info.arch,
                            info.storage,
                            info.driver,
                            info.cgroup_version,
                            info.cgroup_controllers
                        ));
                        if !info.rootless {
                            lines.push("  runtime-rootful: jobs refuse".into());
                        }
                        if self.kind == "docker" {
                            lines.push("  docker is a fake-CLI contract in tests, unproven live in this tree".into());
                        }
                        let image_ok = match &self.image {
                            None => true,
                            Some(_) => match self.image_present(&info) {
                                Ok(t) => {
                                    lines.push(format!("  {t}"));
                                    true
                                }
                                Err(e) => {
                                    lines.push(format!("  {e}"));
                                    false
                                }
                            },
                        };
                        // Limits are claimed only where the cgroup
                        // carries them; Docker info lists no
                        // controllers, said rather than assumed.
                        match info.limits_error(&self.kind, cpuset) {
                            Some(e) => lines.push(format!("  {e}: jobs refuse")),
                            None => lines.push(format!(
                                "  capabilities: {}, read-only root, cap-drop ALL, CPU quota{}+thread-cap env/memory (no swap)/pids limits{}; no enforced container disk quota, farmd never pulls or prunes",
                                network_capability(network),
                                if cpuset {
                                    "+cpuset"
                                } else {
                                    " (no cpuset: nproc may report the host)"
                                },
                                if self.kind == "docker" {
                                    " (cgroup v2; controllers unreported by docker info)"
                                } else {
                                    ""
                                }
                            )),
                        }
                        healthy = info.rootless
                            && image_ok
                            && info.limits_error(&self.kind, cpuset).is_none();
                    }
                }
            }
        }
        if network == "egress" && std::env::var_os("CONTAINER_HOST").is_some_and(|v| !v.is_empty())
        {
            lines.push(
                "  network-egress-unenforceable: CONTAINER_HOST names a podman service the pasta_options pin cannot reach; jobs refuse"
                    .into(),
            );
            healthy = false;
        }
        (lines, healthy)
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
    /// Expanded host argv, so the worker can trampoline it through the
    /// cgroup/network helper instead of spawning it directly.
    pub host_argv: Option<Vec<String>>,
}

#[derive(Serialize, Deserialize)]
struct Recorded {
    executor: Executor,
}

/// What stopping or removing a container proved. Only an inspect the
/// runtime answers with "no such container" is proof of removal: a
/// timeout, an absent binary, or a down daemon proves nothing, and an
/// unproven attempt keeps its records and its slot.
pub struct Custody {
    /// The runtime said the recorded container does not exist.
    pub proven: bool,
    /// Proof or refusal text for the job reason.
    pub text: String,
}
fn unproven(text: String) -> Custody {
    Custody {
        proven: false,
        text: format!("container-custody-unproven: {text}; gone: false; records retained"),
    }
}
/// A failed runtime call as a note, never silently dropped.
fn call_note(what: &str, r: Result<(bool, String), String>) -> Option<String> {
    match r {
        Ok((true, _)) => None,
        Ok((false, out)) => Some(format!(
            "{what} refused: {}",
            truncate_str(&clean_text(out.trim()), 300)
        )),
        Err(e) => Some(format!("{what}: {e}")),
    }
}

impl Container {
    fn id(&self) -> Option<String> {
        let id = std::fs::read_to_string(&self.cidfile).ok()?;
        let id = id.trim().to_string();
        // Runtime IDs are hex; anything else in the file is not an ID
        // farmd may signal by.
        (id.len() >= 12 && id.chars().all(|c| c.is_ascii_hexdigit())).then_some(id)
    }
    /// Forget the custody records: only once removal is proven, or the
    /// container provably never spawned. `container.json` goes first:
    /// it is what a successor keys on, so a crash (or a failed unlink)
    /// between the two leaves either both records — reapable again by
    /// the recorded ID — or an orphan cidfile no successor reads.
    /// Cidfile first could leave a container.json with no ID, which
    /// reaping rightly refuses forever over a proven-removed box.
    pub fn discard_records(&self) {
        if let Some(dir) = self.cidfile.parent() {
            match std::fs::remove_file(dir.join("container.json")) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                // The record survives, so its ID must too.
                Err(_) => return,
            }
        }
        let _ = std::fs::remove_file(&self.cidfile);
    }
    /// `Ok(true)` gone, `Ok(false)` present, `Err` the runtime could
    /// not answer — which is not gone.
    fn inspect_gone(&self, id: &str) -> Result<bool, String> {
        match self
            .ex
            .call(&["container".into(), "inspect".into(), id.into()])
        {
            Ok((true, _)) => Ok(false),
            Ok((false, out)) => {
                let low = out.to_ascii_lowercase();
                if [
                    "no such container",
                    "no such object",
                    "no container with name or id",
                ]
                .iter()
                .any(|m| low.contains(m))
                {
                    Ok(true)
                } else {
                    Err(format!(
                        "container inspect refused: {}",
                        truncate_str(&clean_text(out.trim()), 300)
                    ))
                }
            }
            Err(e) => Err(e),
        }
    }
    /// Remove (with any anonymous volumes, as defence behind the
    /// image-volume refusal), then let inspect decide custody.
    fn remove_and_prove(&self, id: &str, mut action: String, notes: Vec<String>) -> Custody {
        let mut notes = notes;
        notes.extend(call_note(
            "rm",
            self.ex
                .call(&["rm".into(), "-f".into(), "-v".into(), id.into()]),
        ));
        if !notes.is_empty() {
            action = format!("{action} ({})", notes.join("; "));
        }
        match self.inspect_gone(id) {
            Ok(true) => {
                self.discard_records();
                Custody {
                    proven: true,
                    text: format!("{action}; gone: true"),
                }
            }
            Ok(false) => unproven(format!("{action}; the runtime still lists it")),
            Err(e) => unproven(format!("{action}; {e}")),
        }
    }
    /// Remove the recorded container after a natural exit.
    pub fn finish(&self) -> Custody {
        let Some(id) = self.id() else {
            return unproven("no container ID was recorded".into());
        };
        self.remove_and_prove(&id, format!("removed recorded container {id}"), vec![])
    }
    /// Stop the recorded container: grace, then kill, then remove. If
    /// the runtime never recorded an ID, only the CLI's own proven group
    /// is stopped and custody stays unproven.
    pub fn stop(&self, child: &mut Child, pid: i32) -> Custody {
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
            return unproven(format!(
                "no container ID recorded; {}",
                crate::worker::stop_group(child, pid).1
            ));
        };
        let mut notes = vec![];
        notes.extend(call_note(
            "stop",
            self.ex
                .call(&["stop".into(), "-t".into(), "1".into(), id.clone()]),
        ));
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline && !matches!(child.try_wait(), Ok(Some(_))) {
            std::thread::sleep(Duration::from_millis(20));
        }
        if !matches!(child.try_wait(), Ok(Some(_))) {
            notes.extend(call_note(
                "kill",
                self.ex.call(&["kill".into(), id.clone()]),
            ));
            let deadline = Instant::now() + Duration::from_secs(4);
            while Instant::now() < deadline && !matches!(child.try_wait(), Ok(Some(_))) {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        if !matches!(child.try_wait(), Ok(Some(_))) {
            // The CLI itself is wedged; its group is farmd's own spawn.
            notes.push(crate::worker::stop_group(child, pid).1);
        }
        self.remove_and_prove(
            &id,
            format!("stopped recorded container {id} (stop -t 1, then kill if needed)"),
            notes,
        )
    }
}

/// Remove containers a dead worker recorded in its attempt directories,
/// by recorded ID only. Called before a worker claims anything; one
/// worker owns a state directory, as attempt directories already
/// assumed. A record is deleted only when removal is proven: an
/// unparsable, ID-less, or unanswered record refuses the start by
/// name, because that container may still be running unaccounted.
pub fn reap_recorded(state_dir: &Path) -> Result<(), String> {
    let entries = match std::fs::read_dir(state_dir.join("attempts")) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("container-custody-unproven: attempts: {e}")),
    };
    let mut bad = vec![];
    for e in entries {
        let e = e.map_err(|e| format!("container-custody-unproven: attempts: {e}"))?;
        let dir = e.path();
        let text = match std::fs::read_to_string(dir.join("container.json")) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                bad.push(format!("{}: {e}", dir.display()));
                continue;
            }
        };
        let recorded = serde_json::from_str::<Recorded>(&text)
            .ok()
            .filter(|r| matches!(r.executor.kind.as_str(), "podman" | "docker"));
        let Some(r) = recorded else {
            bad.push(format!(
                "{}: unparsable or non-container container.json, retained",
                dir.display()
            ));
            continue;
        };
        let c = Container {
            ex: r.executor,
            cidfile: dir.join("container.id"),
        };
        let custody = c.finish();
        eprintln!("farmd worker: reaping {}: {}", dir.display(), custody.text);
        if !custody.proven {
            bad.push(format!("{}: {}", dir.display(), custody.text));
        }
    }
    if bad.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "container-custody-unproven: refusing to claim while {} recorded container(s) are not proven removed: {}",
            bad.len(),
            bad.join("; ")
        ))
    }
}

/// The container network argument for a profile mode. `egress`
/// refuses while `CONTAINER_HOST` is set: the `pasta_options` pin is a
/// client-side `CONTAINERS_CONF_OVERRIDE`, and a running podman
/// service applies its own settled config, so the pin would not reach
/// the process that sets networking up.
fn network_arg(network: &str, kind: &str, container_host: bool) -> Result<String, String> {
    match (network, kind) {
        ("none", _) => Ok("--network=none".to_string()),
        ("host", _) => Ok("--network=host".to_string()),
        ("egress", "podman") if container_host => Err(
            "network-egress-unenforceable: CONTAINER_HOST names a podman service, and the pasta_options pin configures only the client, not the running service; unset it for egress"
                .into(),
        ),
        ("egress", "podman") => Ok(EGRESS_PASTA.to_string()),
        _ => Err(format!("network-{network}-unenforceable: {kind} container")),
    }
}
/// How doctor names a profile's network, so an egress or host profile
/// never reads as "no network".
fn network_capability(network: &str) -> &'static str {
    match network {
        "host" => "host network (administrator-configured)",
        "egress" => {
            "experimental pinned pasta egress (unproven live; refuses under CONTAINER_HOST)"
        }
        _ => "no network",
    }
}

/// Podman arguments that keep the worker's ambient network identity
/// out of a job. `--http-proxy=false` unconditionally: Podman
/// defaults it true, so without this an ambient proxy environment
/// — credential-bearing URL and `NO_PROXY` names included — is
/// copied into even a networkless container, and farmd runs no
/// proxy of its own. (Docker has no such run flag; a daemon-level
/// proxy is the operator's, said in the guide.)
///
/// Hosts, deliberately split rather than flipped for all: a `none`
/// job gets `--no-hosts`, the image's own `/etc/hosts` if it carries
/// one, so host and internal names do not leak into work that cannot
/// network anyway (an image whose jobs need `localhost` to resolve
/// must carry it). `egress` and `host` keep the runtime-generated
/// file — `localhost`, the container and host entries a networked
/// profile may rely on — because the administrator configured that
/// network; the host entries it copies are the named cost, and a
/// profile-level choice is future work, not a silent default.
fn podman_isolation_args(kind: &str, network: &str) -> Vec<String> {
    if kind != "podman" {
        return vec![];
    }
    let mut args = vec!["--http-proxy=false".to_string()];
    if network == "none" {
        args.push("--no-hosts".into());
    }
    args
}

/// One attempt's directories.
pub struct AttemptDirs<'a> {
    /// Attempt root (custody records).
    pub attempt: &'a Path,
    /// Writable work directory.
    pub work: &'a Path,
    /// Verified checkout.
    pub checkout: &'a Path,
}

/// Build the spawn plan for one attempt, preflighting a container
/// profile. `argv` is the profile template; placeholders expand to host
/// paths for `host` and to `/work` and `/checkout` in a container.
/// `cpus` is the set admission allocated where the profile opted
/// into a cpuset; `None` (the default) is quota plus the thread-cap
/// environment, no `--cpuset-cpus` at all.
pub fn plan(
    ex: &Executor,
    argv: &[String],
    job: &Job,
    dirs: &AttemptDirs,
    network: &str,
    cpus: Option<&[u32]>,
) -> Result<Plan, String> {
    let (attempt, work, checkout) = (dirs.attempt, dirs.work, dirs.checkout);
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
            host_argv: Some(argv),
        });
    }
    let r = &job.spec.resources;
    if cpus.is_some_and(<[u32]>::is_empty) {
        return Err("cpuset-unavailable: container job allocated no CPUs".into());
    }
    if r.millicores() == 0 || r.memory_bytes < 8 * 1024 * 1024 {
        return Err(format!(
            "container-limits-undeclared: cpu_millicores {} memory_bytes {} (want millicores >= 1, memory >= 8 MiB)",
            r.millicores(), r.memory_bytes
        ));
    }
    // egress: podman/pasta with every widening default pinned off.
    // Plain pasta maps a guest address to the host's global address
    // (`host.containers.internal`) and the gateway to host loopback,
    // and forwards bound ports automatically; here no TCP/UDP
    // forwarding either way, no guest/gateway/loopback mapping, and
    // settled `pasta_options` are emptied by the config pin. DNS
    // forwarding (ports 53/853 to the host resolver) stays, and this
    // is not a destination firewall: a routable LAN or secondary host
    // address may still answer outbound. Docker has no equivalent
    // unprivileged shape farmd has proven, so it refuses by name.
    let network_arg = network_arg(
        network,
        &ex.kind,
        std::env::var_os("CONTAINER_HOST").is_some_and(|v| !v.is_empty()),
    )?;
    ex.preflight(cpus.is_some())?;
    if let Some(e) = ex.ambient_error() {
        return Err(e);
    }
    // Absolute, resolved paths: the runtime is spawned in the work
    // directory, and a mount source not starting with `/` is a named
    // volume (a relative state_dir is the quickstart shape).
    let canon = |p: &Path| {
        std::fs::canonicalize(p)
            .map_err(|e| format!("container-path-unmountable: {}: {e}", p.display()))
    };
    let (attempt, work, checkout) = (canon(attempt)?, canon(work)?, canon(checkout)?);
    let (attempt, work, checkout) = (&attempt, &work, &checkout);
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
    // Crash-custody state, so atomic like every other record.
    atomic_write(
        &attempt.join("container.json"),
        serde_json::to_string(&Recorded {
            executor: ex.clone(),
        })
        .unwrap()
        .as_bytes(),
    )
    .map_err(|e| format!("record container runtime: {e}"))?;
    let argv = expand("/work", "/checkout");
    let tmpfs = (r.memory_bytes / 4).clamp(8 * 1024 * 1024, 256 * 1024 * 1024);
    let mut args: Vec<String> = [
        "run",
        "--pull=never",
        "--read-only",
        "--cap-drop=ALL",
        "--security-opt",
        "no-new-privileges",
    ]
    .map(String::from)
    .into();
    args.push(network_arg);
    args.extend(podman_isolation_args(&ex.kind, network));
    args.extend([
        format!(
            "--cpus={}.{:03}",
            r.millicores() / 1000,
            r.millicores() % 1000
        ),
        format!("--memory={}", r.memory_bytes),
        // Memory plus swap equals declared memory: no swap on top.
        format!("--memory-swap={}", r.memory_bytes),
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
    // Quota above, width here: the thread caps every enforced job
    // gets, and the visible set only where the profile opted in
    // (--cpus alone bounds CPU time while affinity still reports
    // the host; see `cpuset`).
    if let Some(cpus) = cpus {
        args.push(format!("--cpuset-cpus={}", cpuset::render(cpus)));
    }
    for (k, v) in cpuset::thread_env(r.millicores()) {
        args.extend(["--env".into(), format!("{k}={v}")]);
    }
    if ex.kind == "podman" {
        // The work directory stays owned by the worker's user.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        args.extend(["--userns=keep-id".into(), format!("--user={uid}:{gid}")]);
    } else {
        // Rootless Docker maps container root to the worker's user and
        // every other id to a subuid: an image USER could not write
        // the work directory, and its files could defeat pruning.
        // Capabilities are all dropped and privileges cannot be gained.
        args.push("--user=0:0".into());
    }
    args.extend([
        "--entrypoint".into(),
        argv[0].clone(),
        ex.image.clone().unwrap_or_default(),
    ]);
    args.extend(argv[1..].iter().cloned());
    Ok(Plan {
        program: ex.command(&args)?,
        container: Some(Container {
            ex: ex.clone(),
            cidfile,
        }),
        host_argv: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pasta_egress_is_pinned() {
        for want in [
            "--no-map-gw",
            "--map-host-loopback,none",
            "--map-guest-addr,none",
            "-t,none",
            "-u,none",
            "-T,none",
            "-U,none",
        ] {
            assert!(EGRESS_PASTA.contains(want), "{want} in {EGRESS_PASTA}");
        }
        assert_eq!(
            network_arg("egress", "podman", false).unwrap(),
            EGRESS_PASTA
        );
        let e = network_arg("egress", "podman", true).unwrap_err();
        assert!(
            e.starts_with("network-egress-unenforceable: CONTAINER_HOST"),
            "{e}"
        );
        assert_eq!(
            network_arg("none", "podman", true).unwrap(),
            "--network=none"
        );
        assert!(network_capability("egress").contains("pasta"));
        assert!(network_capability("host").contains("host network"));
        assert_eq!(network_capability("none"), "no network");
    }

    #[test]
    fn podman_proxy_never_hosts_only_when_networked() {
        for network in ["none", "egress", "host"] {
            let a = podman_isolation_args("podman", network);
            assert!(
                a.contains(&"--http-proxy=false".to_string()),
                "{network}: {a:?}"
            );
            assert_eq!(
                a.contains(&"--no-hosts".to_string()),
                network == "none",
                "{network}: {a:?}"
            );
        }
        // Docker has no such run flag; nothing is invented for it.
        for network in ["none", "host"] {
            assert!(podman_isolation_args("docker", network).is_empty());
        }
    }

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
            format!("localhost/x\u{7}@sha256:{d}"),
            format!("local host/x@sha256:{d}"),
        ] {
            assert!(!digest_pinned(&bad), "{bad}");
        }
    }

    #[test]
    fn discard_removes_the_record_before_the_id() {
        let dir = std::env::temp_dir().join(format!(
            "farmd-discard-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let attempt = dir.join("attempts/a-g1");
        std::fs::create_dir_all(&attempt).unwrap();
        let c = Container {
            ex: Executor {
                kind: "docker".into(),
                ..Default::default()
            },
            cidfile: attempt.join("container.id"),
        };
        std::fs::write(&c.cidfile, "c".repeat(64)).unwrap();
        // An unlink of container.json that fails (here it is a
        // directory; a crash between the unlinks is the same residue
        // in the other order) must keep the ID: a record with no ID
        // bricks every successor over a proven-removed container.
        std::fs::create_dir(attempt.join("container.json")).unwrap();
        c.discard_records();
        assert!(c.cidfile.exists(), "ID deleted while its record survived");
        std::fs::remove_dir(attempt.join("container.json")).unwrap();
        // The residue the new order can leave — cidfile, no record —
        // is one no successor keys on.
        reap_recorded(&dir).unwrap();
        std::fs::write(attempt.join("container.json"), "{}").unwrap();
        c.discard_records();
        assert!(!attempt.join("container.json").exists() && !c.cidfile.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
