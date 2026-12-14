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
//! verified checkout (read-only). A profile may also name explicit
//! allowlisted devices (default empty; today `/dev/kvm` `rw`,
//! ungoverned rootless Podman at network none only, host-probed per
//! attempt) — never a privileged flag. Ungoverned container disk has no
//! hard quota; a governed Podman job (`network="none"` only) runs
//! with `--cgroups=split` inside its job cgroup, over the ext4-image
//! `/work`. Only the ID the runtime recorded for the attempt farmd
//! spawned is ever stopped or removed — or, governed only, the exact
//! deterministic name recorded before spawn where no ID was written
//! (a desktop-frozen trampoline never execs Podman); never a name
//! search or a prune.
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

/// One explicit device grant in a worker profile (#3066
/// farmd-device-profiles). The operator selects from a closed in-code
/// allowlist, never invents a path: today exactly `/dev/kvm` with
/// access `rw`. Default empty everywhere; there is no privileged,
/// capability, seccomp, or group field beside it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceGrant {
    /// Exact allowlisted host path, matched as a string (no
    /// normalisation, so `/dev/../dev/kvm` and `/dev/kvm/` refuse).
    pub path: String,
    /// Named access the allowlist entry offers (`rw` for KVM; `m`
    /// is never offered).
    pub access: String,
}

#[derive(Clone, Copy)]
enum DeviceProbe {
    Kvm,
}
struct AllowedDevice {
    path: &'static str,
    major: u32,
    minor: u32,
    access: &'static [&'static str],
    label: &'static str,
    probe: DeviceProbe,
}
/// The whole allowlist. A new entry is its own rootless probe and
/// security call, not a config edit.
const DEVICES: &[AllowedDevice] = &[AllowedDevice {
    path: "/dev/kvm",
    major: 10,
    minor: 232,
    access: &["rw"],
    label: "dev-kvm",
    probe: DeviceProbe::Kvm,
}];

/// Validate grants against the allowlist, shared verbatim by worker
/// config and the profile manifest so the two cannot drift.
pub fn validate_devices(devices: &[DeviceGrant]) -> Result<(), String> {
    if devices.len() > 4 {
        return Err(format!(
            "device-too-many: {} grants, at most 4",
            devices.len()
        ));
    }
    for (i, g) in devices.iter().enumerate() {
        let Some(a) = DEVICES.iter().find(|a| a.path == g.path) else {
            return Err(format!(
                "device-not-allowlisted: {:?} (exact allowlisted paths only: {})",
                g.path,
                DEVICES
                    .iter()
                    .map(|a| a.path)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        };
        if !a.access.contains(&g.access.as_str()) {
            return Err(format!(
                "device-access-refused: {} access {:?}, want one of {:?}",
                g.path, g.access, a.access
            ));
        }
        if devices[..i].iter().any(|d| d.path == g.path) {
            return Err(format!("device-duplicate: {}", g.path));
        }
    }
    Ok(())
}

/// The generated label for an allowlisted path, if it is one.
pub fn device_label(path: &str) -> Option<&'static str> {
    DEVICES.iter().find(|a| a.path == path).map(|a| a.label)
}
/// Every generated device label; a typed one in `cfg.labels` refuses.
pub fn device_labels() -> Vec<&'static str> {
    DEVICES.iter().map(|a| a.label).collect()
}

/// A non-empty `CONTAINER_HOST` names a Podman service. Empty is
/// unset here (the runtime spawn removes it; see the ambient pin).
pub(crate) fn container_host_set() -> bool {
    std::env::var_os("CONTAINER_HOST").is_some_and(|v| !v.is_empty())
}

/// The one name for a device grant under a Podman service, shared by
/// the shape check (plan, doctor) and the worker's probe snapshot, so
/// the label is withheld under exactly the refusal a job would meet.
pub(crate) const DEVICE_RUNTIME_SERVICE_UNPROVEN: &str = "device-runtime-service-unproven: CONTAINER_HOST names a podman service, which would resolve the device path and apply its own settled config; unset it";

/// Why a device grant refuses in this shape, if so. Only the probed
/// shape runs: ungoverned rootless Podman, `network="none"`, no
/// Podman service (the service, not the probed client, would resolve
/// the path, and farmd's containers.conf pin cannot reach it). A host
/// grant would be dishonest — host code can already open the device —
/// and Docker, the OCI runner, egress/host network, and governed
/// nesting are each unproven with a device, by name.
pub fn device_shape_error(
    devices: &[DeviceGrant],
    kind: &str,
    network: &str,
    governed: bool,
    container_host: bool,
) -> Option<String> {
    if devices.is_empty() {
        return None;
    }
    if let Err(e) = validate_devices(devices) {
        return Some(e);
    }
    if kind != "podman" {
        return Some(format!(
            "device-executor-unproven: {kind} (devices are ungoverned rootless podman only; no host fallback)"
        ));
    }
    if network != "none" {
        return Some(format!(
            "device-network-unproven: network {network:?} (only network none is proven with a device)"
        ));
    }
    if governed {
        return Some(
            "device-governed-unproven: a governed container's device cgroup is unprobed; ungoverned only"
                .into(),
        );
    }
    container_host.then(|| DEVICE_RUNTIME_SERVICE_UNPROVEN.to_string())
}

/// What a host device probe saw. Host open only: in-container use is
/// the recorded acceptance probe and the job's own assertion.
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceSeen {
    /// Allowlisted path.
    pub path: String,
    /// Generated label.
    pub label: String,
    /// Device major.
    pub major: u32,
    /// Device minor.
    pub minor: u32,
    /// Permission bits as seen on the host.
    pub mode: u32,
    /// `KVM_GET_API_VERSION` for KVM.
    pub api_version: Option<i32>,
}

fn device_open_error(path: &str, e: &std::io::Error) -> String {
    let errno = e.raw_os_error().unwrap_or(0);
    match errno {
        libc::ENOENT => format!("device-absent: {path} (errno {errno})"),
        libc::EACCES | libc::EPERM => {
            format!("device-denied: {path} open refused (errno {errno}: {e})")
        }
        _ => format!("device-open-failed: {path} (errno {errno}: {e})"),
    }
}

/// Probe one path against an expected identity: `lstat` (a symlink
/// refuses, never followed), a character device with exactly the
/// allowlisted `rdev`, an `O_RDWR|O_CLOEXEC|O_NOFOLLOW` open whose
/// own `fstat` still agrees, then the entry's cheap identity ioctl.
/// Root-owned `/dev` is trusted between this probe and `podman run`;
/// that window is stated, not engineered around. No `KVM_CREATE_VM`
/// routinely — proving the ioctl path in-container was the one-off
/// acceptance probe's job.
fn probe_path(
    path: &str,
    major: u32,
    minor: u32,
    probe: Option<DeviceProbe>,
) -> Result<(u32, Option<i32>), String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
    let identity = |m: &std::fs::Metadata| -> Result<u32, String> {
        let (maj, min) = (libc::major(m.rdev()) as u32, libc::minor(m.rdev()) as u32);
        if m.file_type().is_symlink()
            || !m.file_type().is_char_device()
            || (maj, min) != (major, minor)
        {
            return Err(format!(
                "device-identity-mismatch: {path} symlink={} char={} rdev {maj}:{min}, want a character device {major}:{minor}",
                m.file_type().is_symlink(),
                m.file_type().is_char_device()
            ));
        }
        Ok(m.mode() & 0o7777)
    };
    let meta = std::fs::symlink_metadata(path).map_err(|e| device_open_error(path, &e))?;
    identity(&meta)?;
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_CLOEXEC | libc::O_NOFOLLOW)
        .open(path)
        .map_err(|e| device_open_error(path, &e))?;
    let mode = identity(&f.metadata().map_err(|e| device_open_error(path, &e))?)?;
    let api = match probe {
        Some(DeviceProbe::Kvm) => {
            // KVM_GET_API_VERSION is _IO(0xAE, 0x00), argument 0:
            // the kernel refuses a nonzero one, and a variadic call
            // without it passes whatever was in the register.
            let v =
                unsafe { libc::ioctl(f.as_raw_fd(), 0xAE00 as libc::c_ulong, 0 as libc::c_ulong) };
            if v != 12 {
                return Err(format!(
                    "device-identity-mismatch: {path} KVM_GET_API_VERSION {v} (errno {}), want 12",
                    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
                ));
            }
            Some(v)
        }
        None => None,
    };
    Ok((mode, api))
}

/// Probe one configured grant on the host (open, not existence).
pub fn probe_device(g: &DeviceGrant) -> Result<DeviceSeen, String> {
    validate_devices(std::slice::from_ref(g))?;
    let a = DEVICES.iter().find(|a| a.path == g.path).unwrap();
    let (mode, api_version) = probe_path(a.path, a.major, a.minor, Some(a.probe))?;
    Ok(DeviceSeen {
        path: a.path.into(),
        label: a.label.into(),
        major: a.major,
        minor: a.minor,
        mode,
        api_version,
    })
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
    /// Explicit allowlisted device grants, default empty. Skipped
    /// when empty, so a default `container.json` is byte-identical;
    /// an old farmd retains a device record as unparsable rather
    /// than mis-reaping it (`deny_unknown_fields`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<DeviceGrant>,
}

impl Default for Executor {
    fn default() -> Self {
        Executor {
            kind: host_kind(),
            image: None,
            binary: None,
            pids: pids_default(),
            storage_root: None,
            devices: vec![],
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

/// Declared memory a governed container keeps back for the runtime
/// beside its payload (Podman CLI, conmon, crun, the storage daemon):
/// `--memory` is the declaration minus this, so a payload OOM is the
/// payload cgroup's, not the job root's. Measured idle footprint on
/// the probe box was ~29 MB for the whole job root; 128 MiB is about
/// 4x that, named so acceptance on a new box can check it rather than
/// hope. A runtime that outgrows it OOMs the root instead.
pub const CONTAINER_RUNTIME_RESERVE_BYTES: u64 = 128 * 1024 * 1024;
/// Smallest payload a governed container may declare past the reserve.
pub const CONTAINER_MIN_PAYLOAD_BYTES: u64 = 32 * 1024 * 1024;
/// Root `pids.max` headroom over a governed profile's `--pids-limit`,
/// for runtime and storage threads inside the same root.
pub const CONTAINER_RUNTIME_PIDS: u64 = 64;

/// A governed job's cgroup shape for [`plan`]: the leaf the runtime
/// trampoline enters, and what mints the recorded container name.
pub struct GovernedJob {
    /// Payload leaf (`JobCgroup::leaf`); crun splits it into
    /// `runtime` and `libpod-payload-<id>`.
    pub leaf: PathBuf,
    /// Fencing generation, part of the recorded name.
    pub generation: u64,
    /// The farmd binary carrying `__exec` (the worker's `current_exe`).
    pub exe: PathBuf,
}

/// Why a governed container profile refuses, if so. The nesting
/// proven by inspection is Podman `--cgroups=split` with
/// `network="none"` and no Podman service: a service would create
/// the container in its own cgroup, not the leaf the CLI entered,
/// and pasta's placement under split is unprobed. Config load
/// refuses the profile shapes; `plan` rechecks them so no
/// construction path governs by accident.
pub fn governed_container_error(kind: &str, network: &str, container_host: bool) -> Option<String> {
    if kind != "podman" {
        return Some(format!(
            "governor-container-nesting-unproven: governed {kind} containers are unproven; governed workers run host profiles, or podman --cgroups=split with network none"
        ));
    }
    if network != "none" {
        return Some(format!(
            "governor-container-network-unproven: governed podman network {network:?}; only network none is proven inside the job cgroup (pasta/host placement unprobed)"
        ));
    }
    container_host.then(|| {
        "governor-container-host-refused: CONTAINER_HOST names a podman service, which would create the container in the service's cgroup, not the governed job leaf; unset it".to_string()
    })
}

/// Whether `podman run --help` names `split` among the `--cgroups`
/// values — read from that flag's own text, not any `split` the
/// help happens to carry elsewhere.
fn help_names_split(help: &str) -> bool {
    help.split("--cgroups")
        .nth(1)
        .is_some_and(|rest| rest.chars().take(300).collect::<String>().contains("split"))
}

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
        // egress and devices refuse under CONTAINER_HOST. The
        // containers keys are the same rule for the grant itself
        // (#3066 farmd-device-profiles): settled config naming
        // default devices, volumes, privileged, annotations (which
        // can carry keep-original-groups), or cgroup writes would
        // hand a profile exactly what farmd never declared, so the
        // override empties them and only farmd's own argv grants.
        // Seccomp stays the settled runtime default, said as such:
        // no override value here is proven to mean the builtin.
        f.write_all(
            b"[engine]\nremote=false\nenv=[]\n[network]\npasta_options=[]\n[containers]\ndevices=[]\nvolumes=[]\nprivileged=false\nannotations=[]\ncgroup_conf=[]\n",
        )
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
        // Network and governor cross-checks live in `load_config`,
        // which can see them; the allowlist and kind refuse here.
        if let Err(e) = validate_devices(&self.devices) {
            return bad(e);
        }
        if !self.devices.is_empty() && self.kind != "podman" {
            return bad(format!(
                "device-executor-unproven: {} (devices are ungoverned rootless podman only; no host fallback)",
                self.kind
            ));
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
        self.pin_command(&mut c)?;
        Ok(c)
    }
    /// The endpoint pin alone, so a governed spawn can carry it on
    /// the `__exec` trampoline that execs the runtime: the
    /// containers.conf fd has CLOEXEC cleared in `pre_exec`, so
    /// `/proc/self/fd/N` is still the sealed memfd after both execs.
    fn pin_command(&self, c: &mut Command) -> Result<(), String> {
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
        Ok(())
    }
    /// One bounded runtime CLI call: an overall deadline covering the
    /// child and its pipes, capped output, its own process group so a
    /// hung CLI cannot outlive the call. Pipes are nonblocking and read
    /// here rather than in threads: a CLI that exits leaving a helper
    /// holding stdout cannot stretch the call past the child's exit
    /// (only bytes already in the pipe are taken), and thread exhaustion
    /// cannot panic a stop into an unwind.
    fn call(&self, args: &[String]) -> Result<(bool, String), String> {
        self.call_within(args, Duration::from_secs(15))
    }
    fn call_within(&self, args: &[String], bound: Duration) -> Result<(bool, String), String> {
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
        let deadline = Instant::now() + bound;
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
    /// Whether this Podman names `--cgroups=split` in `run --help`.
    /// Split is Podman/crun-version-dependent, and there is no silent
    /// fallback to `disabled`: its OOM group-kills CLI, conmon, and
    /// payload together, a different contract nobody configured.
    fn split_error(&self) -> Option<String> {
        let unavailable = |why: String| {
            Some(format!(
                "governor-container-split-unavailable: podman run --help does not name split among the --cgroups values ({why}); no fallback to --cgroups=disabled"
            ))
        };
        match self.call(&["run".into(), "--help".into()]) {
            Ok((true, out)) if help_names_split(&out) => None,
            Ok((true, _)) => unavailable("flag values read".into()),
            Ok((false, out)) => unavailable(truncate_str(&clean_text(out.trim()), 200)),
            Err(e) => unavailable(e),
        }
    }
    /// Preflight one container attempt: present, rootless, pinned image
    /// present for this architecture, the `cpuset` controller too
    /// where the profile opted in, and `--cgroups=split` where
    /// governed. Failure is could-not-run by name,
    /// never a pull, a tag, or a host fallback.
    pub fn preflight(&self, cpuset: bool, governed: bool) -> Result<RuntimeInfo, String> {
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
        if governed {
            if let Some(e) = self.split_error() {
                return Err(e);
            }
        }
        self.image_present(&info)?;
        Ok(info)
    }
    /// Doctor lines for one executor, and whether jobs could run here
    /// (the CLI exits nonzero when any report is unhealthy). Runs no
    /// job, pulls nothing, starts no container; the gaps it can see
    /// are named lines. It does not prove SSH, the server, Git, a
    /// profile program, or a real job.
    pub fn doctor(
        &self,
        label: &str,
        network: &str,
        cpuset: bool,
        governed: bool,
    ) -> (Vec<String>, bool) {
        let mut healthy = self.kind == "host";
        let mut lines = vec![format!("{label}: executor {}", self.kind)];
        // A governed container's own refusals, read before any
        // capability is claimed for it.
        let container_host = container_host_set();
        let governed_error = (governed && self.kind != "host")
            .then(|| {
                governed_container_error(&self.kind, network, container_host)
                    .or_else(|| self.split_error())
            })
            .flatten();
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
                                "  capabilities: {}, read-only root, cap-drop ALL{}, CPU quota{}+thread-cap env/memory (no swap)/pids limits{}; {}, farmd never pulls or prunes",
                                network_capability(network),
                                if self.devices.is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        ", devices {}",
                                        self.devices
                                            .iter()
                                            .map(|d| format!("{}:{}", d.path, d.access))
                                            .collect::<Vec<_>>()
                                            .join(",")
                                    )
                                },
                                if cpuset {
                                    "+cpuset"
                                } else {
                                    " (no cpuset: nproc may report the host)"
                                },
                                if self.kind == "docker" {
                                    " (cgroup v2; controllers unreported by docker info)"
                                } else {
                                    ""
                                },
                                if governed && governed_error.is_none() {
                                    "/work is the declared ext4 image (checkout, log, and image store outside the declaration)"
                                } else {
                                    "no enforced container disk quota"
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
        if governed && self.kind != "host" {
            match &governed_error {
                Some(e) => {
                    lines.push(format!("  {e}: jobs refuse"));
                    healthy = false;
                }
                None => lines.push(format!(
                    "  governed podman (network none): --cgroups=split named by run --help, runtime+payload+storage in the job cgroup, payload memory is the declaration minus a {CONTAINER_RUNTIME_RESERVE_BYTES}-byte runtime reserve, read-only in-box cgroup (no delegated nesting), setup/checkout outside caps, /work FUSE allow_other (needs user_allow_other in /etc/fuse.conf; state root stays 700)"
                )),
            }
        }
        if network == "egress" && container_host {
            lines.push(
                "  network-egress-unenforceable: CONTAINER_HOST names a podman service the pasta_options pin cannot reach; jobs refuse"
                    .into(),
            );
            healthy = false;
        }
        // The host device, opened: doctor starts no container, so
        // this never claims in-container use.
        match device_shape_error(&self.devices, &self.kind, network, governed, container_host) {
            Some(e) => {
                lines.push(format!("  {e}: jobs refuse"));
                healthy = false;
            }
            None => {
                for g in &self.devices {
                    match probe_device(g) {
                        Ok(s) => lines.push(format!(
                            "  device {}:{} label {} host probe ok (rdev {}:{}, mode {:04o}{}); host open proven, in-container use is the recorded acceptance probe and the job's own assertion, doctor starts no container",
                            g.path,
                            g.access,
                            s.label,
                            s.major,
                            s.minor,
                            s.mode,
                            s.api_version
                                .map(|v| format!(", KVM API {v}"))
                                .unwrap_or_default()
                        )),
                        Err(e) => {
                            lines.push(format!("  {e}: jobs refuse"));
                            healthy = false;
                        }
                    }
                }
            }
        }
        (lines, healthy)
    }
}

/// A recorded container: the runtime that made it, the cidfile the
/// runtime wrote its ID into, and governed only the exact name
/// recorded before spawn. The only container farmd may stop.
pub struct Container {
    ex: Executor,
    cidfile: PathBuf,
    name: Option<String>,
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
    /// Governed only; absent on old and ungoverned records, which
    /// stay ID-only exactly as they were written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    name: Option<String>,
}

/// A name this tree could have minted, and nothing a record could
/// smuggle into a removal: `farmd-` plus safe characters, never a
/// flag. Anything else is a corrupt record, retained unproven.
fn recorded_name_ok(name: &str) -> bool {
    name.starts_with("farmd-")
        && name.len() <= 255
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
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
    /// What removal keys on: the cidfile ID where the runtime wrote
    /// one, else the governed recorded name — a trampoline frozen
    /// before exec, or a crash mid-create, left no cidfile, and
    /// inspect's "no such container" proves both. Ungoverned
    /// attempts carry no name and stay ID-only.
    fn target(&self) -> Option<String> {
        self.id()
            .or_else(|| self.name.clone().filter(|n| recorded_name_ok(n)))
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
    /// Removal gets a longer bound than a probe: after a governed
    /// cgroup kill it must reconcile the recorded exit and unmount
    /// the overlay, shm, and FUSE `/work` bind on a loaded box.
    /// (The past-15s measurement that first named this bound was
    /// not load: conmon had been SIGKILLed with its payload, so
    /// the unreaped init zombie made `rm` spend its whole stop
    /// grace and refuse; the governor now kills the payload
    /// first. The bound stays, unbumped, for the unmount itself.)
    /// Killing `rm` at the probe bound leaves those mounts
    /// busy and custody unproven (the slot held) over a container
    /// already proven empty; the lease renews on its own thread, so
    /// waiting here costs only the slot custody would hold anyway.
    /// Still bounded, and inspect alone decides custody.
    fn remove_and_prove(&self, id: &str, mut action: String, notes: Vec<String>) -> Custody {
        let mut notes = notes;
        notes.extend(call_note(
            "rm",
            self.ex.call_within(
                &["rm".into(), "-f".into(), "-v".into(), id.into()],
                Duration::from_secs(60),
            ),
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
    /// Remove the recorded container after a natural exit, a cgroup
    /// kill, or a predecessor's death: by ID, else governed name.
    pub fn finish(&self) -> Custody {
        let Some(id) = self.target() else {
            return unproven("no container ID was recorded".into());
        };
        self.remove_and_prove(&id, format!("removed recorded container {id}"), vec![])
    }
    /// Stop the recorded container: grace, then kill, then remove. If
    /// the runtime never recorded an ID and no governed name stands,
    /// only the CLI's own proven group is stopped and custody stays
    /// unproven. (Governed cancel does not come here: the cgroup
    /// kill is its SIGKILL, as for host.)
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
        let Some(id) = id.or_else(|| self.target()) else {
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
/// by recorded ID, else the governed recorded name. Called before a
/// worker claims anything — after scope recovery killed the job
/// cgroups, an order the probe proved safe: removal and inspect-gone
/// still answer with the job root gone; one
/// worker owns a state directory, as attempt directories already
/// assumed. A record is deleted only when removal is proven: an
/// unparsable, ID-and-name-less, or unanswered record refuses the
/// start by name, because that container may still be running
/// unaccounted.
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
        let recorded = serde_json::from_str::<Recorded>(&text).ok().filter(|r| {
            matches!(r.executor.kind.as_str(), "podman" | "docker")
                && validate_devices(&r.executor.devices).is_ok()
                && (r.executor.devices.is_empty() || r.executor.kind == "podman")
                && r.name
                    .as_ref()
                    .is_none_or(|n| r.executor.kind == "podman" && recorded_name_ok(n))
        });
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
            name: r.name,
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
/// environment, no `--cpuset-cpus` at all. `governed` is the job
/// cgroup a container must live inside (Podman `--cgroups=split`,
/// network none; the root already carries quota, cpuset, and caps),
/// `None` for host and ungoverned attempts.
pub fn plan(
    ex: &Executor,
    argv: &[String],
    job: &Job,
    dirs: &AttemptDirs,
    network: &str,
    cpus: Option<&[u32]>,
    governed: Option<&GovernedJob>,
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
    // Rechecked here so no construction path grants a device by
    // accident: config load is not the only caller.
    if let Some(e) = device_shape_error(
        &ex.devices,
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
    ) {
        return Err(e);
    }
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
    let container_host = container_host_set();
    // Governed refusals before any runtime call: the wrong kind,
    // network, or a Podman service runs nothing, and a declaration
    // the runtime reserve would swallow is named, not trimmed.
    let memory = match governed {
        Some(_) => {
            if let Some(e) = governed_container_error(&ex.kind, network, container_host) {
                return Err(e);
            }
            let floor = CONTAINER_RUNTIME_RESERVE_BYTES + CONTAINER_MIN_PAYLOAD_BYTES;
            if r.memory_bytes < floor {
                return Err(format!(
                    "governor-container-memory-under-reserve: memory_bytes {} under the {CONTAINER_RUNTIME_RESERVE_BYTES}-byte runtime reserve plus {CONTAINER_MIN_PAYLOAD_BYTES} payload bytes",
                    r.memory_bytes
                ));
            }
            r.memory_bytes - CONTAINER_RUNTIME_RESERVE_BYTES
        }
        None => r.memory_bytes,
    };
    let network_arg = network_arg(network, &ex.kind, container_host)?;
    ex.preflight(cpus.is_some(), governed.is_some())?;
    // Per attempt, after rootless is proven: an absent, denied, or
    // wrong device is could-not-run by name, never a spawn without
    // it or a host fallback.
    for g in &ex.devices {
        probe_device(g)?;
    }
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
    // Governed only, a deterministic name: a trampoline frozen in
    // the leaf never execs Podman and a crash mid-create may write
    // no cidfile, so custody needs an exact name known before spawn.
    // The attempt hash keeps two state directories on one store
    // apart; the job and generation keep attempts apart.
    let name = governed.map(|g| {
        format!(
            "farmd-{}-g{}-{}",
            job.id,
            g.generation,
            &sha256_hex(attempt.display().to_string().as_bytes())[..16]
        )
    });
    // Recorded before spawn, so a dead worker's successor can remove
    // exactly this attempt's container and nothing else.
    // Crash-custody state, so atomic like every other record.
    atomic_write(
        &attempt.join("container.json"),
        serde_json::to_string(&Recorded {
            executor: ex.clone(),
            name: name.clone(),
        })
        .unwrap()
        .as_bytes(),
    )
    .map_err(|e| format!("record container runtime: {e}"))?;
    let argv = expand("/work", "/checkout");
    // Sized from payload memory, not the declaration: tmpfs pages
    // are charged to the payload cgroup the reserve already left.
    let tmpfs = (memory / 4).clamp(8 * 1024 * 1024, 256 * 1024 * 1024);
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
    // Exactly one flag per grant, sorted, and nothing else changed:
    // `--cap-drop=ALL` above stands unamended, no capability,
    // seccomp, group, or device-cgroup flag rides along. Empty
    // grants leave the vector byte-identical.
    let mut devices: Vec<&DeviceGrant> = ex.devices.iter().collect();
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    for g in devices {
        args.push(format!("--device={}:{}:{}", g.path, g.path, g.access));
    }
    if let Some(name) = &name {
        // Split, never the default: default Podman asks the user
        // manager for a scope outside the worker entirely. Split
        // divides the leaf the CLI entered into `runtime` (CLI and
        // conmon) and the payload carrying the limits below, so the
        // job root's quota, shed, freeze, and kill reach all of it
        // and a payload OOM leaves the CLI to report 137. The other
        // writable tmpfs a read-only root still offers are pinned
        // small and bounded, charged to the same payload memory.
        args.extend([
            "--cgroups=split".to_string(),
            "--name".into(),
            name.clone(),
            format!(
                "--tmpfs=/run:rw,noexec,nosuid,nodev,size={}",
                (memory / 16).clamp(1024 * 1024, 16 * 1024 * 1024)
            ),
            format!(
                "--tmpfs=/var/tmp:rw,noexec,nosuid,nodev,size={}",
                (memory / 8).clamp(4 * 1024 * 1024, 64 * 1024 * 1024)
            ),
        ]);
    }
    args.extend([
        format!(
            "--cpus={}.{:03}",
            r.millicores() / 1000,
            r.millicores() % 1000
        ),
        format!("--memory={memory}"),
        // Memory plus swap equals payload memory: no swap on top.
        // Governed, the root carries the whole declaration (swap 0)
        // and this leaves the runtime reserve beside the payload.
        format!("--memory-swap={memory}"),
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
    // the host; see `cpuset`). Governed, no flag: the job root's
    // cpuset is inherited by the split payload, measured, and a
    // second copy could only disagree with the root.
    if let Some(cpus) = cpus.filter(|_| governed.is_none()) {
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
    let program = match governed {
        // The CLI itself trampolines into the leaf, endpoint pin
        // and all: split only governs what the CLI's own cgroup
        // already holds, so spawning Podman from the supervisor
        // would split the supervisor.
        Some(g) => {
            let mut c = Command::new(&g.exe);
            c.args(["__exec", "--cgroup"])
                .arg(&g.leaf)
                .args(["--runtime", "--", &ex.binary()])
                .args(ex.base_args())
                .args(&args);
            ex.pin_command(&mut c)?;
            c
        }
        None => ex.command(&args)?,
    };
    Ok(Plan {
        program,
        container: Some(Container {
            ex: ex.clone(),
            cidfile,
            name,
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
            name: None,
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
    #[test]
    fn call_within_honours_its_bound() {
        // The removal bound is only a fix if the deadline it passes
        // is the one enforced: the same slow CLI times out under a
        // short bound and answers under a longer one.
        let dir = std::env::temp_dir().join(format!(
            "farmd-call-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("slow");
        std::fs::write(&bin, "#!/bin/sh\nsleep 1\necho done\n").unwrap();
        std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let ex = Executor {
            kind: "oci-runner".into(),
            binary: Some(bin.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let e = ex
            .call_within(&["rm".into()], Duration::from_millis(50))
            .unwrap_err();
        assert!(e.starts_with("runtime-timeout:"), "{e}");
        assert_eq!(
            ex.call_within(&["rm".into()], Duration::from_secs(30))
                .unwrap(),
            (true, "done\n".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn governed_refusals_and_split_help() {
        assert!(governed_container_error("podman", "none", false).is_none());
        for (kind, network, host, why) in [
            (
                "docker",
                "none",
                false,
                "governor-container-nesting-unproven",
            ),
            (
                "oci-runner",
                "none",
                false,
                "governor-container-nesting-unproven",
            ),
            (
                "podman",
                "egress",
                false,
                "governor-container-network-unproven",
            ),
            (
                "podman",
                "host",
                false,
                "governor-container-network-unproven",
            ),
            // A local unix service included: it still creates the
            // container in its own cgroup.
            ("podman", "none", true, "governor-container-host-refused"),
        ] {
            let e = governed_container_error(kind, network, host).unwrap();
            assert!(e.starts_with(why), "{kind} {network} {host}: {e}");
        }
        assert!(help_names_split(
            "      --cgroups string   (\"enabled\"|\"disabled\"|\"no-conmon\"|\"split\")\n"
        ));
        assert!(!help_names_split(
            "      --cgroups string   (\"enabled\"|\"disabled\")\n"
        ));
        // A `split` elsewhere in the help is not the flag's value.
        assert!(!help_names_split(&format!(
            "--cgroups string (enabled){}\n--other split a thing\n",
            " ".repeat(320)
        )));
        assert!(recorded_name_ok("farmd-j1-g2-0123456789abcdef"));
        for bad in ["-f", "other", "farmd-x;rm", "farmd- x", "farmd-/x"] {
            assert!(!recorded_name_ok(bad), "{bad}");
        }
        // Old records carry no name and still parse ID-only.
        let r: Recorded = serde_json::from_str(
            r#"{"executor":{"kind":"docker","image":null,"binary":null,"pids":32,"storage_root":null}}"#,
        )
        .unwrap();
        assert!(r.name.is_none() && r.executor.devices.is_empty());
        // Empty grants serialise to the old record byte for byte.
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"executor":{"kind":"docker","image":null,"binary":null,"pids":32,"storage_root":null}}"#
        );
    }

    #[test]
    fn device_allowlist_shape_and_probe_refusals() {
        let kvm = DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        };
        assert!(validate_devices(std::slice::from_ref(&kvm)).is_ok());
        assert_eq!(device_label("/dev/kvm"), Some("dev-kvm"));
        for (path, access, why) in [
            ("dev/kvm", "rw", "device-not-allowlisted"),
            ("/dev/*", "rw", "device-not-allowlisted"),
            ("/dev/mem", "rw", "device-not-allowlisted"),
            ("/dev/../dev/kvm", "rw", "device-not-allowlisted"),
            ("/dev/kvm/", "rw", "device-not-allowlisted"),
            ("/dev/kvm", "r", "device-access-refused"),
            ("/dev/kvm", "w", "device-access-refused"),
            ("/dev/kvm", "rwm", "device-access-refused"),
            ("/dev/kvm", "m", "device-access-refused"),
            ("/dev/kvm", "", "device-access-refused"),
        ] {
            let g = DeviceGrant {
                path: path.into(),
                access: access.into(),
            };
            let e = validate_devices(&[g]).unwrap_err();
            assert!(e.starts_with(why), "{path} {access}: {e}");
        }
        assert!(validate_devices(&[kvm.clone(), kvm.clone()])
            .unwrap_err()
            .starts_with("device-duplicate"));
        assert!(validate_devices(&vec![kvm.clone(); 5])
            .unwrap_err()
            .starts_with("device-too-many"));
        // No privileged/capability/seccomp/group field exists, and
        // the serde error names the one that was typed.
        for field in ["privileged", "capabilities", "seccomp", "group_add"] {
            let e =
                serde_json::from_str::<Executor>(&format!(r#"{{"kind":"podman","{field}":true}}"#))
                    .unwrap_err()
                    .to_string();
            assert!(e.contains(field), "{field}: {e}");
        }
        let one = std::slice::from_ref(&kvm);
        assert!(device_shape_error(one, "podman", "none", false, false).is_none());
        assert!(device_shape_error(&[], "host", "host", true, true).is_none());
        for (kind, net, gov, host, why) in [
            ("host", "none", false, false, "device-executor-unproven"),
            ("docker", "none", false, false, "device-executor-unproven"),
            (
                "oci-runner",
                "none",
                false,
                false,
                "device-executor-unproven",
            ),
            ("podman", "egress", false, false, "device-network-unproven"),
            ("podman", "host", false, false, "device-network-unproven"),
            ("podman", "none", true, false, "device-governed-unproven"),
            (
                "podman",
                "none",
                false,
                true,
                "device-runtime-service-unproven",
            ),
        ] {
            let e = device_shape_error(one, kind, net, gov, host).unwrap();
            assert!(e.starts_with(why), "{kind} {net} {gov} {host}: {e}");
        }
        // Probe identity without weakening the allowlist: missing,
        // regular file, symlink, wrong rdev, and a denied open.
        let dir = std::env::temp_dir().join(format!(
            "farmd-device-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plain"), b"x").unwrap();
        std::os::unix::fs::symlink("/dev/null", dir.join("link")).unwrap();
        let at = |n: &str| dir.join(n).to_string_lossy().into_owned();
        assert!(probe_path(&at("missing"), 10, 232, None)
            .unwrap_err()
            .starts_with("device-absent"));
        for p in [at("plain"), at("link"), "/dev/null".to_string()] {
            let e = probe_path(&p, 10, 232, None).unwrap_err();
            assert!(e.starts_with("device-identity-mismatch"), "{p}: {e}");
        }
        // The same path at its real identity opens.
        assert!(probe_path("/dev/null", 1, 3, None).is_ok());
        assert!(
            device_open_error("/dev/kvm", &std::io::Error::from_raw_os_error(libc::EACCES))
                .starts_with("device-denied")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
