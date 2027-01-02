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
//! verified checkout (read-only). A governed profile may instead name
//! a subordinate identity (the worker unmapped, root setup that drops
//! to a builder), allowlisted capabilities, and a writable root
//! filesystem; none of that is a submitter's to ask for. A Podman
//! profile may also name a writable `/build` on kernel tmpfs, sized
//! from payload memory, since the FUSE `/work` records permissions
//! without enforcing them, or an empty tmpfs mount from a closed
//! allowlist (default empty; today `/test`), for a test working
//! directory that asserts its literal path rather than accepting one
//! under `/work`. A profile may also name explicit
//! allowlisted devices (default empty; today `/dev/kvm` `rw`,
//! ungoverned rootless Podman at network none only, host-probed per
//! attempt) — never a privileged flag. Declared CPU, memory, and pids
//! need controllers an administrator delegated, and doctor names that
//! repair where they're missing; the one alternative is a profile that
//! names `limits: "wall-timeout-only"` in config (#3172), which runs
//! uncapped for trusted submitters on a one-slot worker rather than
//! farmd discovering an undelegated box and quietly dropping the caps.
//! Ungoverned container disk has no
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

/// The bound one ordinary runtime CLI call gets. Preflight and the
/// background image probe must read the same number here: the probe
/// stands in for preflight's `info` and `image inspect`, so a bound
/// of its own in either direction would let it call a store warm
/// that every job then times out on, or cold while jobs would run.
const RUNTIME_CALL_BOUND: Duration = Duration::from_secs(15);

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
/// group field beside it, and the capability list a
/// subordinate identity may name (#3112 farmd-executor-idmap) never
/// rides with a device.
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
                unsafe { libc::ioctl(f.as_raw_fd(), 0xAE00 as libc::Ioctl, 0 as libc::c_ulong) };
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

fn identity_size_default() -> u32 {
    65_536
}

/// A subordinate user namespace a profile may name (#3112
/// farmd-executor-idmap). farmd derives `--uidmap=0:1:<size>
/// --gidmap=0:1:<size> --user=<uid>:<gid>` and accepts no mapping
/// string from config. The worker's own ID isn't mapped at all, so
/// container root is the first subordinate ID rather than the host
/// account, and the system groups an image knows about exist inside.
/// Absent means today's `--userns=keep-id` at the worker's own ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Identity {
    /// IDs mapped, starting at container 0 (default 65536, at most
    /// that, and the worker needs that many subordinate IDs).
    #[serde(default = "identity_size_default")]
    pub size: u32,
    /// Starting uid inside the container, below `size`. Root setup
    /// that drops to a builder starts at 0; capabilities need that.
    pub uid: u32,
    /// Starting gid inside the container, below `size`.
    pub gid: u32,
}

/// The capabilities a profile may name beside `--cap-drop=ALL`. A
/// closed list in code, like `DEVICES`: each addition is its own
/// probe and security call. These are what root setup needs to own
/// the build tree, keep set-id bits on files it installs, and drop
/// to the builder — `SYS_ADMIN`, `MKNOD`, `SETFCAP`,
/// `SETPCAP`, and the `NET_*` family stay out. Leaving `SETPCAP`
/// out has a stated cost: nothing inside can drop the bounding
/// set, so a dropped builder keeps whatever was granted there
/// beside empty effective and permitted sets under NoNewPrivs.
/// The contract says that in words rather than growing the list.
const CAPABILITIES: &[&str] = &[
    "CHOWN",
    "DAC_OVERRIDE",
    "FOWNER",
    "FSETID",
    "KILL",
    "SETGID",
    "SETUID",
];

/// Validate an identity and its capabilities on their own terms,
/// shared verbatim by worker config, the recorded container, and the
/// profile manifest so the three cannot drift.
pub fn validate_identity(
    identity: Option<&Identity>,
    capabilities: &[String],
) -> Result<(), String> {
    if let Some(i) = identity {
        if !(2..=65_536).contains(&i.size) || i.uid >= i.size || i.gid >= i.size {
            return Err(format!(
                "identity-range-invalid: size {} uid {} gid {}, want size in 2..=65536 and both IDs below it",
                i.size, i.uid, i.gid
            ));
        }
    }
    if capabilities.len() > CAPABILITIES.len() {
        return Err(format!(
            "capabilities-too-many: {} named, at most {}",
            capabilities.len(),
            CAPABILITIES.len()
        ));
    }
    for (n, c) in capabilities.iter().enumerate() {
        if !CAPABILITIES.contains(&c.as_str()) {
            return Err(format!(
                "capabilities-not-allowlisted: {c:?} (uppercase, no CAP_ prefix, one of {})",
                CAPABILITIES.join(", ")
            ));
        }
        if capabilities[..n].contains(c) {
            return Err(format!("capabilities-duplicate: {c}"));
        }
    }
    if !capabilities.is_empty() && identity.is_none() {
        return Err(
            "capabilities-without-identity: capabilities need an identity, so their subject isn't whoever the worker happens to be"
                .into(),
        );
    }
    if !capabilities.is_empty() && identity.is_some_and(|i| i.uid != 0) {
        // Capabilities don't survive exec for a non-root process
        // unless they're ambient, and farmd has no binary inside the
        // image to raise them with. A field that silently does
        // nothing is worse than a refusal.
        return Err(format!(
            "capabilities-non-root-unproven: starting uid {} (capabilities are for root setup that drops; a non-root start may not keep them across exec)",
            identity.map(|i| i.uid).unwrap_or(0)
        ));
    }
    Ok(())
}

/// An identity grant and the devices beside it. The worker isn't mapped, so only the governed
/// shape can serve it: `/work` is an ext4 image the worker deletes
/// whole whatever ownership is inside, while a host directory would
/// strand outputs and residue under subordinate IDs cleanup can't
/// reach. Rootless Podman at network none, no service, and never
/// beside a device, whose grant was probed ungoverned at the
/// worker's own ID.
pub struct IdentityGrant<'a> {
    /// The mapping, if named.
    pub identity: Option<&'a Identity>,
    /// Named capabilities.
    pub capabilities: &'a [String],
    /// `--read-only=false`, named rather than omitted.
    pub writable_rootfs: bool,
    /// Device grants beside it, which refuse in combination.
    pub devices: &'a [DeviceGrant],
}

/// Why one identity grant refuses in this shape, if so.
pub fn identity_shape_error(
    grant: &IdentityGrant<'_>,
    kind: &str,
    network: &str,
    governed: bool,
    container_host: bool,
) -> Option<String> {
    let (identity, capabilities, writable_rootfs, devices) = (
        grant.identity,
        grant.capabilities,
        grant.writable_rootfs,
        grant.devices,
    );
    if writable_rootfs && identity.is_none() {
        return Some(
            "writable-rootfs-without-identity: a writable root filesystem is for subordinate root setup, not a general loosening"
                .into(),
        );
    }
    if identity.is_none() && capabilities.is_empty() {
        return None;
    }
    if let Err(e) = validate_identity(identity, capabilities) {
        return Some(e);
    }
    if kind != "podman" {
        return Some(format!(
            "identity-executor-unproven: {kind} (a subordinate mapping is governed rootless podman only; no host fallback)"
        ));
    }
    if network != "none" {
        return Some(format!(
            "identity-network-unproven: network {network:?} (only network none is proven over a subordinate mapping)"
        ));
    }
    if !governed {
        return Some(
            "identity-ungoverned-unproven: the worker isn't mapped, so a host work directory would strand outputs and residue under subordinate IDs; governed ext4-image /work only"
                .into(),
        );
    }
    if !devices.is_empty() {
        return Some(
            "identity-device-unproven: a device grant was probed ungoverned at the worker's own ID, not over a subordinate mapping"
                .into(),
        );
    }
    container_host.then(|| {
        "identity-runtime-service-unproven: CONTAINER_HOST names a podman service, which would resolve the subordinate ranges and apply its own settled config; unset it"
            .to_string()
    })
}

/// Why a writable `/build` refuses in this shape, if so. Podman
/// only, on the empty mounts' terms: a host grant would mean
/// mounting over the host's own `/build`, while network, the
/// governor, and a Podman service don't narrow a tmpfs that carries
/// no host bytes and no device.
pub fn build_mount_shape_error(build_mount: bool, kind: &str) -> Option<String> {
    (build_mount && kind != "podman").then(|| {
        format!(
            "build-mount-executor-unproven: {kind} (a writable /build tmpfs is podman only; no host fallback)"
        )
    })
}

/// The empty mounts a profile may name (#3112 farmd-executor-idmap).
/// A closed list in code, like `DEVICES`: a new entry is its own probe
/// and security call, not a config edit, so nobody can name `/etc`,
/// `/work`, `/checkout`, `/proc`, a nested path, or a spelling like
/// `/test/` and have it normalised into something the code didn't
/// agree to. `/test` is the one entry because a test working
/// directory can assert that literal path, an empty tmpfs, and a
/// writable marker, which a directory under `/work` doesn't satisfy
/// however empty it starts. A path whose bytes have to persist back
/// into `/work` isn't an entry waiting to happen, either; that's a
/// bind decision of its own.
const EMPTY_MOUNTS: &[&str] = &["/test", "/scratch"];

/// Validate empty mounts against the allowlist, shared verbatim by
/// worker config, the recorded container, and the profile manifest so
/// the three cannot drift. The cap is four rather than the list's own
/// length, as with devices, so a duplicate and an over-long list each
/// keep a name a test can reach.
pub fn validate_empty_mounts(mounts: &[String]) -> Result<(), String> {
    if mounts.len() > 4 {
        return Err(format!(
            "empty-mount-too-many: {} named, at most 4",
            mounts.len()
        ));
    }
    for (n, m) in mounts.iter().enumerate() {
        if !EMPTY_MOUNTS.contains(&m.as_str()) {
            return Err(format!(
                "empty-mount-not-allowlisted: {m:?} (exact allowlisted paths only: {})",
                EMPTY_MOUNTS.join(", ")
            ));
        }
        if mounts[..n].contains(m) {
            return Err(format!("empty-mount-duplicate: {m}"));
        }
    }
    Ok(())
}

/// The settled runtime filter, and the default.
pub const SECCOMP_DEFAULT: &str = "runtime-default";
fn seccomp_default() -> String {
    SECCOMP_DEFAULT.into()
}
fn seccomp_is_default(v: &String) -> bool {
    v == SECCOMP_DEFAULT
}

/// Why a seccomp policy refuses in this shape (#3113). Two values, no
/// path or content from config: an inherited filter can't be allowlisted
/// around, since stacked seccomp gives ERRNO precedence over TRACE.
pub fn seccomp_shape_error(
    value: &str,
    devices: &[DeviceGrant],
    kind: &str,
    network: &str,
    _governed: bool,
    container_host: bool,
) -> Option<String> {
    match value {
        SECCOMP_DEFAULT => None,
        "unconfined" => {
            if kind != "podman" { return Some(format!("seccomp-executor-unproven: {kind} (unconfined is rootless podman only; no host fallback)")); }
            if network != "none" { return Some(format!("seccomp-network-unproven: network {network:?} (only network none may drop the filter)")); }
            if !devices.is_empty() { return Some("seccomp-device-unproven: a device grant wasn't probed without a syscall filter".into()); }
            container_host.then(|| "seccomp-runtime-service-unproven: CONTAINER_HOST names a podman service whose settled config could apply a filter the argv says isn't there; unset it".to_string())
        }
        _ => Some(format!("seccomp-not-allowlisted: {value:?} (runtime-default or unconfined; a pinned custom profile is future work)")),
    }
}

/// Why unmasking /proc refuses in this shape (#3113). Masked proc
/// paths lock the mount, so a nested namespace can't mount fresh
/// proc ("Mount too revealing", probed); unmask=/proc/* fixes that
/// and nothing wider is offered.
pub fn unmask_shape_error(
    unmask: bool,
    devices: &[DeviceGrant],
    kind: &str,
    network: &str,
    _governed: bool,
    container_host: bool,
) -> Option<String> {
    if !unmask {
        return None;
    }
    if kind != "podman" {
        return Some(format!(
            "unmask-executor-unproven: {kind} (unmasking /proc is rootless podman only)"
        ));
    }
    if network != "none" {
        return Some(format!(
            "unmask-network-unproven: network {network:?} (only network none may unmask /proc)"
        ));
    }
    if !devices.is_empty() {
        return Some(
            "unmask-device-unproven: a device grant wasn't probed beside unmasked /proc".into(),
        );
    }
    container_host.then(|| "unmask-runtime-service-unproven: CONTAINER_HOST names a podman service whose settled config could mask what the argv unmasks; unset it".to_string())
}

/// Why unconfined system paths refuse in this shape (#3113). Fresh
/// sysfs stays denied under unmask alike; the shape probes found
/// systempaths=unconfined the narrow answer (#3113 probe record).
/// An identity refuses beside it, which also keeps capabilities
/// empty and the root read-only, since both need one. The flag drops
/// Podman's masked and read-only system paths together: the probe
/// found /proc/keys readable while kcore, timer_list, sysrq-trigger
/// and firmware still refused and sysrq and hostname writes were
/// denied, so named trusted submitters are the boundary.
pub fn systempaths_shape_error(
    grant: bool,
    identity: bool,
    devices: &[DeviceGrant],
    kind: &str,
    network: &str,
    _governed: bool,
    container_host: bool,
) -> Option<String> {
    if !grant {
        return None;
    }
    if kind != "podman" {
        return Some(format!("systempaths-executor-unproven: {kind} (unconfined system paths are rootless podman only)"));
    }
    if network != "none" {
        return Some(format!("systempaths-network-unproven: network {network:?} (only network none may unconfine system paths)"));
    }
    if identity {
        return Some("systempaths-identity-unproven: subordinate root, capabilities and a writable root weren't probed beside unconfined system paths".into());
    }
    if !devices.is_empty() {
        return Some("systempaths-device-unproven: a device grant wasn't probed beside unconfined system paths".into());
    }
    container_host.then(|| "systempaths-runtime-service-unproven: CONTAINER_HOST names a podman service whose settled config could confine what the argv unconfines; unset it".to_string())
}

/// Why a delegated payload cgroup refuses in this shape (#3113).
/// Governed only, because only a job root gives custody over the
/// children nested code creates, and only beside unconfined seccomp
/// and system paths. The hook does the mounting itself now (#3120
/// farmd-cgroup-mount), but the combination is the shape that was
/// probed and nobody has re-probed delegation without either grant,
/// so a delegated-only profile would still promise nesting that
/// hasn't been shown to work. The combination lives here rather than
/// at config load, so
/// admission, plan, doctor, manifest validation, and reaping all
/// refuse the same shape by the same name.
#[allow(clippy::too_many_arguments)]
pub fn delegated_cgroup_shape_error(
    grant: bool,
    identity: bool,
    devices: &[DeviceGrant],
    kind: &str,
    network: &str,
    governed: bool,
    container_host: bool,
    seccomp: &str,
    systempaths_unconfined: bool,
) -> Option<String> {
    if !grant {
        return None;
    }
    if kind != "podman" {
        return Some(format!("delegated-cgroup-executor-unproven: {kind} (a delegated cgroup is rootless podman only)"));
    }
    if network != "none" {
        return Some(format!("delegated-cgroup-network-unproven: network {network:?} (only network none may delegate a cgroup)"));
    }
    if identity {
        return Some("delegated-cgroup-identity-unproven: subordinate root, capabilities and a writable root weren't probed beside a delegated cgroup".into());
    }
    if !governed {
        return Some("delegated-cgroup-ungoverned-unproven: only a governed job leaf can be delegated and cleaned as one root".into());
    }
    if !devices.is_empty() {
        return Some("delegated-cgroup-device-unproven: a device grant wasn't probed beside a delegated cgroup".into());
    }
    if container_host {
        return Some("delegated-cgroup-runtime-service-unproven: CONTAINER_HOST names a podman service whose settled config could create the payload elsewhere; unset it".into());
    }
    if seccomp != "unconfined" || !systempaths_unconfined {
        return Some("delegated-cgroup-combination-unproven: the probed shape also names unconfined seccomp and systempaths, and delegation hasn't been re-probed without them".into());
    }
    None
}

// The two limits words live in `shared`, since the wire and a
// client without an executor judge them too. They're re-exported
// here so nothing that names this module for them has to move.
pub use crate::shared::{LIMITS_CGROUP, LIMITS_WALL_TIMEOUT_ONLY};
fn limits_default() -> String {
    LIMITS_CGROUP.into()
}
fn limits_is_default(v: &String) -> bool {
    v == LIMITS_CGROUP
}

/// The administrator's fix for missing controllers, in words doctor
/// prints beside the finding. farmd can't do any of it itself: it
/// runs as the normal user, a controller the parent cgroup doesn't
/// carry can't be enabled below it however the writes are spelled,
/// and `systemd-run -p Delegate=yes` only passes down what the user
/// manager already holds. Delegation is therefore the preferred
/// repair and `limits: "wall-timeout-only"` the named choice for a
/// box where nobody will make it, rather than a fallback farmd
/// reaches for on its own.
pub fn delegation_remedy(missing: &[&str]) -> String {
    format!(
        "an administrator can delegate them with a drop-in such as /etc/systemd/system/user@.service.d/50-farmd-delegate.conf carrying [Service] and Delegate={} (or Delegate on the unit this worker actually runs in, where that isn't the user manager), then systemctl daemon-reload and a fresh login or user-manager restart, since a running session keeps the cgroup it started with; farmd can't grant itself controllers its parent never delegated, so until then an ungoverned podman profile at network none may instead name \"limits\": \"wall-timeout-only\" for trusted submitters on a one-slot worker, which runs with no cgroup CPU, memory, or pids limits and says so in doctor, the advertisement, and every attempt reason",
        missing.join(" ")
    )
}

/// Why a limits policy refuses in this shape (#3172
/// farmd-controllers-missing). `cgroup` is the ordinary contract and
/// refuses nothing here. `wall-timeout-only` is deliberately the
/// narrowest container farmd runs: ungoverned rootless Podman at
/// network none, no service, and no grant that widens what job code
/// can reach, because the caps those grants were probed under are
/// exactly what's missing. An identity and a delegated cgroup need a
/// governor anyway, so the governed refusal covers them; `widened`
/// carries the rest of that family (unconfined seccomp or system
/// paths, unmasked /proc, an identity, delegation) as one answer,
/// since no combination of them has been probed without a pids or
/// memory bound. Trusted submitters, one slot, and no cpuset live
/// where the config can see them; a tmpfs keeps its own size cap
/// either way, so `/build` and the empty mounts may stay.
#[allow(clippy::too_many_arguments)]
pub fn limits_shape_error(
    value: &str,
    devices: &[DeviceGrant],
    widened: bool,
    kind: &str,
    network: &str,
    governed: bool,
    container_host: bool,
) -> Option<String> {
    match value {
        LIMITS_CGROUP => None,
        LIMITS_WALL_TIMEOUT_ONLY => {
            if kind != "podman" {
                return Some(format!("limits-executor-unproven: {kind} (wall-timeout-only is ungoverned rootless podman only; a host profile already enforces no quota, docker reports no controllers to judge, and the oci-runner refuses whole)"));
            }
            if network != "none" {
                return Some(format!("limits-network-unproven: network {network:?} (a container with no CPU, memory, or pids bound may not also reach a network)"));
            }
            if governed {
                return Some("limits-governed-refused: a governor is its delegated scope, so a governed worker whose controllers are missing refuses as governor-scope-unavailable rather than running unboxed inside a scope that can't cap anything".into());
            }
            if !devices.is_empty() {
                return Some("limits-device-unproven: a device grant was probed under declared CPU, memory, and pids limits, not without them".into());
            }
            if widened {
                return Some("limits-widening-unproven: unconfined seccomp or system paths, unmasked /proc, an identity, or a delegated cgroup hasn't been probed in a container with no pids or memory bound".into());
            }
            container_host.then(|| "limits-runtime-service-unproven: CONTAINER_HOST names a podman service in its own cgroup, whose controllers aren't the ones preflight judged and whose settled config could add limits back or take them away; unset it".to_string())
        }
        _ => Some(format!("limits-not-allowlisted: {value:?} (cgroup or wall-timeout-only; there's no partial policy, because a profile that kept whichever controllers a box happened to carry would mean something different on every host)")),
    }
}

/// Why an empty mount refuses in this shape, if so. Podman only: a
/// host grant would mean mounting over the host's own `/test`, and
/// Docker and the OCI runner haven't proven the shape. Network, the
/// governor, and a Podman service don't narrow it further, since the
/// mount carries no host bytes and no device and the flag is on argv
/// wherever that argv lands.
pub fn empty_mount_shape_error(mounts: &[String], kind: &str) -> Option<String> {
    if mounts.is_empty() {
        return None;
    }
    if let Err(e) = validate_empty_mounts(mounts) {
        return Some(e);
    }
    (kind != "podman").then(|| {
        format!(
            "empty-mount-executor-unproven: {kind} (an empty tmpfs mount is podman only; no host fallback)"
        )
    })
}

/// What the host probe saw for one identity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IdentitySeen {
    /// Total subordinate uids.
    pub uids: u64,
    /// Total subordinate gids.
    pub gids: u64,
    /// The worker's temp directory, resolved: `TMPDIR`, or `/tmp`
    /// where that's unset or empty. Its whole ancestry carries
    /// other-execute, which is what an identity needs of it below.
    pub tmpdir: PathBuf,
}

/// One subordinate file's total for `owner` (by name or numeric ID).
/// Other users' lines aren't farmd's business; a malformed own line
/// fails closed, and so do a range starting at the host root and
/// own ranges that overlap each other. A
/// range spelled by name and again by number is still one owner's,
/// and summing it twice would pass a box `newuidmap` then refuses,
/// which would surface as the job's failure instead of could-not-run.
fn subordinate_total(text: &str, name: Option<&str>, id: u32, label: &str) -> Result<u64, String> {
    let mut ranges: Vec<(u64, u64)> = vec![];
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split(':');
        let owner = fields.next().unwrap_or("");
        if Some(owner) != name && owner != id.to_string() {
            continue;
        }
        let bad = || format!("identity-subordinate-malformed: {label} line {line:?}");
        let start: u64 = fields.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
        let count: u64 = fields.next().and_then(|s| s.parse().ok()).ok_or_else(bad)?;
        if start == 0 {
            return Err(format!(
                "identity-subordinate-malformed: {label} range {start}:{count} starts at the host root; the mapping helper would refuse it"
            ));
        }
        if fields.next().is_some()
            || count == 0
            || start
                .checked_add(count)
                .is_none_or(|e| e > u64::from(u32::MAX) + 1)
        {
            return Err(bad());
        }
        ranges.push((start, count));
    }
    // Adjacent ranges are ordinary; any real overlap refuses, however
    // the lines were ordered or which spelling named the owner.
    ranges.sort_unstable();
    let mut total = 0u64;
    let mut end = 0u64;
    for (start, count) in ranges {
        if start < end {
            return Err(format!(
                "identity-subordinate-overlap: {label} range {start}:{count} overlaps an earlier range for the same worker; newuidmap would refuse the mapping"
            ));
        }
        end = start + count;
        total = total
            .checked_add(count)
            .ok_or_else(|| format!("identity-subordinate-malformed: {label} total overflows"))?;
    }
    Ok(total)
}

fn probe_identity_files(
    identity: &Identity,
    subuid: &Path,
    subgid: &Path,
    name: Option<&str>,
    uid: u32,
) -> Result<(u64, u64), String> {
    let read = |p: &Path, label: &str| {
        // Bounded: these files are small, and a huge one is not a
        // reason to spend the claim loop reading it.
        let f = std::fs::File::open(p)
            .map_err(|e| format!("identity-subordinate-absent: {}: {e}", p.display()))?;
        let mut text = String::new();
        f.take((1 << 20) + 1)
            .read_to_string(&mut text)
            .map_err(|e| format!("identity-subordinate-absent: {}: {e}", p.display()))?;
        if text.len() > 1 << 20 {
            return Err(format!(
                "identity-subordinate-malformed: {label} over 1048576 bytes"
            ));
        }
        Ok(text)
    };
    let seen = (
        subordinate_total(&read(subuid, "subuid")?, name, uid, "subuid")?,
        // Both files key on the user, by name or numeric uid.
        subordinate_total(&read(subgid, "subgid")?, name, uid, "subgid")?,
    );
    // `--uidmap=0:1:<size>` spends intermediate IDs 1..=size, and
    // the worker itself is intermediate 0, so the whole size has to
    // come from subordinate ranges.
    if seen.0 < u64::from(identity.size) || seen.1 < u64::from(identity.size) {
        return Err(format!(
            "identity-subordinate-range: size {} needs that many subordinate IDs, the worker has {} uids and {} gids in /etc/subuid and /etc/subgid (ranges held only in a directory service aren't read)",
            identity.size, seen.0, seen.1
        ));
    }
    Ok(seen)
}

/// The worker's temp directory, judged the way an identity reaches
/// it. Podman creates an `intermediate-mountpoint-<uid>.<n>` under
/// `TMPDIR` (`/tmp` where that's unset or empty, which is what Go's
/// `os.TempDir` does with either) and crun opens it after entering
/// the subordinate namespace, where the worker isn't mapped and
/// `DAC_OVERRIDE` doesn't help with an unmapped inode. The
/// disposable proof measured exactly that: with `TMPDIR` under a
/// mode-700 ancestor every identity variant died in crun with
/// `Permission denied` while keep-id passed, and moving only the
/// worker's `TMPDIR` made all eight pass. That's a shape
/// requirement, so it refuses by name here instead of arriving as
/// a job's failure.
///
/// Other-execute on the whole ancestry is the requirement farmd
/// states, and it's deliberately not a DAC evaluation. The probe
/// doesn't read ACLs and doesn't work out which subordinate ID
/// container root lands on, so a directory an ACL or subordinate
/// ownership would have opened still refuses, with the remedy in
/// the message. The converse holds too: this reads modes on the
/// host and starts no container, so an LSM policy or a FUSE mount
/// without `allow_other` can still refuse a path whose modes look
/// open. Relative paths refuse rather than resolving somewhere,
/// because doctor, admission, and a Podman spawned in the attempt
/// work directory would each resolve one against a different
/// directory, and the worker has to be able to write the
/// mountpoint in the first place.
fn probe_identity_tmpdir(tmpdir: Option<&std::ffi::OsStr>) -> Result<PathBuf, String> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    let remedy = "; unset TMPDIR or point the worker at an absolute directory it can write, \
                  with other-execute on its whole ancestry";
    let refuse = |why: String| format!("identity-tmpdir-ancestry: {why}{remedy}");
    let (named, source) = match tmpdir.filter(|v| !v.is_empty()) {
        Some(v) => {
            let p = PathBuf::from(v);
            let source = format!("TMPDIR {p:?}");
            (p, source)
        }
        None => (
            PathBuf::from("/tmp"),
            "TMPDIR unset or empty, so Podman uses \"/tmp\"".to_string(),
        ),
    };
    if !named.is_absolute() {
        return Err(refuse(format!(
            "{source} is relative, and doctor, admission, and a Podman spawned in the attempt \
             work directory would resolve it against different directories"
        )));
    }
    // Resolved first, so a symlink is judged where it lands: the
    // kernel walks the target's ancestry, not the link's spelling.
    let dir = std::fs::canonicalize(&named)
        .map_err(|e| refuse(format!("{source} can't be resolved: {e}")))?;
    let meta = std::fs::metadata(&dir)
        .map_err(|e| refuse(format!("{source} ({dir:?}) can't be inspected: {e}")))?;
    if !meta.is_dir() {
        return Err(refuse(format!("{source} ({dir:?}) isn't a directory")));
    }
    // Root first, so the refusal names the first directory the
    // kernel would meet rather than a nearer one behind it.
    let mut ancestry: Vec<&Path> = dir.ancestors().collect();
    ancestry.reverse();
    for p in ancestry {
        let meta =
            std::fs::metadata(p).map_err(|e| refuse(format!("{p:?} can't be inspected: {e}")))?;
        if !meta.is_dir() || meta.mode() & 0o001 == 0 {
            return Err(refuse(format!(
                "{p:?} is mode {:04o}, without other-execute, so crun can't reach Podman's \
                 intermediate mountpoint under {source} from inside the subordinate namespace \
                 (the worker isn't mapped there)",
                meta.mode() & 0o7777
            )));
        }
    }
    // Modes say who may pass; `access` says whether this worker can
    // create the mountpoint at all, ACLs and a read-only filesystem
    // included.
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes())
        .map_err(|_| refuse(format!("{source} carries a NUL byte")))?;
    // SAFETY: `c` is a live NUL-terminated path for the whole call.
    if unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) } != 0 {
        return Err(refuse(format!(
            "the worker can't write its intermediate mountpoint under {source} ({dir:?}): {}",
            std::io::Error::last_os_error()
        )));
    }
    Ok(dir)
}

/// The worker's account name, where NSS has one. `getpwuid_r`, never
/// `getpwuid`: admission's snapshot and attempt threads probe at the
/// same time, and glibc's static buffer would hand one of them the
/// other's answer. A lookup that finds nothing, or fails, leaves the
/// numeric entries to speak for themselves, as the old code had it.
fn worker_name(uid: u32) -> Option<String> {
    // NSS entries are usually a few hundred bytes; grow on ERANGE
    // rather than trusting a fixed buffer, with a ceiling so a
    // broken directory service can't size this allocation.
    let mut buf = vec![0u8; 1024];
    loop {
        let mut pw: libc::passwd = unsafe { std::mem::zeroed() };
        let mut result: *mut libc::passwd = std::ptr::null_mut();
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                &mut pw,
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == libc::ERANGE && buf.len() < 1 << 20 {
            buf.resize(buf.len() * 4, 0);
            continue;
        }
        if rc != 0 || result.is_null() || pw.pw_name.is_null() {
            return None;
        }
        return Some(
            unsafe { std::ffi::CStr::from_ptr(pw.pw_name) }
                .to_string_lossy()
                .into_owned(),
        );
    }
}

/// Probe the host for one identity: the subordinate ranges, then
/// the temp directory ancestry crun has to walk. Doctor,
/// admission's cached snapshot, and each attempt share this, so a
/// box that can't cover the mapping refuses by one name rather than
/// leaving Podman to exit as a job failure. Ranges first, since a
/// box without them has no mapping for a temp directory to spoil.
/// The files are bounded, but the NSS lookup in front of them isn't,
/// which is why admission never runs this under its accounting lock.
pub fn probe_identity(identity: &Identity) -> Result<IdentitySeen, String> {
    let uid = unsafe { libc::getuid() };
    let name = worker_name(uid);
    let (uids, gids) = probe_identity_files(
        identity,
        Path::new("/etc/subuid"),
        Path::new("/etc/subgid"),
        name.as_deref(),
        uid,
    )?;
    // The worker's own environment, which is the one Podman
    // inherits: farmd fills no temp directory in for it.
    let tmpdir = probe_identity_tmpdir(std::env::var_os("TMPDIR").as_deref())?;
    Ok(IdentitySeen { uids, gids, tmpdir })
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
    /// Give the container this computer's NVIDIA card ([`graphics_args`]). Only
    /// the farm's own runner sets it; no config can.
    #[serde(skip)]
    pub graphics: bool,
    /// A subordinate mapping and starting user, absent by default.
    /// Skipped when absent, like `devices`, so a default record is
    /// byte-identical and an old farmd retains a new one unparsable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// Named capabilities beside `--cap-drop=ALL`, from the closed
    /// allowlist, default empty. Root identity only.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub capabilities: Vec<String>,
    /// A fresh kernel tmpfs at `/build` per attempt, writable and
    /// capped below the payload memory by a heap-and-init reserve
    /// (default false; see [`build_mount_tmpfs`]). Config carries no
    /// source, options, size, or reserve, and the bytes are gone with
    /// the container, so evidence has to reach `/work` before exit.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub build_mount: bool,
    /// Empty writable tmpfs mounts from the closed allowlist, default
    /// empty. Config carries no source, options, or size; the entry in
    /// code fixes all three. Skipped when empty, like `devices`, so a
    /// default record is byte-identical and an old farmd retains a new
    /// one as unparsable rather than mis-reaping it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub empty_mounts: Vec<String>,
    /// `--read-only=false` for subordinate root setup (default
    /// false). The overlay upper layer is outside the governed disk
    /// declaration, which doctor says in words.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub writable_rootfs: bool,
    /// Syscall policy (#3113): `runtime-default` (settled containers.conf
    /// owns it, no flag emitted) or `unconfined`. Skipped at the default.
    #[serde(
        default = "seccomp_default",
        skip_serializing_if = "seccomp_is_default"
    )]
    pub seccomp: String,
    /// Unmask `/proc/*` so a nested namespace can mount fresh proc.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unmask_proc: bool,
    /// `--security-opt systempaths=unconfined`, so fresh sysfs mounts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub systempaths_unconfined: bool,
    /// Prestart hook delegates Podman's payload cgroup to the job.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delegated_cgroup: bool,
    /// Limits policy (#3172 farmd-controllers-missing): `cgroup`
    /// (declared CPU, memory, and pids a controller enforces, the
    /// default) or `wall-timeout-only` (no cgroup limits at all on a
    /// host that never delegated the controllers, for trusted
    /// submitters on a one-slot worker). Skipped at the default, so a
    /// default record is byte-identical and an old farmd retains a
    /// wall-timeout record as unparsable rather than reaping it under
    /// assumptions it hasn't got.
    #[serde(default = "limits_default", skip_serializing_if = "limits_is_default")]
    pub limits: String,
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
            graphics: false,
            identity: None,
            capabilities: vec![],
            build_mount: false,
            empty_mounts: vec![],
            writable_rootfs: false,
            seccomp: seccomp_default(),
            unmask_proc: false,
            systempaths_unconfined: false,
            delegated_cgroup: false,
            limits: limits_default(),
        }
    }
}

/// What a container needs to reach this computer's NVIDIA card, or why it can't.
/// Under WSL that is one device and Windows' driver folder, read-only; elsewhere
/// NVIDIA's container toolkit must have described the card to Podman.
pub(crate) fn graphics_args(root: &Path) -> Result<Vec<String>, String> {
    let mut args: Vec<String> = ["MEMORY_LIMIT_GB", "MEMORY_FRACTION", "COMPUTE_PERCENT"]
        .iter()
        .map(|v| format!("--env=FARMD_GPU_{v}"))
        .collect();
    if root.join("dev/dxg").exists() {
        args.extend([
            "--device=/dev/dxg".into(),
            "--volume=/usr/lib/wsl:/usr/lib/wsl:ro".into(),
            "--env=LD_LIBRARY_PATH=/usr/lib/wsl/lib".into(),
        ]);
        return Ok(args);
    }
    let described = ["etc/cdi", "var/run/cdi"].iter().any(|d| {
        std::fs::read_dir(root.join(d)).is_ok_and(|files| {
            files.flatten().any(|f| {
                std::fs::read_to_string(f.path()).is_ok_and(|t| t.contains("nvidia.com/gpu"))
            })
        })
    });
    if !described {
        return Err("graphics-not-reachable: no /dev/dxg and no NVIDIA description in /etc/cdi (install nvidia-container-toolkit and run nvidia-ctk cdi generate)".into());
    }
    args.push("--device=nvidia.com/gpu=all".into());
    Ok(args)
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
/// Smallest heap-and-init reserve a `/build` tmpfs keeps back from the
/// payload memory, whatever a third of a small payload would say.
/// Init and the evidence phase don't scale down with the declaration:
/// the governed rerun's bare init beside a 64 MiB heap measured about
/// 10-12 MiB of non-heap payload, and a real wrapper adds its Python
/// probes and shims, tar, and gzip on top of a tree that stays full.
/// 128 MiB is the runtime reserve's order of magnitude, named for the
/// same reason.
pub const BUILD_MOUNT_MIN_RESERVE_BYTES: u64 = 128 * 1024 * 1024;
/// Smallest `/build` a declaration may leave past that reserve. A
/// payload the reserve would swallow refuses by name, on the runtime
/// reserve's terms, rather than planning a build tree nobody could
/// use and an ENOSPC nobody could reach.
pub const BUILD_MOUNT_MIN_TMPFS_BYTES: u64 = 32 * 1024 * 1024;

/// The `/build` tmpfs size a payload may carry, or why the
/// declaration refuses (#3112 farmd-executor-idmap).
///
/// The size is the payload memory minus a heap-and-init reserve of a
/// third of the payload, at least [`BUILD_MOUNT_MIN_RESERVE_BYTES`].
/// Capped at the whole payload, the mount couldn't reach ENOSPC at
/// all: tmpfs pages charge the payload cgroup and processes need
/// memory too, so the governed rerun met the OOM killer with no heap
/// at all and again beside a 64 MiB heap, and init died with the
/// build both times. A third is the balance the measurements point
/// to. Kernel slab for the tree itself rides in the reserve and
/// doesn't come out of the tmpfs size -- about 80 MB beside 87,296
/// files of 4 KiB in a 341 MiB tmpfs, some 22% of the cap, which a
/// quarter-payload reserve would leave almost nothing past -- while
/// half would make every declaration twice its build tree, which the
/// empty mounts can afford and a job's main allocation can't. At a
/// third, that many-small-files slab takes about 15% of the
/// payload and the rest of the reserve is heap, init, and evidence;
/// larger files shrink the slab share and hand that room back.
///
/// There's no inode count beside the size, and that's Podman's
/// answer rather than a choice. A size cap alone doesn't bound slab
/// -- empty files OOM'd a 512 MiB cgroup under a 256 MiB tmpfs with
/// 132 million inodes on offer, where the same leg at one inode per
/// page stopped at a clean ENOSPC -- but Podman 5.8.5 refuses
/// `nr_inodes` as an unknown mount option on `--tmpfs` and on
/// `--mount type=tmpfs` alike, in every spelling, and the disposable
/// governed run is what found it. The reserve is therefore sized for
/// the slab of a tree that fills the size in pages, which is the
/// build-shaped case; a runaway that creates empty files without
/// bound spends slab until the cgroup stops it, and no farmd flag
/// reaches the kernel option that would name that earlier.
///
/// This is a contract, not a guarantee against any heap. A leg whose
/// non-`/build` unreclaimable memory -- heap, init, slab, and the
/// bytes in `/tmp`, `/test`, and the other tmpfs mounts, all charged
/// to the same cgroup -- stays inside the reserve meets ENOSPC on a
/// full tree with its evidence phase still able to run. A heap that
/// outgrows the reserve can still meet the OOM killer first, which
/// is why a wrapper's `oom_score_adj` volunteering stays worthwhile
/// rather than becoming dead code.
pub(crate) fn build_mount_tmpfs(payload: u64) -> Result<u64, String> {
    let reserve = payload.div_ceil(3).max(BUILD_MOUNT_MIN_RESERVE_BYTES);
    let size = payload.saturating_sub(reserve);
    if size < BUILD_MOUNT_MIN_TMPFS_BYTES {
        return Err(format!(
            "build-mount-memory-under-reserve: payload memory {payload} bytes leaves {size} bytes of /build past the {reserve}-byte heap-and-init reserve (a third of the payload, at least {BUILD_MOUNT_MIN_RESERVE_BYTES}), under the {BUILD_MOUNT_MIN_TMPFS_BYTES}-byte minimum; raise memory_bytes (a governed payload is the declaration minus the {CONTAINER_RUNTIME_RESERVE_BYTES}-byte runtime reserve)"
        ));
    }
    Ok(size)
}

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

/// Who sent the job, in the environment of the container runtime program.
const SUBMITTER_ENV: &str = "FARMD_JOB_SUBMITTER";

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
pub(crate) const PIN_TEXT: &str = "[engine]\nremote=false\nenv=[{append=false}]\n[network]\npasta_options=[{append=false}]\n[containers]\ndevices=[{append=false}]\nvolumes=[{append=false}]\nmounts=[{append=false}]\nprivileged=false\nenv=[\"PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\", {append=false}]\nenv_host=false\nannotations=[{append=false}]\ncgroup_conf=[{append=false}]\n";
fn pin_text(hooks: Option<&Path>) -> Result<String, String> {
    let Some(dir) = hooks else {
        return Ok(PIN_TEXT.into());
    };
    let d = dir
        .to_str()
        .filter(|d| !d.chars().any(|c| c.is_control() || c == '"' || c == '\\'))
        .ok_or("runtime-endpoint-pin: hooks path isn't TOML-safe")?;
    Ok(PIN_TEXT.replacen(
        "[engine]\n",
        &format!("[engine]\nhooks_dir=[\"{d}\", {{append=false}}]\n"),
        1,
    ))
}
fn podman_pin_hooks(hooks: Option<&Path>) -> Result<std::fs::File, String> {
    if let Some(dir) = hooks {
        // Per-attempt pin: same sealed text plus this attempt's hooks.
        let fd = unsafe {
            libc::memfd_create(
                c"farmd-containers.conf".as_ptr(),
                libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
            )
        };
        if fd < 0 {
            return Err(format!(
                "runtime-endpoint-pin: {}",
                std::io::Error::last_os_error()
            ));
        }
        let mut f = unsafe { std::fs::File::from_raw_fd(fd) };
        f.write_all(pin_text(Some(dir))?.as_bytes())
            .map_err(|e| e.to_string())?;
        let seals =
            libc::F_SEAL_SEAL | libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
        if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
            return Err("runtime-endpoint-pin: seal".into());
        }
        return Ok(f);
    }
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
        // The list keys are the same rule for the grant itself
        // (#3066 farmd-device-profiles, #3112 farmd-executor-idmap):
        // settled config naming default devices, volumes, mounts,
        // annotations (which can carry keep-original-groups), cgroup
        // writes, pasta options, or container environment would hand
        // a profile exactly what farmd never declared, and none of
        // them has a CLI flag that clears a list. They aren't spelled
        // empty, either. Checked against Podman 5.8.5 by reading
        // `run --help` defaults under a planted config: a settled
        // list carrying `{append=true}` keeps its entries through a
        // later `[]`, because appending nothing changes nothing,
        // while `[{append=false}]` goes back to overriding and really
        // does clear it. Container `env` keeps the one entry Podman's
        // own default carries, its PATH, so clearing a planted
        // variable doesn't also take the path an image without one
        // was getting.
        //
        // The scalar keys beside them do have flags, and the flag is
        // where each belongs: private namespaces, cgroups,
        // privileged, the host environment, and the read-only root
        // ride on farmd's argv (see `podman_isolation_args`), which a
        // Podman service also receives, where this pin can't reach.
        // `default_capabilities` is deliberately absent. Podman's
        // shipped containers.conf says an empty list means the engine
        // defaults get added, so a pin line for it would claim work
        // `--cap-drop=ALL` is the one doing. Seccomp stays the settled
        // runtime default in this pin, said as such: no override value here is
        // proven to mean the builtin.
        f.write_all(PIN_TEXT.as_bytes()).map_err(bad)?;
        let seals =
            libc::F_SEAL_SEAL | libc::F_SEAL_WRITE | libc::F_SEAL_SHRINK | libc::F_SEAL_GROW;
        if unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) } < 0 {
            return Err(bad(std::io::Error::last_os_error()));
        }
        Ok(f)
    }) {
        Ok(f) => f.try_clone().map_err(bad),
        Err(e) => Err(e.clone()),
    }
}

impl Executor {
    /// Runtime binary name or path.
    pub fn binary(&self) -> String {
        self.binary.clone().unwrap_or_else(|| self.kind.clone())
    }
    /// This executor's identity grant, for the shared shape check.
    pub fn identity_grant(&self) -> IdentityGrant<'_> {
        IdentityGrant {
            identity: self.identity.as_ref(),
            capabilities: &self.capabilities,
            writable_rootfs: self.writable_rootfs,
            devices: &self.devices,
        }
    }
    /// Whether this profile named no cgroup limits at all.
    pub fn wall_timeout_only(&self) -> bool {
        self.limits == LIMITS_WALL_TIMEOUT_ONLY
    }
    /// This executor's limits refusal in one shape, so config load,
    /// admission, plan, doctor, and reaping can't each assemble the
    /// widening family differently. The manifest has no executor and
    /// calls [`limits_shape_error`] with its own fields.
    pub fn limits_refusal(
        &self,
        network: &str,
        governed: bool,
        container_host: bool,
    ) -> Option<String> {
        limits_shape_error(
            &self.limits,
            &self.devices,
            self.seccomp == "unconfined"
                || self.unmask_proc
                || self.systempaths_unconfined
                || self.identity.is_some()
                || self.delegated_cgroup,
            &self.kind,
            network,
            governed,
            container_host,
        )
    }
    /// One attempt reason with this policy named in front of it. The
    /// reason is the receipt a submitter and a coordinator actually
    /// read, so a wall-timeout-only attempt says so first, where the
    /// report's own truncation can't take it off the end, and an
    /// ordinary attempt's reason doesn't move at all. A typed attempt
    /// field would say it more neatly and break the wire for every
    /// mixed pair; the advertisement carries the typed half, where an
    /// old server refuses the claim before granting anything.
    pub fn named_reason(&self, timeout_secs: u64, reason: &str) -> String {
        if self.wall_timeout_only() {
            format!(
                "limits=wall-timeout-only (no cgroup CPU, memory, or pids limits; the {timeout_secs}s wall timeout is the bound, and the declarations decided admission only): {reason}"
            )
        } else {
            reason.to_string()
        }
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
        if let Err(e) = validate_identity(self.identity.as_ref(), &self.capabilities) {
            return bad(e);
        }
        if self.writable_rootfs && self.identity.is_none() {
            return bad(
                "writable-rootfs-without-identity: a writable root filesystem is for subordinate root setup, not a general loosening"
                    .into(),
            );
        }
        if let Some(e) = build_mount_shape_error(self.build_mount, &self.kind) {
            return bad(e);
        }
        if let Some(e) = empty_mount_shape_error(&self.empty_mounts, &self.kind) {
            return bad(e);
        }
        if let Some(e) = seccomp_shape_error(
            &self.seccomp,
            &self.devices,
            &self.kind,
            "none",
            false,
            false,
        ) {
            return bad(e);
        }
        if let Some(e) = unmask_shape_error(
            self.unmask_proc,
            &self.devices,
            &self.kind,
            "none",
            false,
            false,
        ) {
            return bad(e);
        }
        if let Some(e) = systempaths_shape_error(
            self.systempaths_unconfined,
            self.identity.is_some(),
            &self.devices,
            &self.kind,
            "none",
            false,
            false,
        ) {
            return bad(e);
        }
        if let Some(e) = delegated_cgroup_shape_error(
            self.delegated_cgroup,
            self.identity.is_some(),
            &self.devices,
            &self.kind,
            "none",
            true,
            false,
            &self.seccomp,
            self.systempaths_unconfined,
        ) {
            return bad(e);
        }
        // The policy and the kind here; the network, the governor,
        // the slot count, and the submitters are the config's.
        if let Some(e) = self.limits_refusal("none", false, false) {
            return bad(e);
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
        self.pin_command_hooks(c, None)
    }
    fn pin_command_hooks(&self, c: &mut Command, hooks: Option<&Path>) -> Result<(), String> {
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
                // (a mount farmd never declared) or a remote
                // service behind the profile's back, and an inherited
                // connections file names services farmd never chose;
                // the operator's settled config files still apply,
                // under farmd's own override pin (see `podman_pin_hooks`).
                let f = podman_pin_hooks(hooks)?;
                let fd = f.as_raw_fd();
                c.env_remove("CONTAINERS_CONF")
                    .env_remove("PODMAN_CONNECTIONS_CONF")
                    .env_remove("CONTAINER_CONNECTION")
                    .env("CONTAINERS_CONF_OVERRIDE", format!("/proc/self/fd/{fd}"));
                unsafe {
                    c.pre_exec(move || {
                        // The closure owns the pin, so a per-attempt
                        // memfd closes with the command that spawned
                        // rather than leaking one descriptor per
                        // delegated attempt in a long-lived worker.
                        let _owned = &f;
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
        self.call_within(args, RUNTIME_CALL_BOUND)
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

/// What one `image inspect` observed. Only the executor builds it:
/// custody (the store names the configured reference, by Digest or
/// RepoDigests) is judged here, while `digest` carries the observed
/// Digest even where it differs from the configuration.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ImageInspection {
    /// Configured digest-pinned reference.
    pub configured: String,
    /// Observed Digest, 64 hex without prefix, where the runtime
    /// proved one; Docker may not, and then this stays absent.
    pub digest: Option<String>,
    /// Resolved platform, `linux/<normalised arch>`.
    pub platform: String,
    /// Normalised architecture.
    pub arch: String,
    /// Reported size, bytes.
    pub size: u64,
}
/// One preflight snapshot: runtime facts beside the image judged
/// against them, from one info and one inspect call.
#[derive(Debug)]
pub(crate) struct Preflight {
    /// Runtime facts.
    pub info: RuntimeInfo,
    /// Inspected image.
    pub image: ImageInspection,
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
        let missing = self.missing_controllers(kind, cpuset);
        (!missing.is_empty()).then(|| {
            format!(
                "runtime-controllers-missing: podman cgroup controllers {:?} lack {missing:?}",
                self.cgroup_controllers
            )
        })
    }
    /// The controllers a cgroup-limited profile wants and this
    /// runtime doesn't carry. Docker info lists none, so it answers
    /// empty here and doctor says unreported rather than assumed.
    fn missing_controllers(&self, kind: &str, cpuset: bool) -> Vec<&'static str> {
        if kind != "podman" {
            return vec![];
        }
        let want: &[&'static str] = if cpuset {
            &["cpuset", "cpu", "memory", "pids"]
        } else {
            &["cpu", "memory", "pids"]
        };
        want.iter()
            .copied()
            .filter(|c| !self.cgroup_controllers.iter().any(|x| x == c))
            .collect()
    }
    /// Why this profile's limits policy can't run on this runtime,
    /// if so, beside the controllers it lacks. A wall-timeout-only
    /// profile needs the finding itself: the policy exists for a box
    /// that can't enforce a declaration, so a box that can refuses
    /// it by name instead of leaving a stale opt-in uncapped for
    /// years after an administrator fixed the delegation. Cgroup v1
    /// refuses either way, since `--cgroups=disabled` hasn't been
    /// probed there and the reported box is v2.
    fn policy_error(
        &self,
        kind: &str,
        cpuset: bool,
        wall_timeout_only: bool,
    ) -> (Option<String>, Vec<&'static str>) {
        let missing = self.missing_controllers(kind, cpuset);
        if !matches!(self.cgroup_version.as_str(), "v2" | "2") {
            return (self.limits_error(kind, cpuset), missing);
        }
        if wall_timeout_only && missing.is_empty() {
            return (
                Some(format!(
                    "limits-wall-timeout-unneeded: podman cgroup controllers {:?} can enforce the declared CPU, memory, and pids, so this profile's \"limits\": \"wall-timeout-only\" would only give those bounds up; remove it (or set \"cgroup\") and let the declaration bind",
                    self.cgroup_controllers
                )),
                missing,
            );
        }
        if wall_timeout_only {
            return (None, missing);
        }
        (self.limits_error(kind, cpuset), missing)
    }
}

/// Whether an error is one `Executor::probe_image` itself could
/// have returned, which is what makes it a fact an image cache may
/// hold. A dead runtime belongs here beside a cold digest: the
/// probe runs `info` and `image inspect` through the same bounded
/// CLI calls preflight does, so it meets a missing binary, a
/// refused remote endpoint, a failed endpoint pin, an unavailable
/// runtime, and a timeout in exactly these words. What preflight
/// judges past the probe doesn't. Rootless state, controllers,
/// cgroup version, and split cgroups aren't questions the probe
/// asks, some of them turn on the profile or the job rather than
/// the store, and the next probe round would overwrite any of them
/// with a warm verdict about the digest alone.
pub(crate) fn image_probe_error(error: &str) -> bool {
    let code = error.split_once(':').map_or(error, |(code, _)| code);
    code.starts_with("image-")
        || matches!(
            code,
            "runtime-absent"
                | "runtime-unavailable"
                | "runtime-timeout"
                | "runtime-remote-refused"
                | "runtime-endpoint-pin"
        )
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
        self.info_within(RUNTIME_CALL_BOUND)
    }
    fn info_within(&self, bound: Duration) -> Result<RuntimeInfo, String> {
        let args: Vec<String> = match self.kind.as_str() {
            "podman" => ["info", "--format", "json"].map(String::from).into(),
            "docker" => ["info", "--format", "{{json .}}"].map(String::from).into(),
            _ => return Err(format!("{} has no info call here", self.kind)),
        };
        let (ok, out) = self.call_within(&args, bound)?;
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
    pub(crate) fn image_inspection(&self, info: &RuntimeInfo) -> Result<ImageInspection, String> {
        self.image_inspection_within(info, RUNTIME_CALL_BOUND)
    }
    fn image_inspection_within(
        &self,
        info: &RuntimeInfo,
        bound: Duration,
    ) -> Result<ImageInspection, String> {
        let image = self.image.clone().unwrap_or_default();
        let (ok, out) =
            self.call_within(&["image".into(), "inspect".into(), image.clone()], bound)?;
        if !ok {
            return Err(format!(
                "image-absent: {image} is not in the {} store and farmd never pulls: {}",
                self.kind,
                truncate_str(&clean_text(out.trim()), 300)
            ));
        }
        let v: serde_json::Value = serde_json::from_str(&out).unwrap_or_default();
        let records = v.as_array().map_or(0, Vec::len);
        if records != 1 {
            return Err(format!(
                "image-inspect-records: inspect answered {records} records for one reference, want one"
            ));
        }
        let d = &v[0];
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
        // An image VOLUME is a writable, persistent mount the
        // read-only root does not bound, attempt retention cannot
        // see, and no profile named — `/build` and an empty mount are
        // the profile's to name, with their shapes fixed in code.
        // Refusing it here works for both runtimes.
        if d["Config"]["Volumes"]
            .as_object()
            .is_some_and(|v| !v.is_empty())
        {
            return Err(format!(
                "image-volumes: {image} declares volumes {:?}; an attempt gets only the mounts farmd names",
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
        // Docker is unproven live and no recorded record proves its
        // Digest arm, so ordinary Docker jobs keep running on the
        // custody check (record-count hardening aside); the manifest producer refuses Docker
        // rather than fingerprinting that fallback. Podman must carry
        // a well-shaped observed Digest.
        let observed = match d["Digest"].as_str().and_then(|x| x.strip_prefix("sha256:")) {
            Some(x)
                if x.len() == 64
                    && x.bytes()
                        .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) =>
            {
                Some(x.to_string())
            }
            _ if self.kind == "docker" => None,
            _ => {
                return Err(
                    "image-digest-absent: inspect record carries no well-shaped sha256 Digest"
                        .into(),
                )
            }
        };
        Ok(ImageInspection {
            configured: image,
            digest: observed,
            platform: format!("linux/{arch}"),
            arch,
            size: d["Size"].as_u64().unwrap_or(0),
        })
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
    /// Whether this executor's image is a readiness question at
    /// all: Podman and Docker pin one; host work has none, and
    /// `oci-runner` refuses every job in preflight by its own name.
    pub(crate) fn probes_image(&self) -> bool {
        matches!(self.kind.as_str(), "podman" | "docker") && self.image.is_some()
    }
    /// What one image probe actually judged, hashed so a readiness
    /// record on disk can't vouch for a different runtime, store,
    /// or digest after a config edit, and doesn't carry local paths
    /// into anything that republishes it. Profiles that share this
    /// key share one probe.
    pub(crate) fn image_probe_key(&self) -> Option<String> {
        self.probes_image().then(|| {
            sha256_hex(
                format!(
                    "farmd-image-probe/v1\0{}\0{}\0{}\0{}",
                    self.kind,
                    self.binary(),
                    self.storage_root
                        .as_deref()
                        .map_or(String::new(), |r| r.to_string_lossy().into_owned()),
                    self.image.as_deref().unwrap_or_default()
                )
                .as_bytes(),
            )
        })
    }
    /// Probe only the pinned image, for readiness off the job path,
    /// giving `info` and `image inspect` `per_call` each. The calls
    /// don't share a deadline in either direction: a shared double
    /// bound would pass an `info` that took nearly all of it beside
    /// a quick inspect, advertising warm a store whose preflight
    /// then times `info` out on the job, while a shared single
    /// bound would call a busy host cold where each call needs most
    /// of its own bound and every job would have run. Rootless
    /// state, controllers, and split cgroups deliberately stay in
    /// `preflight`: this answers whether the exact digest is in the
    /// store this profile will use, in preflight's own words, and a
    /// job still meets the full fresh preflight before it runs.
    pub(crate) fn probe_image_within(&self, per_call: Duration) -> Result<ImageInspection, String> {
        let info = self.info_within(per_call)?;
        self.image_inspection_within(&info, per_call)
    }
    /// The production image probe: exactly the bound preflight
    /// gives each of these calls, read from the same constant, so a
    /// warm verdict means both calls answered inside the time a job
    /// would give them. A wedged store can therefore cost the bound
    /// twice over a round, which the background thread exists to
    /// absorb.
    pub(crate) fn probe_image(&self) -> Result<ImageInspection, String> {
        self.probe_image_within(RUNTIME_CALL_BOUND)
    }
    /// Preflight one container attempt: present, rootless, pinned image
    /// present for this architecture, the `cpuset` controller too
    /// where the profile opted in, and `--cgroups=split` where
    /// governed. A wall-timeout-only profile inverts the controllers
    /// half, and only that half: it needs a controller missing, while
    /// rootless, v2, and the pinned image still refuse by name.
    /// Failure is could-not-run by name,
    /// never a pull, a tag, or a host fallback.
    pub(crate) fn preflight(&self, cpuset: bool, governed: bool) -> Result<Preflight, String> {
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
        if self.wall_timeout_only() && cpuset {
            return Err(
                "cpuset-unenforceable: a wall-timeout-only profile has no cgroup to pin".into(),
            );
        }
        if let (Some(e), _) = info.policy_error(&self.kind, cpuset, self.wall_timeout_only()) {
            return Err(e);
        }
        if governed {
            if let Some(e) = self.split_error() {
                return Err(e);
            }
        }
        let image = self.image_inspection(&info)?;
        Ok(Preflight { info, image })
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
                            Some(_) => match self.image_inspection(&info) {
                                Ok(t) => {
                                    lines.push(format!("  image {} present ({} bytes, {})", t.configured, t.size, t.arch));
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
                        // controllers, said rather than assumed. A
                        // missing controller names the administrator's
                        // repair beside the finding, because "jobs
                        // refuse" on its own left an operator with a
                        // healthy image, a rootless runtime, and no
                        // next step (#3172).
                        let (policy, missing) =
                            info.policy_error(&self.kind, cpuset, self.wall_timeout_only());
                        let policy = if self.wall_timeout_only() && cpuset {
                            Some("cpuset-unenforceable: a wall-timeout-only profile has no cgroup to pin".to_string())
                        } else {
                            policy
                        };
                        match &policy {
                            Some(e) => {
                                lines.push(format!("  {e}: jobs refuse"));
                                if !missing.is_empty() && e.starts_with("runtime-controllers-missing") {
                                    lines.push(format!("  {}", delegation_remedy(&missing)));
                                }
                            }
                            None if self.wall_timeout_only() => lines.push(format!(
                                "  limits wall-timeout-only: podman cgroup controllers {:?} lack {missing:?}, so this profile runs with --cgroups=disabled and no cgroup CPU, memory, or pids limits -- a runaway can take the whole box's CPU and memory, fork without a pids bound, and meet the host OOM killer or a wedged stop instead of a declaration, which is why config wants named trusted submitters, one slot, and network none. What still binds is the job's wall timeout, which the worker enforces by stopping the recorded container (stop, kill, the CLI's own group, removal proved by inspect, the slot held where that can't be proven), beside the read-only root, cap-drop ALL, no network, the two binds, and tmpfs size caps that don't need a controller; declared CPU and memory decide admission, the advisory thread-cap env, and tmpfs sizes only, nproc reports the host, there's no disk quota and no peaks, and the advertisement and every attempt reason name the policy. {}; doctor starts no container, so a disposable job on this box is still the proof",
                                info.cgroup_controllers,
                                delegation_remedy(&missing)
                            )),
                            None => lines.push(format!(
                                "  capabilities: {}, {} root, cap-drop ALL{}{}, CPU quota{}+thread-cap env/memory (no swap)/pids limits{}; {}, farmd never pulls or prunes",
                                network_capability(network),
                                if self.writable_rootfs {
                                    "writable"
                                } else {
                                    "read-only"
                                },
                                if self.capabilities.is_empty() {
                                    String::new()
                                } else {
                                    let mut c = self.capabilities.clone();
                                    c.sort();
                                    format!(" plus {}", c.join(","))
                                },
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
                        healthy = info.rootless && image_ok && policy.is_none();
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
                    "  governed podman (network none): --cgroups=split named by run --help, runtime+payload+storage in the job cgroup, payload memory is the declaration minus a {CONTAINER_RUNTIME_RESERVE_BYTES}-byte runtime reserve, read-only in-box cgroup except under the trusted delegated grant, whose hook fresh-mounts cgroup2 over /sys/fs/cgroup, setup/checkout outside caps, /work FUSE allow_other (needs user_allow_other in /etc/fuse.conf; state root stays 700)"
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
        if let Some(e) = build_mount_shape_error(self.build_mount, &self.kind) {
            lines.push(format!("  {e}: jobs refuse"));
            healthy = false;
        } else if self.build_mount {
            // The formula in words, because doctor has no job and so
            // no payload to size: whether a given declaration leaves
            // a usable tree past the reserve is admission's and
            // plan's named refusal, not a health finding here.
            lines.push(format!(
                "  /build is a fresh kernel tmpfs per attempt (rw,nosuid,nodev,mode=1777, no noexec, capped at the payload memory minus a heap-and-init reserve of a third of the payload, at least {BUILD_MOUNT_MIN_RESERVE_BYTES} bytes), so a full tree is a clean ENOSPC where the rest of the payload stays in the reserve rather than an OOM that takes init too; podman won't carry an inode count, so a runaway of empty files still spends slab until the cgroup stops it, or the host does where the profile named wall-timeout-only; a payload leaving under {BUILD_MOUNT_MIN_TMPFS_BYTES} bytes of build refuses as build-mount-memory-under-reserve, the bytes spend declared memory where a cgroup enforces it and host memory up to the tmpfs cap where none does, not declared disk, and they're gone with the container, so evidence has to reach /work before exit; doctor starts no container"
            ));
        }
        // What the profile names, not what a container saw: doctor
        // starts none, so an empty, executable /test inside one stays
        // the recorded acceptance probe and the job's own assertion.
        if let Some(e) = empty_mount_shape_error(&self.empty_mounts, &self.kind) {
            lines.push(format!("  {e}: jobs refuse"));
            healthy = false;
        } else if !self.empty_mounts.is_empty() {
            let mut mounts = self.empty_mounts.clone();
            mounts.sort();
            lines.push(format!(
                "  empty mounts {}: a fresh writable tmpfs per attempt (rw,nosuid,nodev,mode=1777, no noexec, capped at half the payload memory), spending declared memory, not declared disk; doctor starts no container",
                mounts.join(",")
            ));
        }
        match seccomp_shape_error(&self.seccomp, &self.devices, &self.kind, network, governed, container_host) {
            Some(e) => { lines.push(format!("  {e}: jobs refuse")); healthy = false; }
            None if self.seccomp == "unconfined" => lines.push("  seccomp unconfined: farmd names --security-opt seccomp=unconfined, trusted submitters at network none only; doctor starts no container".into()),
            None if self.kind == "podman" => lines.push("  seccomp runtime-default: settled containers.conf owns the filter, and farmd emits no seccomp flag".into()),
            None => {}
        }
        match unmask_shape_error(self.unmask_proc, &self.devices, &self.kind, network, governed, container_host) {
            Some(e) => { lines.push(format!("  {e}: jobs refuse")); healthy = false; }
            None if self.unmask_proc => lines.push("  /proc unmasked: --security-opt unmask=/proc/*, so a nested namespace can mount fresh proc; doctor starts no container".into()),
            None => {}
        }
        match systempaths_shape_error(self.systempaths_unconfined, self.identity.is_some(), &self.devices, &self.kind, network, governed, container_host) {
            Some(e) => { lines.push(format!("  {e}: jobs refuse")); healthy = false; }
            None if self.systempaths_unconfined => lines.push("  system paths unconfined: --security-opt systempaths=unconfined; an identity refuses beside it, but masked proc paths such as /proc/keys become readable and artifacts carry them back; doctor starts no container".into()),
            None => {}
        }
        match delegated_cgroup_shape_error(self.delegated_cgroup, self.identity.is_some(), &self.devices, &self.kind, network, governed, container_host, &self.seccomp, self.systempaths_unconfined) {
            Some(e) => { lines.push(format!("  {e}: jobs refuse")); healthy = false; }
            None if self.delegated_cgroup => lines.push("  delegated cgroup: a prestart hook delegates Podman's payload before job code, only where it sits strictly inside this attempt's leaf, beside unconfined seccomp and system paths; trusted code can raise the payload caps to the job root declaration, and doctor starts no container".into()),
            None => {}
        }
        // The shape beside the runtime finding above: a service or a
        // widening grant refuses this policy whatever the controllers
        // said, and doctor is where an operator would look for it.
        if let Some(e) = self.limits_refusal(network, governed, container_host) {
            lines.push(format!("  {e}: jobs refuse"));
            healthy = false;
        }
        // The host probe admission and each attempt share, ranges and
        // temp directory ancestry alike: doctor starts no container,
        // so the mapping inside one is the recorded acceptance probe
        // and the job's own assertion. The caveats beside it are that
        // probe's answers, not fresh observations, and doctor is
        // where an operator enabling the shape would look for them.
        match identity_shape_error(
            &self.identity_grant(),
            &self.kind,
            network,
            governed,
            container_host,
        ) {
            Some(e) => {
                lines.push(format!("  {e}: jobs refuse"));
                healthy = false;
            }
            None => {
                if let Some(i) = &self.identity {
                    match probe_identity(i) {
                        Ok(s) => {
                            lines.push(format!(
                                "  identity subordinate 0:1:{} starting {}:{} (the worker isn't mapped; {} subordinate uids and {} gids read; TMPDIR {:?} and its whole ancestry carry other-execute){}; in-container mapping is the recorded acceptance probe and the job's own assertion, doctor starts no container",
                                i.size,
                                i.uid,
                                i.gid,
                                s.uids,
                                s.gids,
                                s.tmpdir,
                                if self.writable_rootfs {
                                    "; the writable root filesystem's overlay is outside the governed disk declaration"
                                } else {
                                    ""
                                }
                            ));
                            lines.push(format!(
                                "  identity caveats: governed /work is FUSE-served ext4 (fakeroot,allow_other), and the recorded proof found it records ownership, modes, and ACL entries without enforcing permissions or inheriting default ACLs and setgid groups, so /work permissions aren't a boundary{}; {}",
                                if self.build_mount {
                                    ", while /build is kernel tmpfs, where the kernel does enforce them"
                                } else {
                                    ""
                                },
                                if self.capabilities.is_empty() {
                                    "no capabilities are granted, so the bounding set starts empty"
                                } else {
                                    "a process dropped from root keeps the granted capabilities in its bounding set, because SETPCAP isn't granted and setpriv --bounding-set=-all changes nothing; the proof saw empty effective and permitted sets under NoNewPrivs, and that's the contract"
                                }
                            ));
                        }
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
    /// The cgroup the running container works in, as the runtime tells it.
    #[cfg(target_os = "linux")]
    pub(crate) fn cgroup(&self) -> Option<PathBuf> {
        let (ok, out) = self
            .ex
            .call(&[
                "container".into(),
                "inspect".into(),
                "--format".into(),
                "{{.State.CgroupPath}}".into(),
                self.id()?,
            ])
            .ok()?;
        let path = out.trim();
        (ok && path.len() > 1 && path.starts_with('/') && !path.contains(".."))
            .then(|| Path::new("/sys/fs/cgroup").join(&path[1..]))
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
    /// Whether the kernel ended a process of this container for its memory
    /// limit, as the runtime recorded it. Ask before the removal.
    pub(crate) fn killed_for_memory(&self) -> bool {
        let Some(id) = self.target() else {
            return false;
        };
        let format = "{{.State.OOMKilled}}".to_string();
        self.ex
            .call(&[
                "container".into(),
                "inspect".into(),
                "--format".into(),
                format,
                id,
            ])
            .is_ok_and(|(ok, out)| ok && out.trim() == "true")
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
/// unaccounted. Returns the names (`JOB-gN`) of the attempts it ended.
pub fn reap_recorded(state_dir: &Path) -> Result<Vec<String>, String> {
    let entries = match std::fs::read_dir(state_dir.join("attempts")) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(format!("container-custody-unproven: attempts: {e}")),
    };
    let (mut bad, mut ended) = (vec![], vec![]);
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
                && validate_identity(r.executor.identity.as_ref(), &r.executor.capabilities).is_ok()
                && (r.executor.identity.is_none() || r.executor.kind == "podman")
                && (!r.executor.writable_rootfs || r.executor.identity.is_some())
                // A record farmd couldn't have written isn't one it
                // reaps on trust: /build is Podman-only, an empty
                // mount is allowlisted and Podman-only, and an
                // identity never rides beside a device.
                && build_mount_shape_error(r.executor.build_mount, &r.executor.kind).is_none()
                && empty_mount_shape_error(&r.executor.empty_mounts, &r.executor.kind).is_none()
                && (r.executor.identity.is_none() || r.executor.devices.is_empty())
                && seccomp_shape_error(&r.executor.seccomp, &r.executor.devices, &r.executor.kind, "none", false, false).is_none()
                && unmask_shape_error(r.executor.unmask_proc, &r.executor.devices, &r.executor.kind, "none", false, false).is_none()
                && systempaths_shape_error(r.executor.systempaths_unconfined, r.executor.identity.is_some(), &r.executor.devices, &r.executor.kind, "none", false, false).is_none()
                && delegated_cgroup_shape_error(r.executor.delegated_cgroup, r.executor.identity.is_some(), &r.executor.devices, &r.executor.kind, "none", true, false, &r.executor.seccomp, r.executor.systempaths_unconfined).is_none()
                // A recorded name is governed-only, so it also says
                // a wall-timeout-only record carrying one isn't a
                // shape farmd wrote.
                && r.executor.limits_refusal("none", r.name.is_some(), false).is_none()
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
        if custody.proven {
            ended.push(e.file_name().to_string_lossy().into_owned());
        } else {
            bad.push(format!("{}: {}", dir.display(), custody.text));
        }
    }
    if bad.is_empty() {
        Ok(ended)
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

/// Podman arguments that name a job's namespaces, limits, and
/// environment rather than leaving them to settled containers.conf.
/// Seccomp isn't named here: it stays the operator's settled
/// runtime default unless the profile itself names `unconfined`,
/// which `plan` spells beside `no-new-privileges` (#3113). Every Podman job
/// gets them, not just a subordinate identity: a planted host PID
/// namespace was never an identity-only hole, and root with
/// capabilities is only where it stopped being theoretical (#3112
/// farmd-executor-idmap). `SANDBOX_VERSION` 3 was the bump that paid
/// for the argv moving once.
///
/// `--http-proxy=false` unconditionally: Podman defaults it true, so
/// without this an ambient proxy environment — credential-bearing
/// URL and `NO_PROXY` names included — is copied into even a
/// networkless container, and farmd runs no proxy of its own.
/// (Docker has no such run flag; a daemon-level proxy is the
/// operator's, said in the guide.) The namespaces are private by
/// name, because settled `pidns`, `ipcns`, `utsns`, and `cgroupns`
/// could each hand a job the host's instead; IPC private is a shade
/// tighter than Podman's shareable default, since no farmd container
/// has a neighbour to share with, and preflight already wants cgroup
/// v2, where a private cgroup namespace is the ordinary shape.
/// `--cgroups` is named in every shape for the same reason: split
/// inside the governed leaf, enabled on an ordinary profile, where a
/// settled `disabled` would leave the declared limits with nothing
/// to enforce them, and disabled only where the operator named
/// wall-timeout-only in config (#3172), never where settled config
/// said so. `--env-host=false` rides only on a local call,
/// because the remote client hasn't got the flag at all — checked
/// against Podman 5.8.5, which answers "unknown flag" — and the
/// shapes that matter here, identity, devices, egress, and governed,
/// already refuse a service. A plain profile under one still trusts
/// that service's own settled lists, which no client pin can reach;
/// these flags at least arrive.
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
fn podman_isolation_args(
    kind: &str,
    network: &str,
    governed: bool,
    container_host: bool,
    wall_timeout_only: bool,
) -> Vec<String> {
    if kind != "podman" {
        return vec![];
    }
    let mut args = vec!["--http-proxy=false".to_string()];
    if !container_host {
        args.push("--env-host=false".into());
    }
    // Wall-timeout-only is the one shape that names `disabled`, and
    // it drops `--cgroupns` with it because Podman refuses the pair
    // outright: disabled creates no cgroup, so there's no namespace
    // over one to make private, and the job sees the cgroup shape
    // the runtime settles for a container it isn't accounting. That
    // loss is part of the named policy, beside the limits
    // themselves, and it's why the policy wants trusted code. Every
    // other namespace stays private by name.
    args.extend(
        [
            "--privileged=false",
            "--pid=private",
            "--ipc=private",
            "--uts=private",
        ]
        .map(String::from),
    );
    if !wall_timeout_only {
        args.push("--cgroupns=private".into());
    }
    args.push(
        if wall_timeout_only {
            "--cgroups=disabled"
        } else if governed {
            "--cgroups=split"
        } else {
            "--cgroups=enabled"
        }
        .into(),
    );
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

/// One container plan's inputs and what the check phase derived
/// from them, carried across the phase boundary so neither later
/// phase re-judges a shape or re-derives a figure the first one
/// settled.
struct ContainerPlan<'a> {
    ex: &'a Executor,
    argv: &'a [String],
    job: &'a Job,
    attempt: &'a Path,
    work: &'a Path,
    checkout: &'a Path,
    network: &'a str,
    cpus: Option<&'a [u32]>,
    governed: Option<&'a GovernedJob>,
    container_host: bool,
    memory: u64,
    build_tmpfs: Option<u64>,
    network_arg: String,
    cas_mounts: &'a [(PathBuf, String)],
    cache_mounts: &'a [(PathBuf, String, bool)],
}

/// What remains of one plan after a phase: a host plan is already
/// whole when the check builds it, so it rides through the later
/// phases untouched, and a container carries its checked inputs.
enum PlanWork<'a> {
    Host(Box<Plan>),
    Container(Box<ContainerPlan<'a>>),
}

/// A plan whose shapes and declarations the check phase judged.
/// Only [`plan_check`] builds one, which is what stops a caller
/// reaching preflight or custody around a check it skipped.
pub(crate) struct CheckedPlan<'a>(PlanWork<'a>);

/// A checked plan whose image and runtime the full fresh preflight
/// judged, where it has either. Only [`plan_preflight`] builds one,
/// and [`plan_with`] takes nothing else, so the unbounded finish —
/// device and identity probes, custody, hooks — can't run in front
/// of the bounded verdict it's supposed to follow.
pub(crate) struct PreflightedPlan<'a>(PlanWork<'a>);

fn expand_argv(argv: &[String], job: &Job, w: &str, c: &str) -> Vec<String> {
    argv.iter()
        .map(|a| {
            a.replace("{checkout}", c)
                .replace("{work}", w)
                .replace("{job_id}", &job.id)
        })
        .collect()
}

/// Planning's first phase: every shape, declaration, and network
/// refusal, in the order the whole plan always made them, and a
/// host plan built whole at the end of them. Nothing here touches
/// the filesystem, a device, NSS, or a runtime — the shape checks
/// are pure beside reading `CONTAINER_HOST`, and the rest is
/// arithmetic over the declaration — so a caller can run this
/// wherever it likes without a wedged anything holding it up. Not
/// even a host plan spawns, since building a `Command` runs
/// nothing.
///
/// This is one of three phases the reference worker drives
/// separately (see [`plan_preflight`] and [`plan_with`]), because
/// its per-image gate may hold only the bounded middle: holding
/// the whole plan once let one attempt's wedged NSS lookup stall
/// every slot on its image indefinitely. [`plan`] still runs the
/// three back to back for everyone else. Splitting at the points
/// where the code already changed character is what keeps every
/// planning error's name and priority where they were, since no check
/// moved past another one.
pub(crate) fn plan_check<'a>(
    ex: &'a Executor,
    argv: &'a [String],
    job: &'a Job,
    dirs: &AttemptDirs<'a>,
    network: &'a str,
    cpus: Option<&'a [u32]>,
    governed: Option<&'a GovernedJob>,
) -> Result<CheckedPlan<'a>, String> {
    plan_check_with_cas_mounts(ex, argv, job, dirs, network, cpus, governed, &[])
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_check_with_cas_mounts<'a>(
    ex: &'a Executor,
    argv: &'a [String],
    job: &'a Job,
    dirs: &AttemptDirs<'a>,
    network: &'a str,
    cpus: Option<&'a [u32]>,
    governed: Option<&'a GovernedJob>,
    cas_mounts: &'a [(PathBuf, String)],
) -> Result<CheckedPlan<'a>, String> {
    plan_check_with_mounts(
        ex,
        argv,
        job,
        dirs,
        network,
        cpus,
        governed,
        cas_mounts,
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_check_with_mounts<'a>(
    ex: &'a Executor,
    argv: &'a [String],
    job: &'a Job,
    dirs: &AttemptDirs<'a>,
    network: &'a str,
    cpus: Option<&'a [u32]>,
    governed: Option<&'a GovernedJob>,
    cas_mounts: &'a [(PathBuf, String)],
    cache_mounts: &'a [(PathBuf, String, bool)],
) -> Result<CheckedPlan<'a>, String> {
    let (attempt, work, checkout) = (dirs.attempt, dirs.work, dirs.checkout);
    // Rechecked here so no construction path grants a device, an
    // identity, or a mount by accident: config load is not the only
    // caller.
    if let Some(e) = device_shape_error(
        &ex.devices,
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
    ) {
        return Err(e);
    }
    if let Some(e) = identity_shape_error(
        &ex.identity_grant(),
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
    ) {
        return Err(e);
    }
    if let Some(e) = build_mount_shape_error(ex.build_mount, &ex.kind) {
        return Err(e);
    }
    if let Some(e) = empty_mount_shape_error(&ex.empty_mounts, &ex.kind) {
        return Err(e);
    }
    if let Some(e) = seccomp_shape_error(
        &ex.seccomp,
        &ex.devices,
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
    ) {
        return Err(e);
    }
    if let Some(e) = unmask_shape_error(
        ex.unmask_proc,
        &ex.devices,
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
    ) {
        return Err(e);
    }
    if let Some(e) = systempaths_shape_error(
        ex.systempaths_unconfined,
        ex.identity.is_some(),
        &ex.devices,
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
    ) {
        return Err(e);
    }
    if let Some(e) = delegated_cgroup_shape_error(
        ex.delegated_cgroup,
        ex.identity.is_some(),
        &ex.devices,
        &ex.kind,
        network,
        governed.is_some(),
        container_host_set(),
        &ex.seccomp,
        ex.systempaths_unconfined,
    ) {
        return Err(e);
    }
    if let Some(e) = ex.limits_refusal(network, governed.is_some(), container_host_set()) {
        return Err(e);
    }
    if ex.kind == "host" {
        let argv = expand_argv(
            argv,
            job,
            &work.to_string_lossy(),
            &checkout.to_string_lossy(),
        );
        let mut c = Command::new(&argv[0]);
        c.args(&argv[1..]);
        return Ok(CheckedPlan(PlanWork::Host(Box::new(Plan {
            program: c,
            container: None,
            host_argv: Some(argv),
        }))));
    }
    let r = &job.spec.resources;
    if ex.wall_timeout_only() && cpus.is_some() {
        return Err(
            "cpuset-unenforceable: a wall-timeout-only profile has no cgroup to pin".into(),
        );
    }
    if cpus.is_some_and(<[u32]>::is_empty) {
        return Err("cpuset-unavailable: container job allocated no CPUs".into());
    }
    // Declarations stay required in either policy: wall-timeout-only,
    // they're what admission accounts, what the thread caps derive
    // from, and what sizes every tmpfs, even though no controller
    // stops a job at them.
    if r.millicores() == 0 || r.memory_bytes < 8 * 1024 * 1024 {
        return Err(format!(
            "container-limits-undeclared: cpu_millicores {} memory_bytes {} (want millicores >= 1, memory >= 8 MiB)",
            r.millicores(),
            r.memory_bytes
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
    // The same treatment for a payload the heap-and-init reserve
    // would swallow, and before preflight for the same reason:
    // admission already refused it where it could reroute, so a plan
    // that still meets one by another construction path names it as
    // could-not-run with no record and no
    // runtime call, never a trimmed reserve.
    let build_tmpfs = ex
        .build_mount
        .then(|| build_mount_tmpfs(memory))
        .transpose()?;
    let network_arg = network_arg(network, &ex.kind, container_host)?;
    Ok(CheckedPlan(PlanWork::Container(Box::new(ContainerPlan {
        ex,
        argv,
        job,
        attempt,
        work,
        checkout,
        network,
        cpus,
        governed,
        container_host,
        memory,
        build_tmpfs,
        network_arg,
        cas_mounts,
        cache_mounts,
    }))))
}

/// Planning's middle phase, and the only one a per-image gate may
/// hold: the full fresh preflight, with nothing unbounded inside
/// it. Its external work is at most three runtime CLI calls —
/// `info`, a governed job's `run --help` split check, and `image
/// inspect` — and each one goes through `call_within` at
/// `RUNTIME_CALL_BOUND`, which kills the CLI's whole group at the
/// deadline rather than trusting it to answer. The judgments
/// between the calls read only what those calls returned, a host
/// plan passes straight through, and `oci-runner` refuses before
/// any call at all, so the phase costs three bounds in the worst
/// case and can't stretch past them however the store behaves.
/// Preflight's snapshot itself isn't carried on, because the plan
/// never read it: the token this returns is the proof it ran.
pub(crate) fn plan_preflight(checked: CheckedPlan<'_>) -> Result<PreflightedPlan<'_>, String> {
    if let PlanWork::Container(c) = &checked.0 {
        c.ex.preflight(c.cpus.is_some(), c.governed.is_some())?;
    }
    Ok(PreflightedPlan(checked.0))
}

/// Validate declared `podman-oci` cache mounts fail-closed (canonical `/cache/...`,
/// pairwise non-overlapping across ALL targets, real non-symlink host directories, no `:`/`,`
/// in canonical host path) and return deterministic `-v host:target:{ro,rw}` arguments.
fn format_cache_mount_args(
    cache_mounts: &[(PathBuf, String, bool)],
) -> Result<Vec<String>, String> {
    let mut sorted_caches: Vec<&(PathBuf, String, bool)> = cache_mounts.iter().collect();
    sorted_caches.sort_by(|a, b| a.1.cmp(&b.1));
    let mut seen_targets: Vec<&str> = Vec::with_capacity(sorted_caches.len());
    let mut out: Vec<String> = Vec::with_capacity(sorted_caches.len() * 2);
    for (host_cache, target, writable) in sorted_caches {
        if !crate::shared::valid_cache_target(target) {
            return Err(format!(
                "bad-cache-mount: destination {target:?} must be a canonical path under /cache/"
            ));
        }
        if seen_targets
            .iter()
            .any(|seen| crate::shared::cache_targets_overlap(seen, target))
        {
            return Err(format!(
                "bad-cache-mount: destination {target:?} overlaps another cache mount"
            ));
        }
        seen_targets.push(target.as_str());
        let meta = std::fs::symlink_metadata(host_cache).map_err(|e| {
            format!(
                "bad-cache-mount: host path {} unreadable: {e}",
                host_cache.display()
            )
        })?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "bad-cache-mount: host path {} must be a real directory (not a symlink)",
                host_cache.display()
            ));
        }
        let host_canon = std::fs::canonicalize(host_cache).map_err(|e| {
            format!(
                "bad-cache-mount: host path {} canonicalize: {e}",
                host_cache.display()
            )
        })?;
        if host_canon.to_string_lossy().contains([':', ',']) {
            return Err(format!(
                "bad-cache-mount: host path {} contains ':' or ','",
                host_canon.display()
            ));
        }
        let mode = if *writable { "rw" } else { "ro" };
        out.push("-v".into());
        out.push(format!("{}:{target}:{mode}", host_canon.display()));
    }
    Ok(out)
}

/// Planning's last phase: everything unbounded, in the order it
/// always ran. The device opens and their ioctl come first, then
/// the identity probe — whose `getpwuid_r` has no deadline a caller
/// can impose, whatever the directory service is doing — and after
/// those the ambient recheck, path resolution, the custody record,
/// and a delegated attempt's hooks and endpoint pin. A wedged
/// lookup or a hung filesystem can hold this attempt here for as
/// long as it likes, which is exactly why the reference worker runs
/// it with no image gate held; the attempt's own slot is the only
/// thing it costs. Nothing spawns here, either. Custody is recorded
/// on the same terms as before, after every probe has passed and
/// before the command it describes is built, so a refused probe
/// still leaves no record for a successor to reap.
pub(crate) fn plan_with(preflighted: PreflightedPlan<'_>) -> Result<Plan, String> {
    let c = match preflighted.0 {
        PlanWork::Host(p) => return Ok(*p),
        PlanWork::Container(c) => c,
    };
    let ContainerPlan {
        ex,
        argv: template,
        job,
        attempt,
        work,
        checkout,
        network,
        cpus,
        governed,
        container_host,
        memory,
        build_tmpfs,
        network_arg,
        cas_mounts,
        cache_mounts,
    } = *c;
    let r = &job.spec.resources;
    // Per attempt, after rootless is proven: an absent, denied, or
    // wrong device is could-not-run by name, never a spawn without
    // it or a host fallback.
    for g in &ex.devices {
        probe_device(g)?;
    }
    // The same rule for the mapping: ranges removed after admission,
    // or a temp directory ancestry crun can't walk, are could-not-run
    // here, never a Podman or crun exit reported as the job's failure.
    if let Some(i) = &ex.identity {
        probe_identity(i)?;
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
    // Every attempt now, not only governed ones: an evicted
    // HTCondor wrapper watched its container run for 23 seconds and
    // still found no cidfile, which left custody unproven over a
    // container the runtime could have named.
    let name = (ex.kind == "podman").then(|| match governed {
        Some(g) => format!(
            "farmd-{}-g{}-{}",
            job.id,
            g.generation,
            &sha256_hex(attempt.display().to_string().as_bytes())[..16]
        ),
        None => format!(
            "farmd-{}-{}",
            job.id,
            &sha256_hex(attempt.display().to_string().as_bytes())[..16]
        ),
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
    let argv = expand_argv(template, job, "/work", "/checkout");
    // Sized from payload memory, not the declaration: tmpfs pages
    // are charged to the payload cgroup the reserve already left.
    let tmpfs = (memory / 4).clamp(8 * 1024 * 1024, 256 * 1024 * 1024);
    let mut args: Vec<String> = vec!["run".into(), "--pull=never".into()];
    // Named in both shapes, never omitted: a writable root that
    // merely left `--read-only` out would let a settled
    // `read_only=true` keep it read-only while doctor said writable.
    // A writable root is Podman-only, so Docker keeps its spelling.
    args.push(
        if ex.writable_rootfs {
            "--read-only=false"
        } else {
            "--read-only"
        }
        .into(),
    );
    args.push("--cap-drop=ALL".into());
    // Sorted, so config order can't change argv. The drop stands in
    // front of them either way, which is what makes an empty list
    // mean no capabilities whatever settled config defaults say.
    let mut capabilities = ex.capabilities.clone();
    capabilities.sort();
    for c in &capabilities {
        args.push(format!("--cap-add={c}"));
    }
    args.extend(["--security-opt".into(), "no-new-privileges".into()]);
    if ex.seccomp == "unconfined" {
        args.extend(["--security-opt".into(), "seccomp=unconfined".into()]);
    }
    if ex.unmask_proc {
        args.extend(["--security-opt".into(), "unmask=/proc/*".into()]);
    }
    if ex.systempaths_unconfined {
        args.extend(["--security-opt".into(), "systempaths=unconfined".into()]);
    }
    if ex.delegated_cgroup {
        args.extend(["--annotation".into(), "farmd.delegated-cgroup=1".into()]);
    }
    if job.spec.background() && ex.kind == "podman" {
        args.push("--cgroup-conf=cpu.idle=1".into());
    }
    args.push(network_arg);
    args.extend(podman_isolation_args(
        &ex.kind,
        network,
        governed.is_some(),
        container_host,
        ex.wall_timeout_only(),
    ));
    // Exactly one flag per grant, sorted, and nothing else changed:
    // `--cap-drop=ALL` above stands unamended, no capability,
    // seccomp, group, or device-cgroup flag rides along.
    let mut devices: Vec<&DeviceGrant> = ex.devices.iter().collect();
    devices.sort_by(|a, b| a.path.cmp(&b.path));
    for g in devices {
        args.push(format!("--device={}:{}:{}", g.path, g.path, g.access));
    }
    if ex.graphics {
        args.extend(graphics_args(Path::new("/"))?);
    }
    if let Some(name) = &name {
        // Split rides in the isolation flags above, never the
        // default: default Podman asks the user manager for a scope
        // outside the worker entirely. Split divides the leaf the CLI
        // entered into `runtime` (CLI and conmon) and the payload
        // carrying the limits below, so the job root's quota, shed,
        // freeze, and kill reach all of it and a payload OOM leaves
        // the CLI to report 137. The other writable tmpfs a read-only
        // root still offers are pinned small and bounded, charged to
        // the same payload memory.
        args.extend(["--name".into(), name.clone()]);
        if governed.is_some() {
            args.extend([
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
    }
    // The cgroup limits themselves, absent whole where the operator
    // named wall-timeout-only: passing them under
    // `--cgroups=disabled` would either refuse the run or, worse,
    // leave an argv that reads as though a declaration binds when
    // nothing does. There's no partial set for a box that carries
    // some controllers, since preflight already judged the policy
    // and a profile must mean one thing. The tmpfs caps below stay,
    // because a tmpfs size needs no controller.
    if !ex.wall_timeout_only() {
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
        ]);
    }
    args.extend([
        format!("--tmpfs=/tmp:rw,noexec,nosuid,nodev,size={tmpfs}"),
        "--cidfile".into(),
        cidfile.to_string_lossy().into_owned(),
        "-v".into(),
        format!("{}:/work:rw", work.display()),
        "-v".into(),
        format!("{}:/checkout:ro", checkout.display()),
    ]);
    for (host_cas, mount_as) in cas_mounts {
        if !mount_as.starts_with('/')
            || mount_as.contains(':')
            || mount_as.contains("..")
            || mount_as.bytes().any(|b| b < 0x20 || b == 0x7f)
            || matches!(
                mount_as.as_str(),
                "/" | "/work" | "/checkout" | "/tmp" | "/run" | "/etc" | "/proc" | "/sys" | "/dev"
            )
        {
            return Err(format!(
                "bad-cas-mount: destination {mount_as:?} is not a safe read-only mount path"
            ));
        }
        let host_canon = canon(host_cas)?;
        args.push("-v".into());
        args.push(format!("{}:{}:ro", host_canon.display(), mount_as));
    }
    args.extend(format_cache_mount_args(cache_mounts)?);
    // Exactly one flag per mount, sorted, with the options fixed in
    // code. It isn't noexec, unlike /tmp and /run, because a test
    // working directory is where programs get compiled and run, and
    // mode 1777 lets parallel steps under different mapped IDs share
    // it without owning each other's files. The size is a ceiling
    // rather than a reservation — tmpfs pages already charge against
    // the payload cgroup — and deriving it from payload memory keeps
    // it out of config while the job manifest already keys that
    // figure, so the statfs size a job can read isn't an undeclared
    // input. A tmpfs rather than a /work subdirectory, too: no alias
    // under /work, no residue for retention to keep, and chown,
    // set-id, and ctime checks don't land on the FUSE-served ext4
    // image with the most interesting answers.
    let mut empty_mounts = ex.empty_mounts.clone();
    empty_mounts.sort();
    for m in &empty_mounts {
        args.push(format!(
            "--tmpfs={m}:rw,nosuid,nodev,mode=1777,size={}",
            memory / 2
        ));
    }
    if let Some(size) = build_tmpfs {
        // Kernel tmpfs, not the attempt's /work/build. The
        // disposable proof found the FUSE-served ext4 at /work
        // records ownership, modes, and ACL entries without
        // enforcing any of them -- the builder read root's 600
        // files and chowned them, default ACLs didn't inherit, and
        // a setgid directory's new file took gid 65534 -- and build
        // and test suites are exactly what checks those answers.
        // No source, options, size, or reserve comes from config;
        // `build_mount_tmpfs` derives the ceiling from the payload,
        // and carries the measurements.
        //
        // Below the payload, not at it: at the whole payload a full
        // tree always met the OOM killer before ENOSPC, init
        // included, because tmpfs pages charge the same cgroup the
        // processes live in. The reserve a third back is what makes
        // a full tree a clean ENOSPC with evidence intact, for a leg
        // whose heap, init, slab, and other tmpfs bytes stay inside
        // it. It isn't noexec, because builds run what they compile,
        // and mode 1777 lets a keep-id job write there at all; root
        // setup under an identity chowns and chmods it before the
        // drop. Nothing aliases it under /work, so nosuid,nodev is
        // real here, and the bytes die with the container.
        args.push(format!(
            "--tmpfs=/build:rw,nosuid,nodev,mode=1777,size={size}"
        ));
    }
    args.extend(["--workdir".into(), "/work".into()]);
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
    if let Some(i) = &ex.identity {
        // The worker isn't mapped: container root is the first
        // subordinate ID, so per-user kernel accounting is the
        // build's own and the image's system groups exist.
        args.extend([
            format!("--uidmap=0:1:{}", i.size),
            format!("--gidmap=0:1:{}", i.size),
            format!("--user={}:{}", i.uid, i.gid),
        ]);
    } else if ex.kind == "podman" {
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
    if argv.is_empty() {
        // Generic signed-OCI runner (`podman-oci`): execute the digest-pinned
        // image's baked ENTRYPOINT/CMD with an opaque job-id env var only.
        args.extend([
            "--env".into(),
            format!("FARMD_JOB_ID={}", job.id),
            ex.image.clone().unwrap_or_default(),
        ]);
    } else {
        args.extend([
            "--entrypoint".into(),
            argv[0].clone(),
            ex.image.clone().unwrap_or_default(),
        ]);
        args.extend(argv[1..].iter().cloned());
    }
    let mut program = match governed {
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
            let hooks = if ex.delegated_cgroup {
                let dir = attempt.join("hooks");
                // Exclusive: a directory this plan didn't make could
                // carry another hook JSON, and the pin would load it
                // beside farmd's own.
                std::fs::create_dir(&dir)
                    .map_err(|e| format!("cgroup-hook: hooks directory: {e}"))?;
                let hook = serde_json::json!({"version":"1.0.0","hook":{"path":g.exe,"args":[g.exe.to_string_lossy(),"__cgroup-hook", g.leaf.to_string_lossy()]},"when":{"annotations":{"^farmd.delegated-cgroup$":"^1$"}},"stages":["prestart"]});
                std::fs::write(dir.join("farmd-cgroup.json"), hook.to_string())
                    .map_err(|e| e.to_string())?;
                Some(dir)
            } else {
                None
            };
            ex.pin_command_hooks(&mut c, hooks.as_deref())?;
            c
        }
        None => ex.command(&args)?,
    };
    // For the runtime program alone, never the container: an owner's
    // front end around Podman gives each submitter its own cache and
    // network by this name, and refuses a job that carries none.
    program.env(SUBMITTER_ENV, &job.submitter);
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

/// Build the spawn plan for one attempt, preflighting a container
/// profile. `argv` is the profile template; placeholders expand to host
/// paths for `host` and to `/work` and `/checkout` in a container.
/// `cpus` is the set admission allocated where the profile opted
/// into a cpuset; `None` (the default) is quota plus the thread-cap
/// environment, no `--cpuset-cpus` at all. `governed` is the job
/// cgroup a container must live inside (Podman `--cgroups=split`,
/// network none; the root already carries quota, cpuset, and caps),
/// `None` for host and ungoverned attempts.
///
/// The whole plan in one call, for callers holding no gate over it:
/// the HTCondor wrapper plans one job in its own process, and the
/// manifest doesn't plan at all, since it calls `preflight` for the
/// snapshot alone. Only the reference worker drives the phases
/// separately, and only so its image gate can hold the bounded
/// middle by itself.
pub fn plan(
    ex: &Executor,
    argv: &[String],
    job: &Job,
    dirs: &AttemptDirs,
    network: &str,
    cpus: Option<&[u32]>,
    governed: Option<&GovernedJob>,
) -> Result<Plan, String> {
    plan_with(plan_preflight(plan_check(
        ex, argv, job, dirs, network, cpus, governed,
    )?)?)
}

/// The pid a prestart hook document names, where it carries this
/// grant's annotation at all. The hook JSON already gates on that
/// annotation, so a document without it means the runtime rendered
/// something other than what farmd planned; refusing says so,
/// where returning quietly would run the job undelegated and leave
/// the nested tool to fail somewhere less legible.
fn hook_pid(input: &str) -> Result<u64, String> {
    let v: serde_json::Value = serde_json::from_str(input).map_err(|e| e.to_string())?;
    if v["annotations"]["farmd.delegated-cgroup"] != "1" {
        return Err(
            "cgroup-hook: the annotation this grant emits isn't in the hook document".into(),
        );
    }
    v["pid"]
        .as_u64()
        .filter(|p| *p > 0)
        .ok_or_else(|| "cgroup-hook: no pid".to_string())
}

/// The payload cgroup a `/proc/<pid>/cgroup` text names, only where
/// it sits strictly inside this attempt's leaf. The leaf arrives in
/// the per-attempt hook JSON, not in the document crun writes, so a
/// split that places the payload somewhere else -- a runtime
/// version, a fallback, the job root itself -- refuses the prestart
/// hook rather than widening the wrong cgroup as the worker user.
/// Parent components refuse too: `starts_with` is lexical, and a
/// path that walks back out of the leaf would still carry its
/// prefix when the chmod resolved it.
fn hook_payload(text: &str, leaf: &Path) -> Result<PathBuf, String> {
    let rel = text
        .lines()
        .find_map(|l| l.strip_prefix("0::"))
        .ok_or("cgroup-hook: not v2")?;
    let cg = Path::new("/sys/fs/cgroup").join(rel.trim_start_matches('/'));
    let plain = cg.components().all(|c| {
        matches!(
            c,
            std::path::Component::RootDir | std::path::Component::Normal(_)
        )
    });
    if !plain || !cg.starts_with(leaf) || cg == leaf {
        return Err(format!(
            "cgroup-hook: payload {cg:?} isn't strictly inside {leaf:?}"
        ));
    }
    Ok(cg)
}

/// Prestart hook: delegate the exact payload cgroup before job code,
/// then fresh-mount cgroup2 over `/sys/fs/cgroup` in the container's
/// namespaces so the job can use it as its own uid (#3120
/// farmd-cgroup-mount). Any failure refuses the attempt.
/// Mode 777 inside a mode-700 job root, because chown and ACLs
/// returned Invalid argument in the probe and a bind mount couldn't
/// translate pids; ancestry is what keeps other local users away.
pub fn cgroup_hook() -> Result<(), String> {
    use std::io::Read as _;
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|e| e.to_string())?;
    let pid = hook_pid(&input)?;
    let leaf = std::env::args()
        .nth(2)
        .map(PathBuf::from)
        .ok_or("cgroup-hook: no leaf")?;
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).map_err(|e| e.to_string())?;
    let cg = hook_payload(&text, &leaf)?;
    use std::os::unix::fs::PermissionsExt as _;
    for p in [
        cg.clone(),
        cg.join("cgroup.procs"),
        cg.join("cgroup.subtree_control"),
    ] {
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o777))
            .map_err(|e| format!("cgroup-hook {p:?}: {e}"))?;
    }
    // The in-box cgroup can be read-only, and job code can't fix that
    // without a nested user namespace that loses its own uid. This
    // hook still can: it runs before job code, so a child joins the
    // container's user, mount and cgroup namespaces, fresh-mounts
    // cgroup2 and binds it over /sys/fs/cgroup. The job then runs as
    // itself, with no wrapper. Any failure refuses the attempt.
    let child = unsafe { libc::fork() };
    if child < 0 {
        return Err(format!(
            "cgroup-hook fork: {}",
            std::io::Error::last_os_error()
        ));
    }
    if child == 0 {
        let code = (|| -> i32 {
            // Open every namespace before joining any: after setns
            // into the user namespace, /proc/<pid> is no longer ours.
            let mut fds = Vec::new();
            for ns in ["user", "mnt", "cgroup"] {
                let Ok(f) = std::fs::File::open(format!("/proc/{pid}/ns/{ns}")) else {
                    return 3;
                };
                fds.push(f);
            }
            for f in &fds {
                if unsafe { libc::setns(f.as_raw_fd(), 0) } < 0 {
                    return 4;
                }
            }
            let mut tmp = b"/tmp/farmd-cgroup-XXXXXX\0".to_vec();
            if unsafe { libc::mkdtemp(tmp.as_mut_ptr().cast()) }.is_null() {
                return 5;
            }
            let tmp = std::ffi::CString::from_vec_with_nul(tmp).unwrap();
            let flags = libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC | libc::MS_RELATIME;
            if unsafe {
                libc::mount(
                    c"cgroup2".as_ptr(),
                    tmp.as_ptr(),
                    c"cgroup2".as_ptr(),
                    flags,
                    std::ptr::null(),
                )
            } < 0
            {
                unsafe { libc::rmdir(tmp.as_ptr()) };
                return 6;
            }
            let bound = (unsafe {
                libc::mount(
                    tmp.as_ptr(),
                    c"/sys/fs/cgroup".as_ptr(),
                    std::ptr::null(),
                    libc::MS_BIND,
                    std::ptr::null(),
                )
            }) >= 0;
            // The temporary mount never outlives the judgment, bound or not.
            let detached = unsafe { libc::umount2(tmp.as_ptr(), libc::MNT_DETACH) } >= 0;
            unsafe { libc::rmdir(tmp.as_ptr()) };
            if !bound {
                7
            } else if !detached {
                8
            } else {
                0
            }
        })();
        unsafe { libc::_exit(code) };
    }
    let mut status = 0;
    if unsafe { libc::waitpid(child, &mut status, 0) } < 0 {
        return Err(format!(
            "cgroup-hook: waiting for the fresh cgroup mount failed: {}; the job won't run undelegated",
            std::io::Error::last_os_error()
        ));
    }
    if !libc::WIFEXITED(status) {
        return Err(format!(
            "cgroup-hook: the fresh cgroup mount child died on signal {}; the job won't run undelegated",
            libc::WTERMSIG(status)
        ));
    }
    if libc::WEXITSTATUS(status) != 0 {
        return Err(
            format!("cgroup-hook: fresh cgroup mount refused at step {} (3 open ns, 4 setns, 5 mkdtemp, 6 mount, 7 bind, 8 detach); the job won't run undelegated", libc::WEXITSTATUS(status)),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_pin_has_one_engine_table() {
        // The shipped pin a cold review fed to real Podman defined
        // [engine] twice, so every delegated attempt would have
        // refused before spawn. The hooks line now sits inside the
        // first table, with the append mode every other list carries,
        // and the undelegated text didn't move a byte.
        assert_eq!(pin_text(None).unwrap(), PIN_TEXT);
        assert!(!PIN_TEXT.contains("hooks_dir"));
        let t = pin_text(Some(Path::new("/x/hooks"))).unwrap();
        assert_eq!(t.matches("[engine]").count(), 1, "{t}");
        assert!(
            t.starts_with("[engine]\nhooks_dir=[\"/x/hooks\", {append=false}]\nremote=false\n"),
            "{t}"
        );
        assert_eq!(
            t.replace("hooks_dir=[\"/x/hooks\", {append=false}]\n", ""),
            PIN_TEXT
        );
        // A path TOML can't carry plainly refuses by name rather than
        // rendering an escape TOML doesn't speak.
        for bad in ["/x/\"/hooks", "/x\\hooks", "/x\nhooks", "/x\u{7f}/hooks"] {
            let e = pin_text(Some(Path::new(bad))).unwrap_err();
            assert!(e.starts_with("runtime-endpoint-pin:"), "{bad:?}: {e}");
        }
    }

    #[test]
    fn delegated_cgroup_shape_refusals_and_record() {
        let dev = vec![DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }];
        type Shape<'a> = (
            bool,
            &'a [DeviceGrant],
            &'a str,
            &'a str,
            bool,
            bool,
            &'a str,
            bool,
        );
        let shape = |g: bool, (i, d, k, n, gov, h, sec, sp): Shape<'_>| {
            delegated_cgroup_shape_error(g, i, d, k, n, gov, h, sec, sp)
        };
        let ok: Shape<'_> = (
            false,
            &[],
            "podman",
            "none",
            true,
            false,
            "unconfined",
            true,
        );
        // The default refuses nowhere; the one probed shape runs.
        assert!(shape(
            false,
            (
                true,
                &dev,
                "host",
                "host",
                false,
                true,
                "runtime-default",
                false
            )
        )
        .is_none());
        assert!(shape(true, ok).is_none());
        for (what, why) in [
            (
                (
                    false,
                    &[][..],
                    "host",
                    "none",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-executor-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "docker",
                    "none",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-executor-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "oci-runner",
                    "none",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-executor-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "egress",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-network-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "host",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-network-unproven",
            ),
            (
                (
                    true,
                    &[][..],
                    "podman",
                    "none",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-identity-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "none",
                    false,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-ungoverned-unproven",
            ),
            (
                (
                    false,
                    &dev[..],
                    "podman",
                    "none",
                    true,
                    false,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-device-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "none",
                    true,
                    true,
                    "unconfined",
                    true,
                ),
                "delegated-cgroup-runtime-service-unproven",
            ),
            // The hook mounts the cgroup itself, but the combination
            // is what was probed, so delegation without either sibling
            // grant still promises nesting nobody has shown.
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "none",
                    true,
                    false,
                    "runtime-default",
                    true,
                ),
                "delegated-cgroup-combination-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "none",
                    true,
                    false,
                    "unconfined",
                    false,
                ),
                "delegated-cgroup-combination-unproven",
            ),
            (
                (
                    false,
                    &[][..],
                    "podman",
                    "none",
                    true,
                    false,
                    "runtime-default",
                    false,
                ),
                "delegated-cgroup-combination-unproven",
            ),
        ] {
            let e = shape(true, what).unwrap();
            assert!(e.starts_with(why), "{why}: {e}");
            // Each refusal names its own grant; the review fix swapped
            // this pair with systempaths' once already.
            assert!(!e.contains("unconfine system paths)"), "{e}");
        }
        let e =
            systempaths_shape_error(true, false, &[], "podman", "egress", false, false).unwrap();
        assert!(
            e.contains("only network none may unconfine system paths"),
            "{e}"
        );
        // An old record carries no field and round-trips byte for
        // byte; the grant itself is recorded beside its siblings.
        let mut r: Recorded = serde_json::from_str(r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#).unwrap();
        assert!(!r.executor.delegated_cgroup);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#
        );
        r.executor.delegated_cgroup = true;
        assert!(serde_json::to_string(&r)
            .unwrap()
            .contains(r#""delegated_cgroup":true"#));
    }

    #[test]
    fn cgroup_hook_refuses_anything_but_its_payload() {
        // The annotation gate fails the prestart hook rather than
        // running undelegated, and the pid has to be a real one.
        assert_eq!(
            hook_pid(r#"{"pid":42,"annotations":{"farmd.delegated-cgroup":"1"}}"#).unwrap(),
            42
        );
        for bad in [
            r#"{"pid":42,"annotations":{}}"#,
            r#"{"pid":42,"annotations":{"farmd.delegated-cgroup":"0"}}"#,
            r#"{"annotations":{"farmd.delegated-cgroup":"1"}}"#,
            r#"{"pid":0,"annotations":{"farmd.delegated-cgroup":"1"}}"#,
            "not json",
        ] {
            assert!(hook_pid(bad).is_err(), "{bad}");
        }
        let leaf = Path::new("/sys/fs/cgroup/farm/job-j1-g3/supervisor");
        assert_eq!(
            hook_payload("0::/farm/job-j1-g3/supervisor/libpod-payload-x\n", leaf).unwrap(),
            leaf.join("libpod-payload-x")
        );
        // The leaf itself, the job root the 700 protects, a sibling
        // job, a name that merely shares the leaf's string prefix,
        // and a path that carries the prefix and then walks back out:
        // every one refuses, so the chmod can only widen a payload
        // this attempt owns.
        for bad in [
            "0::/farm/job-j1-g3/supervisor\n",
            "0::/farm/job-j1-g3\n",
            "0::/farm/job-j2-g1/supervisor/libpod-payload-x\n",
            "0::/farm/job-j1-g3/supervisor-x/libpod-payload-x\n",
            "0::/farm/job-j1-g3/supervisor/../../job-j2-g1\n",
            "0::/\n",
            "12:memory:/farm/job-j1-g3/supervisor/x\n",
        ] {
            let e = hook_payload(bad, leaf).unwrap_err();
            assert!(e.starts_with("cgroup-hook:"), "{bad}: {e}");
        }
    }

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
        // The whole vector, because each flag is one settled
        // containers.conf key farmd names itself.
        assert_eq!(
            podman_isolation_args("podman", "none", false, false, false),
            [
                "--http-proxy=false",
                "--env-host=false",
                "--privileged=false",
                "--pid=private",
                "--ipc=private",
                "--uts=private",
                "--cgroupns=private",
                "--cgroups=enabled",
                "--no-hosts"
            ]
        );
        for network in ["none", "egress", "host"] {
            for governed in [false, true] {
                let a = podman_isolation_args("podman", network, governed, false, false);
                for want in [
                    "--http-proxy=false",
                    "--env-host=false",
                    "--privileged=false",
                    "--pid=private",
                    "--ipc=private",
                    "--uts=private",
                    "--cgroupns=private",
                ] {
                    assert!(a.contains(&want.to_string()), "{network} {want}: {a:?}");
                }
                assert_eq!(
                    a.contains(&"--no-hosts".to_string()),
                    network == "none",
                    "{network}: {a:?}"
                );
                // Named in both shapes, so a settled `disabled`
                // never leaves the declared limits unenforced.
                assert!(
                    a.contains(
                        &if governed {
                            "--cgroups=split"
                        } else {
                            "--cgroups=enabled"
                        }
                        .to_string()
                    ),
                    "{network} governed={governed}: {a:?}"
                );
                assert_eq!(
                    a.iter().filter(|x| x.starts_with("--cgroups=")).count(),
                    1,
                    "{a:?}"
                );
            }
        }
        // The remote client hasn't got --env-host at all, and a flag
        // it answers "unknown flag" to would break every plain
        // profile under a local service. The rest still arrives.
        let a = podman_isolation_args("podman", "none", false, true, false);
        assert!(!a.contains(&"--env-host=false".to_string()), "{a:?}");
        assert!(a.contains(&"--pid=private".to_string()), "{a:?}");
        assert!(a.contains(&"--cgroups=enabled".to_string()), "{a:?}");
        // Docker has no such run flags; nothing is invented for it.
        for network in ["none", "host"] {
            assert!(podman_isolation_args("docker", network, false, false, false).is_empty());
        }
        // Wall-timeout-only (#3172), whole: disabled named rather than
        // settled, no --cgroupns for Podman to refuse the pair over,
        // and every other namespace exactly where it was.
        assert_eq!(
            podman_isolation_args("podman", "none", false, false, true),
            [
                "--http-proxy=false",
                "--env-host=false",
                "--privileged=false",
                "--pid=private",
                "--ipc=private",
                "--uts=private",
                "--cgroups=disabled",
                "--no-hosts"
            ]
        );
    }

    #[test]
    fn wall_timeout_only_is_one_named_shape() {
        // The default refuses nothing anywhere, which is what keeps
        // an ordinary profile's argv, record, and reason unmoved.
        for kind in ["host", "podman", "docker", "oci-runner"] {
            assert_eq!(
                limits_shape_error("cgroup", &[], true, kind, "host", true, true),
                None,
                "{kind}"
            );
        }
        let wall = |devices: &[DeviceGrant], widened, kind, network, governed, host| {
            limits_shape_error(
                "wall-timeout-only",
                devices,
                widened,
                kind,
                network,
                governed,
                host,
            )
        };
        assert_eq!(wall(&[], false, "podman", "none", false, false), None);
        let device = [DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }];
        for (got, want) in [
            (
                wall(&[], false, "host", "none", false, false),
                "limits-executor-unproven",
            ),
            (
                wall(&[], false, "docker", "none", false, false),
                "limits-executor-unproven",
            ),
            (
                wall(&[], false, "oci-runner", "none", false, false),
                "limits-executor-unproven",
            ),
            (
                wall(&[], false, "podman", "egress", false, false),
                "limits-network-unproven",
            ),
            (
                wall(&[], false, "podman", "host", false, false),
                "limits-network-unproven",
            ),
            (
                wall(&[], false, "podman", "none", true, false),
                "limits-governed-refused",
            ),
            (
                wall(&device, false, "podman", "none", false, false),
                "limits-device-unproven",
            ),
            (
                wall(&[], true, "podman", "none", false, false),
                "limits-widening-unproven",
            ),
            (
                wall(&[], false, "podman", "none", false, true),
                "limits-runtime-service-unproven",
            ),
            (
                limits_shape_error("partial", &[], false, "podman", "none", false, false),
                "limits-not-allowlisted",
            ),
            (
                limits_shape_error("", &[], false, "podman", "none", false, false),
                "limits-not-allowlisted",
            ),
        ] {
            let e = got.unwrap_or_else(|| panic!("{want} ran"));
            assert!(e.starts_with(want), "{want}: {e}");
        }
        // The executor assembles the widening family itself, so no
        // surface can forget a grant the others refuse.
        let base = Executor {
            kind: "podman".into(),
            limits: "wall-timeout-only".into(),
            ..Default::default()
        };
        assert_eq!(base.limits_refusal("none", false, false), None);
        for ex in [
            Executor {
                seccomp: "unconfined".into(),
                ..base.clone()
            },
            Executor {
                unmask_proc: true,
                ..base.clone()
            },
            Executor {
                systempaths_unconfined: true,
                ..base.clone()
            },
            Executor {
                delegated_cgroup: true,
                ..base.clone()
            },
        ] {
            let e = ex.limits_refusal("none", false, false).unwrap();
            assert!(e.starts_with("limits-widening-unproven"), "{e}");
        }
        // A tmpfs keeps its own cap, so those mounts may stay.
        let tmpfs = Executor {
            build_mount: true,
            empty_mounts: vec!["/test".into()],
            ..base.clone()
        };
        assert_eq!(tmpfs.limits_refusal("none", false, false), None);
        // The record: default byte-identical, wall named, and an old
        // farmd's deny_unknown_fields retains the new one unparsable.
        let plain = Executor {
            kind: "podman".into(),
            ..Default::default()
        };
        assert!(!serde_json::to_string(&plain).unwrap().contains("limits"));
        assert!(serde_json::to_string(&base)
            .unwrap()
            .contains(r#""limits":"wall-timeout-only""#));
        // The reason names it first, where truncation can't reach it;
        // an ordinary reason doesn't move.
        let r = base.named_reason(60, "exit Some(0)");
        assert!(r.starts_with("limits=wall-timeout-only ("), "{r}");
        assert!(
            r.contains("60s wall timeout") && r.ends_with("exit Some(0)"),
            "{r}"
        );
        assert_eq!(plain.named_reason(60, "exit Some(0)"), "exit Some(0)");
    }

    #[test]
    fn a_wall_timeout_profile_needs_the_missing_controller() {
        let info = |version: &str, controllers: &[&str]| RuntimeInfo {
            cgroup_version: version.into(),
            cgroup_controllers: controllers.iter().map(|c| c.to_string()).collect(),
            ..Default::default()
        };
        // The reported box: v2, nothing delegated.
        let bare = info("v2", &[]);
        let (e, missing) = bare.policy_error("podman", false, false);
        assert_eq!(missing, ["cpu", "memory", "pids"]);
        assert!(e.unwrap().starts_with("runtime-controllers-missing"));
        assert_eq!(bare.policy_error("podman", false, true), (None, missing));
        // Partial is still missing, and the policy stays whole: no
        // keeping whichever controllers a box happened to carry.
        let (e, missing) = info("v2", &["cpu"]).policy_error("podman", false, true);
        assert_eq!((e, missing.as_slice()), (None, &["memory", "pids"][..]));
        // Delegated since: the stale opt-in refuses instead of running
        // uncapped for years, cpuset opted in included.
        let full = info("v2", &["cpuset", "cpu", "io", "memory", "pids"]);
        for cpuset in [false, true] {
            let (e, missing) = full.policy_error("podman", cpuset, true);
            assert!(missing.is_empty());
            let e = e.unwrap();
            assert!(e.starts_with("limits-wall-timeout-unneeded"), "{e}");
            assert_eq!(full.policy_error("podman", cpuset, false).0, None);
        }
        // v1 refuses either way, and docker's unreported controllers
        // never read as a box that needs the policy.
        for wall in [false, true] {
            let e = info("v1", &[])
                .policy_error("podman", false, wall)
                .0
                .unwrap();
            assert!(e.starts_with("runtime-cgroup-unsupported"), "{e}");
        }
        assert!(info("2", &[])
            .policy_error("docker", false, true)
            .0
            .unwrap()
            .starts_with("limits-wall-timeout-unneeded"));
        // The remedy names the file, the controllers, and the fresh
        // session, because a drop-in alone changes no running cgroup.
        let remedy = delegation_remedy(&["cpu", "memory", "pids"]);
        for want in [
            "user@.service.d",
            "Delegate=cpu memory pids",
            "daemon-reload",
            "fresh login",
            "wall-timeout-only",
        ] {
            assert!(remedy.contains(want), "{want}: {remedy}");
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
    fn the_image_probe_gives_each_call_preflights_bound() {
        // The probe stands in for preflight, so its two calls get
        // preflight's bound each and share nothing. Sharing twice
        // the bound passed a 29-second `info` beside a quick
        // inspect and advertised warm a store whose preflight then
        // timed `info` out at fifteen, on the job; sharing it once
        // would call a busy host cold where each call needs most of
        // its own bound. The per-call bound is a parameter so this
        // scales the same shapes down instead of waiting the real
        // fifteen seconds out, and the margins are wide for a hot
        // machine: a slow call sleeps well past the bound and is
        // killed at it, while the calls that must answer keep a
        // generous share of theirs for the spawn.
        let dir = std::env::temp_dir().join(format!(
            "farmd-probe-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let bin = dir.join("docker");
        let fake = |info: &str, inspect: &str| {
            std::fs::write(
                &bin,
                format!(
                    "#!/bin/sh\ncase \"$1\" in\ninfo) sleep {info}; echo '{{\"ServerVersion\":\"0-fake\",\"Architecture\":\"x86_64\",\"DockerRootDir\":\"/fake\",\"Driver\":\"overlay2\",\"CgroupVersion\":\"2\",\"SecurityOptions\":[\"name=rootless\"]}}' ;;\nimage) sleep {inspect}; echo '[{{\"Architecture\":\"amd64\",\"Os\":\"linux\",\"Digest\":\"sha256:{}\",\"Config\":{{}},\"Size\":123,\"RepoDigests\":[\"{image}\"]}}]' ;;\nesac\n",
                    "a".repeat(64)
                ),
            )
            .unwrap();
            std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
                .unwrap();
        };
        let ex = Executor {
            kind: "docker".into(),
            image: Some(image.clone()),
            binary: Some(bin.to_string_lossy().into_owned()),
            ..Default::default()
        };
        if let Some(e) = ex.ambient_error() {
            // A remote endpoint in the environment refuses every
            // call before the fake runs; the integration suite
            // cleans that environment, a unit test can't.
            eprintln!("SKIP image probe bound: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let per_call = Duration::from_millis(1500);
        // `info` past its bound beside an instant inspect: twice
        // the bound shared would have passed this pair.
        fake("2.1", "0");
        let e = ex.probe_image_within(per_call).unwrap_err();
        assert_eq!(e, "runtime-timeout: docker Some(\"info\")");
        // The same shape the other way round, so inspect doesn't
        // inherit whatever `info` left over either.
        fake("0", "2.1");
        let e = ex.probe_image_within(per_call).unwrap_err();
        assert_eq!(e, "runtime-timeout: docker Some(\"image\")");
        // Each call most of its bound, together well past one bound:
        // a shared single deadline would time inspect out on the
        // remainder, and preflight would have run the job.
        fake("0.9", "0.9");
        let seen = ex.probe_image_within(per_call).unwrap();
        assert_eq!(seen.configured, image);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn a_dead_runtime_speaks_the_probes_vocabulary_and_policy_doesnt() {
        // Everything the probe's own two CLI calls can return, in the
        // words those calls use. A cache that took only `image-*`
        // kept advertising a digest warm through a runtime that had
        // stopped answering, and every job learned it again.
        for why in [
            "image-absent: localhost/x@sha256:aa is not in the podman store",
            "image-digest-mismatch: store does not name localhost/x",
            "image-volumes: localhost/x declares volumes",
            "runtime-absent: podman binary \"/nonexistent/podman\": no such file",
            "runtime-unavailable: podman info: cannot connect",
            "runtime-timeout: podman Some(\"info\")",
            "runtime-timeout: podman Some(\"image\")",
            "runtime-remote-refused: CONTAINER_HOST does not name a local unix socket",
            "runtime-endpoint-pin: containers.conf override: no space",
        ] {
            assert!(image_probe_error(why), "{why}");
        }
        // What preflight judges past the probe. The split case carries
        // a timeout inside its own name, which is why the predicate
        // reads the code rather than searching the prose.
        for why in [
            "runtime-rootful: podman is not rootless",
            "runtime-controllers-missing: podman cgroup controllers [] lack [\"cpu\"]",
            "runtime-cgroup-unsupported: podman cgroup version \"1\", want v2",
            "governor-container-split-unavailable: podman run --help does not name split among the --cgroups values (runtime-timeout: podman Some(\"run\"))",
            "limits-wall-timeout-unneeded: podman cgroup controllers can enforce the declaration",
            "cpuset-unenforceable: a wall-timeout-only profile has no cgroup to pin",
            "device-absent: /dev/kvm",
            "identity-tmpdir-ancestry: a mode-700 ancestor",
            "oci-runner-unenforced-limits: its memory setting does not enforce a bound",
            "",
        ] {
            assert!(!image_probe_error(why), "{why}");
        }
    }
    #[test]
    fn the_plan_phases_split_where_the_code_changed_character() {
        // The real phases against a fake runtime that records its
        // calls, so the boundary is proven by what each phase
        // touched rather than by where the functions sit. The check
        // calls no runtime, preflight calls only the bounded pair
        // and records no custody, and the finish is where a missing
        // directory and the custody record live. Nothing in any
        // phase spawns a container, which the call log says too: a
        // plan has always been a command somebody else runs.
        let dir = std::env::temp_dir().join(format!(
            "farmd-phases-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let image = format!("localhost/x@sha256:{}", "a".repeat(64));
        let (bin, log) = (dir.join("docker"), dir.join("calls"));
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\necho \"$1\" >> {}\ncase \"$1\" in\ninfo) echo '{{\"ServerVersion\":\"0-fake\",\"Architecture\":\"x86_64\",\"DockerRootDir\":\"/fake\",\"Driver\":\"overlay2\",\"CgroupVersion\":\"2\",\"SecurityOptions\":[\"name=rootless\"]}}' ;;\nimage) echo '[{{\"Architecture\":\"amd64\",\"Os\":\"linux\",\"Digest\":\"sha256:{}\",\"Config\":{{}},\"Size\":123,\"RepoDigests\":[\"{image}\"]}}]' ;;\nesac\n",
                log.display(),
                "a".repeat(64)
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .unwrap();
        let ex = Executor {
            kind: "docker".into(),
            image: Some(image),
            binary: Some(bin.to_string_lossy().into_owned()),
            ..Default::default()
        };
        if let Some(e) = ex.ambient_error() {
            eprintln!("SKIP plan phases: {e}");
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let job = |memory: u64| -> Job {
            serde_json::from_value(serde_json::json!({
                "schema": "farmd/job/v1", "id": "j1", "sequence": 1, "submitter": "me",
                "body_sha256": "0".repeat(64), "state": "running", "submitted_ms": 0,
                "updated_ms": 0, "attempts": [], "cancel_requested": false, "log_bytes": 0,
                "log_truncated": false, "artifacts": [], "missing_outputs": [],
                "stale_rejections": [], "result_reason": null, "exit_code": null, "progress": null,
                "spec": {"idempotency_key": "k", "label": "k", "class": "ci", "profile": "boxed",
                    "input": {"kind": "none"},
                    "resources": {"cpus": 1, "cpu_millicores": 1000, "memory_bytes": memory,
                        "disk_bytes": 33_554_432u64, "exclusive": false},
                    "requirements": [], "timeout_secs": 60, "max_attempts": 1, "outputs": []}}))
            .unwrap()
        };
        let attempt = |name: &str, whole: bool| {
            let a = dir.join(name);
            std::fs::create_dir_all(if whole { a.join("work") } else { a.clone() }).unwrap();
            if whole {
                std::fs::create_dir_all(a.join("checkout")).unwrap();
            }
            a
        };
        let argv = ["/guest".to_string()];
        let check = |ex: &Executor, j: &Job, a: &Path, governed: Option<&GovernedJob>| {
            // Only the verdict comes back: a checked plan borrows
            // its paths, and each case that goes on past the check
            // below keeps its own.
            plan_check(
                ex,
                &argv,
                j,
                &AttemptDirs {
                    attempt: a,
                    work: &a.join("work"),
                    checkout: &a.join("checkout"),
                },
                "none",
                None,
                governed,
            )
            .map(|_| ())
        };
        // A shape beats the declaration behind it, and neither one
        // reaches the runtime: the call log doesn't exist yet.
        let a = attempt("shape", true);
        let unconfined = Executor {
            seccomp: "unconfined".into(),
            ..ex.clone()
        };
        let e =
            check(&unconfined, &job(1024), &a, None).expect_err("an unproven shape checked clean");
        assert!(e.starts_with("seccomp-executor-unproven:"), "{e}");
        let e =
            check(&ex, &job(1024), &a, None).expect_err("an undeclared container checked clean");
        assert!(e.starts_with("container-limits-undeclared:"), "{e}");
        assert!(!log.exists(), "the check called the runtime");
        assert!(!a.join("container.json").exists());

        // Preflight beats everything the finish would find. The
        // work directory isn't there, and where the host allows the
        // shapes, a device grant and a subordinate identity are
        // waiting behind a runtime that doesn't exist either; the
        // missing runtime is still the name each job gets, because
        // the probes run after rootless is proven, as they always
        // did.
        let a = attempt("absent", false);
        let j = job(67_108_864);
        let (work, checkout) = (a.join("work"), a.join("checkout"));
        let gone = Executor {
            binary: Some(dir.join("no-such-runtime").to_string_lossy().into_owned()),
            ..ex.clone()
        };
        let checked = plan_check(
            &gone,
            &argv,
            &j,
            &AttemptDirs {
                attempt: &a,
                work: &work,
                checkout: &checkout,
            },
            "none",
            None,
            None,
        )
        .unwrap();
        let e = plan_preflight(checked)
            .map(|_| ())
            .expect_err("a missing runtime preflighted clean");
        assert!(e.starts_with("runtime-absent:"), "{e}");
        assert!(
            !a.join("container.json").exists(),
            "preflight recorded custody"
        );
        let podman = Executor {
            kind: "podman".into(),
            ..gone
        };
        if !container_host_set() && podman.ambient_error().is_none() {
            let device = Executor {
                devices: vec![DeviceGrant {
                    path: "/dev/kvm".into(),
                    access: "rw".into(),
                }],
                ..podman.clone()
            };
            let governed = GovernedJob {
                leaf: dir.join("leaf"),
                generation: 1,
                exe: dir.join("farmd"),
            };
            let identity = Executor {
                identity: Some(Identity {
                    size: 65_536,
                    uid: 0,
                    gid: 0,
                }),
                ..podman
            };
            let big = job(384 << 20);
            for (what, ex, gov) in [
                ("device", &device, None),
                ("identity", &identity, Some(&governed)),
            ] {
                let checked = plan_check(
                    ex,
                    &argv,
                    &big,
                    &AttemptDirs {
                        attempt: &a,
                        work: &work,
                        checkout: &checkout,
                    },
                    "none",
                    None,
                    gov,
                )
                .unwrap_or_else(|e| panic!("{what} shape refused: {e}"));
                let e = plan_preflight(checked)
                    .err()
                    .expect("a missing runtime preflighted clean");
                assert!(
                    e.starts_with("runtime-absent:"),
                    "{what} probe ran in front of preflight: {e}"
                );
            }
        }

        // A warm preflight over a missing work directory still
        // records nothing, and the finish names the path without
        // recording custody for a container that can't mount it.
        let checked = plan_check(
            &ex,
            &argv,
            &j,
            &AttemptDirs {
                attempt: &a,
                work: &work,
                checkout: &checkout,
            },
            "none",
            None,
            None,
        )
        .unwrap();
        let preflighted = plan_preflight(checked).unwrap();
        assert!(
            !a.join("container.json").exists(),
            "custody arrived with preflight"
        );
        let e = plan_with(preflighted)
            .map(|_| ())
            .expect_err("a missing work directory planned clean");
        assert!(e.starts_with("container-path-unmountable:"), "{e}");
        assert!(!a.join("container.json").exists());

        // Whole, custody lands in the finish and nowhere earlier,
        // and the runtime saw its bounded pair and no run.
        let a = attempt("whole", true);
        let (work, checkout) = (a.join("work"), a.join("checkout"));
        let checked = plan_check(
            &ex,
            &argv,
            &j,
            &AttemptDirs {
                attempt: &a,
                work: &work,
                checkout: &checkout,
            },
            "none",
            None,
            None,
        )
        .unwrap();
        let preflighted = plan_preflight(checked).unwrap();
        assert!(!a.join("container.json").exists());
        let p = plan_with(preflighted).unwrap();
        assert!(p.container.is_some() && p.host_argv.is_none());
        // The runtime program learns who sent the job; the container's
        // own arguments must not carry it.
        let named = |c: &Command| {
            c.get_envs()
                .find(|(k, _)| *k == SUBMITTER_ENV)
                .and_then(|(_, v)| v.map(|v| v.to_os_string()))
        };
        assert_eq!(named(&p.program), Some("me".into()));
        assert!(
            !p.program
                .get_args()
                .any(|x| x.to_string_lossy().contains(SUBMITTER_ENV)),
            "the container was given the submitter"
        );
        assert!(a.join("container.json").exists(), "no custody record");
        let calls = std::fs::read_to_string(&log).unwrap();
        assert!(
            calls.lines().all(|c| matches!(c, "info" | "image")),
            "planning spawned something: {calls}"
        );

        // Host work rides through untouched: the check builds it,
        // and neither later phase has an image to judge or custody
        // to record.
        let host = Executor::default();
        let p = plan_with(
            plan_preflight(
                plan_check(
                    &host,
                    &["/bin/true".to_string(), "{work}".into()],
                    &job(1024),
                    &AttemptDirs {
                        attempt: &a,
                        work: &work,
                        checkout: &checkout,
                    },
                    "none",
                    None,
                    None,
                )
                .unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        assert!(p.container.is_none());
        assert_eq!(
            p.host_argv.unwrap(),
            vec!["/bin/true".to_string(), work.to_string_lossy().into_owned()]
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
        // No privileged or group field exists, and
        // the serde error names the one that was typed.
        for field in ["privileged", "group_add"] {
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

    #[test]
    fn identity_allowlist_shape_and_range_refusals() {
        let root = Identity {
            size: 65_536,
            uid: 0,
            gid: 0,
        };
        let caps: Vec<String> = ["CHOWN", "SETUID", "SETGID"].map(String::from).into();
        assert!(validate_identity(Some(&root), &caps).is_ok());
        assert!(validate_identity(None, &[]).is_ok());
        for (i, c, why) in [
            (None, vec!["CHOWN".into()], "capabilities-without-identity"),
            (
                Some(Identity {
                    size: 65_536,
                    uid: 1000,
                    gid: 1000,
                }),
                vec!["CHOWN".into()],
                "capabilities-non-root-unproven",
            ),
            (
                Some(root.clone()),
                vec!["CAP_CHOWN".into()],
                "capabilities-not-allowlisted",
            ),
            (
                Some(root.clone()),
                vec!["SYS_ADMIN".into()],
                "capabilities-not-allowlisted",
            ),
            (
                Some(root.clone()),
                vec!["CHOWN".into(), "CHOWN".into()],
                "capabilities-duplicate",
            ),
            (
                Some(Identity {
                    size: 65_537,
                    uid: 0,
                    gid: 0,
                }),
                vec![],
                "identity-range-invalid",
            ),
            (
                Some(Identity {
                    size: 1000,
                    uid: 1000,
                    gid: 0,
                }),
                vec![],
                "identity-range-invalid",
            ),
        ] {
            let e = validate_identity(i.as_ref(), &c).unwrap_err();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        // No privileged, group, or raw mapping field exists.
        for field in ["privileged", "group_add", "uidmap", "userns"] {
            let e =
                serde_json::from_str::<Executor>(&format!(r#"{{"kind":"podman","{field}":true}}"#))
                    .unwrap_err()
                    .to_string();
            assert!(e.contains(field), "{field}: {e}");
        }
        let kvm = [DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }];
        let grant = |identity, capabilities, writable_rootfs, devices| IdentityGrant {
            identity,
            capabilities,
            writable_rootfs,
            devices,
        };
        assert!(identity_shape_error(
            &grant(Some(&root), &caps, true, &[]),
            "podman",
            "none",
            true,
            false
        )
        .is_none());
        assert!(
            identity_shape_error(&grant(None, &[], false, &[]), "host", "host", false, true)
                .is_none()
        );
        for (kind, net, gov, host, dev, why) in [
            (
                "host",
                "none",
                true,
                false,
                &[][..],
                "identity-executor-unproven",
            ),
            (
                "docker",
                "none",
                true,
                false,
                &[],
                "identity-executor-unproven",
            ),
            (
                "podman",
                "egress",
                true,
                false,
                &[],
                "identity-network-unproven",
            ),
            (
                "podman",
                "none",
                false,
                false,
                &[],
                "identity-ungoverned-unproven",
            ),
            (
                "podman",
                "none",
                true,
                false,
                &kvm,
                "identity-device-unproven",
            ),
            (
                "podman",
                "none",
                true,
                true,
                &[],
                "identity-runtime-service-unproven",
            ),
        ] {
            let e =
                identity_shape_error(&grant(Some(&root), &caps, true, dev), kind, net, gov, host)
                    .unwrap();
            assert!(e.starts_with(why), "{kind} {net} {gov} {host}: {e}");
        }
        assert!(
            identity_shape_error(&grant(None, &[], true, &[]), "podman", "none", true, false)
                .unwrap()
                .starts_with("writable-rootfs-without-identity")
        );
        assert!(build_mount_shape_error(true, "podman").is_none());
        assert!(build_mount_shape_error(false, "host").is_none());
        assert!(build_mount_shape_error(true, "docker")
            .unwrap()
            .starts_with("build-mount-executor-unproven"));

        // Range fixtures: several ranges sum, name and numeric entries
        // both count, other users don't, and the boundary is the
        // whole size because intermediate 0 is the worker.
        let dir = std::env::temp_dir().join(format!(
            "farmd-identity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let (su, sg) = (dir.join("subuid"), dir.join("subgid"));
        let probe = |u: &str, g: &str| {
            std::fs::write(&su, u).unwrap();
            std::fs::write(&sg, g).unwrap();
            probe_identity_files(&root, &su, &sg, Some("worker"), 4242)
        };
        let seen = probe(
            "# mine\nworker:100000:65535\n4242:300000:1\nother:0:999999\nbroken\n",
            "worker:100000:65536\n",
        )
        .unwrap();
        assert_eq!(seen, (65_536, 65_536));
        // Adjacent is ordinary, whatever order the lines came in.
        let seen = probe(
            "worker:132768:32768\n4242:100000:32768\n",
            "worker:100000:65536\n",
        )
        .unwrap();
        assert_eq!(seen.0, 65_536);
        for (u, g, why) in [
            (
                "worker:100000:65535\n",
                "worker:100000:65536\n",
                "identity-subordinate-range",
            ),
            ("worker:100000:65536\n", "", "identity-subordinate-range"),
            (
                "worker:nope:65536\n",
                "worker:100000:65536\n",
                "identity-subordinate-malformed",
            ),
            (
                "worker:4294967295:2\n",
                "worker:100000:65536\n",
                "identity-subordinate-malformed",
            ),
            (
                "worker:100000:0\n",
                "worker:100000:65536\n",
                "identity-subordinate-malformed",
            ),
            // Starting at the host root sums fine and then dies in
            // the mapping helper, in either file.
            (
                "worker:0:65536\n",
                "worker:100000:65536\n",
                "identity-subordinate-malformed",
            ),
            (
                "worker:100000:65536\n",
                "worker:0:65536\n",
                "identity-subordinate-malformed",
            ),
            // The double count that used to pass: one range spelled
            // by name and again by number is 32768 IDs, not 65536,
            // and newuidmap would have refused it after admission.
            (
                "worker:100000:32768\n4242:100000:32768\n",
                "worker:100000:65536\n",
                "identity-subordinate-overlap",
            ),
            (
                "worker:120000:65536\nworker:100000:30000\n",
                "worker:100000:65536\n",
                "identity-subordinate-overlap",
            ),
            (
                "worker:100000:65536\n",
                "worker:100000:40000\n4242:130000:40000\n",
                "identity-subordinate-overlap",
            ),
        ] {
            let e = probe(u, g).unwrap_err();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        let e = probe_identity_files(&root, &dir.join("absent"), &sg, Some("worker"), 4242)
            .unwrap_err();
        assert!(e.starts_with("identity-subordinate-absent"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);

        // Admission's snapshot and attempt threads look the worker up
        // at the same time, so the lookup itself has to be thread-safe
        // and every thread has to come back with the same answer.
        let uid = unsafe { libc::getuid() };
        let want = worker_name(uid);
        assert!(want.as_deref().is_none_or(|n| !n.is_empty()), "{want:?}");
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(move || (0..32).map(|_| worker_name(uid)).collect::<Vec<_>>())
            })
            .collect();
        for t in threads {
            assert!(t.join().unwrap().iter().all(|n| *n == want));
        }
    }

    #[test]
    fn build_mount_reserve_is_a_third_with_a_floor_and_a_refusal() {
        // The floor, the crossover where a third reaches it, and the
        // third itself. At the whole payload every one of these
        // sizes was the payload, and the governed rerun couldn't
        // reach ENOSPC under any of them.
        for (payload, size) in [
            // The smallest payload that plans: the floor plus the
            // minimum tree, exactly.
            (160 << 20, 32 << 20),
            (256 << 20, 128 << 20),
            // 384 MiB is where a third and the floor agree.
            (384 << 20, 256 << 20),
            (512 << 20, 357_913_941),
            (4 << 30, 2_863_311_530),
            (12 << 30, 8 << 30),
        ] {
            assert_eq!(
                build_mount_tmpfs(payload).unwrap(),
                size,
                "payload {payload}"
            );
            // The reserve never shrinks below the floor, and past the
            // crossover it never shrinks below a third either.
            let reserve = payload - size;
            assert!(reserve >= BUILD_MOUNT_MIN_RESERVE_BYTES, "{payload}");
            assert!(reserve * 3 >= payload || payload < 384 << 20, "{payload}");
        }
        // One byte under the smallest payload refuses by name, and so
        // does every declaration the reserve would swallow whole,
        // down to the governed and ungoverned payload floors. The
        // remedy travels in the message, because the operator who
        // meets it declared disk for a tree that spends memory.
        for payload in [(160 << 20) - 1, 32 << 20, 8 << 20, 0] {
            let e = build_mount_tmpfs(payload).unwrap_err();
            assert!(
                e.starts_with("build-mount-memory-under-reserve:")
                    && e.contains("raise memory_bytes")
                    && e.contains("heap-and-init reserve"),
                "{payload}: {e}"
            );
        }
    }

    #[test]
    fn empty_mount_allowlist_and_shape_refusals() {
        let test = vec!["/test".to_string()];
        assert!(validate_empty_mounts(&test).is_ok());
        assert!(validate_empty_mounts(&[]).is_ok());
        // Exact strings only. Nothing is normalised, so a system tree,
        // a farmd mount, a nested path, a path that has to persist
        // back into /work, and near spellings of the one entry all
        // refuse by the same name.
        for m in [
            "/etc",
            "/work",
            "/checkout",
            "/proc",
            "/tmp",
            "/results",
            "/test/nested",
            "/test/",
            "/test/../test",
            "test",
            "",
            "/Test",
        ] {
            let e = validate_empty_mounts(&[m.to_string()]).unwrap_err();
            assert!(e.starts_with("empty-mount-not-allowlisted"), "{m:?}: {e}");
        }
        assert!(validate_empty_mounts(&["/test".into(), "/test".into()])
            .unwrap_err()
            .starts_with("empty-mount-duplicate"));
        assert!(validate_empty_mounts(&vec!["/test".to_string(); 5])
            .unwrap_err()
            .starts_with("empty-mount-too-many"));
        // No mount, tmpfs, or volume field exists beside it, and the
        // serde error names the one that was typed.
        for field in ["mounts", "tmpfs", "volumes", "empty_mount_options"] {
            let e =
                serde_json::from_str::<Executor>(&format!(r#"{{"kind":"podman","{field}":[]}}"#))
                    .unwrap_err()
                    .to_string();
            assert!(e.contains(field), "{field}: {e}");
        }
        assert!(empty_mount_shape_error(&test, "podman").is_none());
        assert!(empty_mount_shape_error(&[], "host").is_none());
        for kind in ["host", "docker", "oci-runner"] {
            let e = empty_mount_shape_error(&test, kind).unwrap();
            assert!(
                e.starts_with("empty-mount-executor-unproven"),
                "{kind}: {e}"
            );
        }
        // An unlisted path keeps its own name on an executor that
        // would refuse the shape anyway, so the operator fixes the
        // path rather than the kind.
        assert!(empty_mount_shape_error(&["/etc".into()], "docker")
            .unwrap()
            .starts_with("empty-mount-not-allowlisted"));
        // An old record carries no field and still parses, and an
        // empty list serialises to that record byte for byte.
        let r: Recorded = serde_json::from_str(
            r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#,
        )
        .unwrap();
        assert!(r.executor.empty_mounts.is_empty());
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#
        );
    }

    #[test]
    fn seccomp_shape_refusals_and_record() {
        let dev = vec![DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }];
        assert!(
            seccomp_shape_error("runtime-default", &dev, "host", "host", false, true).is_none()
        );
        assert!(seccomp_shape_error("unconfined", &[], "podman", "none", true, false).is_none());
        assert!(seccomp_shape_error("unconfined", &[], "podman", "none", false, false).is_none());
        for (v, d, k, n, h, why) in [
            (
                "profile.json",
                &[][..],
                "podman",
                "none",
                false,
                "seccomp-not-allowlisted",
            ),
            (
                "unconfined",
                &[][..],
                "host",
                "none",
                false,
                "seccomp-executor-unproven",
            ),
            (
                "unconfined",
                &[][..],
                "docker",
                "none",
                false,
                "seccomp-executor-unproven",
            ),
            (
                "unconfined",
                &[][..],
                "oci-runner",
                "none",
                false,
                "seccomp-executor-unproven",
            ),
            (
                "unconfined",
                &[][..],
                "podman",
                "egress",
                false,
                "seccomp-network-unproven",
            ),
            (
                "unconfined",
                &[][..],
                "podman",
                "host",
                false,
                "seccomp-network-unproven",
            ),
            (
                "unconfined",
                &dev[..],
                "podman",
                "none",
                false,
                "seccomp-device-unproven",
            ),
            (
                "unconfined",
                &[][..],
                "podman",
                "none",
                true,
                "seccomp-runtime-service-unproven",
            ),
        ] {
            let e = seccomp_shape_error(v, d, k, n, false, h).unwrap();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        let mut r: Recorded = serde_json::from_str(r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#).unwrap();
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#
        );
        r.executor.seccomp = "unconfined".into();
        assert!(serde_json::to_string(&r)
            .unwrap()
            .contains(r#""seccomp":"unconfined""#));
    }

    #[test]
    fn unmask_shape_refusals_and_record() {
        let dev = vec![DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }];
        // The default refuses nowhere, and the grant runs governed or
        // not: neither the filter nor the mask is a host byte.
        assert!(unmask_shape_error(false, &dev, "host", "host", false, true).is_none());
        assert!(unmask_shape_error(true, &[], "podman", "none", true, false).is_none());
        assert!(unmask_shape_error(true, &[], "podman", "none", false, false).is_none());
        for (d, k, n, h, why) in [
            (&[][..], "host", "none", false, "unmask-executor-unproven"),
            (&[][..], "docker", "none", false, "unmask-executor-unproven"),
            (
                &[][..],
                "oci-runner",
                "none",
                false,
                "unmask-executor-unproven",
            ),
            (
                &[][..],
                "podman",
                "egress",
                false,
                "unmask-network-unproven",
            ),
            (&[][..], "podman", "host", false, "unmask-network-unproven"),
            (
                &[][..],
                "podman",
                "re-gateway",
                false,
                "unmask-network-unproven",
            ),
            (&dev[..], "podman", "none", false, "unmask-device-unproven"),
            (
                &[][..],
                "podman",
                "none",
                true,
                "unmask-runtime-service-unproven",
            ),
        ] {
            let e = unmask_shape_error(true, d, k, n, false, h).unwrap();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        // An old record carries no field and round-trips byte for
        // byte; the grant itself is recorded, or custody couldn't
        // tell the container farmd made from one it never would.
        let mut r: Recorded = serde_json::from_str(r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#).unwrap();
        assert!(!r.executor.unmask_proc);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#
        );
        r.executor.unmask_proc = true;
        assert!(serde_json::to_string(&r)
            .unwrap()
            .contains(r#""unmask_proc":true"#));
    }

    #[test]
    fn systempaths_shape_refusals_and_record() {
        let dev = vec![DeviceGrant {
            path: "/dev/kvm".into(),
            access: "rw".into(),
        }];
        // The default refuses nowhere, and the grant runs governed or
        // not: neither the filter nor the mask is a host byte.
        assert!(systempaths_shape_error(false, false, &dev, "host", "host", false, true).is_none());
        assert!(systempaths_shape_error(true, false, &[], "podman", "none", true, false).is_none());
        assert!(
            systempaths_shape_error(true, false, &[], "podman", "none", false, false).is_none()
        );
        for (d, k, n, h, why) in [
            (
                &[][..],
                "host",
                "none",
                false,
                "systempaths-executor-unproven",
            ),
            (
                &[][..],
                "docker",
                "none",
                false,
                "systempaths-executor-unproven",
            ),
            (
                &[][..],
                "oci-runner",
                "none",
                false,
                "systempaths-executor-unproven",
            ),
            (
                &[][..],
                "podman",
                "egress",
                false,
                "systempaths-network-unproven",
            ),
            (
                &[][..],
                "podman",
                "host",
                false,
                "systempaths-network-unproven",
            ),
            (
                &[][..],
                "podman",
                "re-gateway",
                false,
                "systempaths-network-unproven",
            ),
            (
                &dev[..],
                "podman",
                "none",
                false,
                "systempaths-device-unproven",
            ),
            (
                &[][..],
                "podman",
                "none",
                true,
                "systempaths-runtime-service-unproven",
            ),
        ] {
            let e = systempaths_shape_error(true, false, d, k, n, false, h).unwrap();
            assert!(e.starts_with(why), "{why}: {e}");
        }
        // An old record carries no field and round-trips byte for
        // byte; the grant itself is recorded, or custody couldn't
        // tell the container farmd made from one it never would.
        assert!(
            systempaths_shape_error(true, true, &[], "podman", "none", true, false)
                .unwrap()
                .starts_with("systempaths-identity-unproven")
        );
        let mut r: Recorded = serde_json::from_str(r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#).unwrap();
        assert!(!r.executor.systempaths_unconfined);
        assert_eq!(
            serde_json::to_string(&r).unwrap(),
            r#"{"executor":{"kind":"podman","image":null,"binary":null,"pids":32,"storage_root":null}}"#
        );
        r.executor.systempaths_unconfined = true;
        assert!(serde_json::to_string(&r)
            .unwrap()
            .contains(r#""systempaths_unconfined":true"#));
    }

    #[test]
    fn graphics_reach_a_container_under_wsl_and_through_nvidias_description() {
        let root = std::env::temp_dir().join(format!("farmd-graphics-{}", std::process::id()));
        std::fs::create_dir_all(root.join("etc/cdi")).unwrap();
        let none = graphics_args(&root).unwrap_err();
        assert!(none.starts_with("graphics-not-reachable"), "{none}");
        // Another vendor's description is no NVIDIA card.
        std::fs::write(root.join("etc/cdi/other.yaml"), "kind: example.com/fpga").unwrap();
        assert!(graphics_args(&root).is_err());
        std::fs::write(root.join("etc/cdi/nvidia.yaml"), "kind: nvidia.com/gpu").unwrap();
        let linux = graphics_args(&root).unwrap();
        assert!(linux.contains(&"--device=nvidia.com/gpu=all".to_string()));
        std::fs::create_dir_all(root.join("dev")).unwrap();
        std::fs::write(root.join("dev/dxg"), "").unwrap();
        let wsl = graphics_args(&root).unwrap();
        assert!(wsl.contains(&"--device=/dev/dxg".to_string()));
        // Every folder of the computer that goes in is read-only.
        assert!(wsl
            .iter()
            .filter(|a| a.starts_with("--volume"))
            .all(|a| a.ends_with(":ro")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn identity_tmpdir_ancestry_refuses_by_name() {
        use std::os::unix::fs::PermissionsExt;
        // The fixture has to start somewhere whose own ancestry is
        // traversable, and the suite's private run root is mode 700
        // by design (#2383 private-run-tmpdir) -- that root is the
        // failure this probe exists to name, so it can't also be the
        // positive case. One small directory under /tmp, removed
        // below, is the whole exception.
        let base = Path::new("/tmp").join(format!(
            "farmd-identity-tmpdir-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir(&base).unwrap();
        let chmod = |p: &Path, mode: u32| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let mkdir = |p: &Path, mode: u32| {
            std::fs::create_dir(p).unwrap();
            chmod(p, mode);
        };
        chmod(&base, 0o755);
        let probe = |p: &Path| probe_identity_tmpdir(Some(p.as_os_str()));

        // Unset and empty are Podman's /tmp, and other-execute is the
        // whole requirement: crun opens one mountpoint by name from
        // inside the namespace, it doesn't list anything.
        let tmp = std::fs::canonicalize("/tmp").unwrap();
        assert_eq!(probe_identity_tmpdir(None).unwrap(), tmp);
        assert_eq!(
            probe_identity_tmpdir(Some(std::ffi::OsStr::new(""))).unwrap(),
            tmp
        );
        let open = base.join("open");
        mkdir(&open, 0o711);
        let inner = open.join("inner");
        mkdir(&inner, 0o711);
        assert_eq!(probe(&inner).unwrap(), inner);

        // The disposable proof's shape: a mode-700 ancestor, with
        // everything below it wide open. Keep-id passed there,
        // because the worker is mapped; an identity couldn't reach
        // Podman's intermediate mountpoint at all.
        let private = base.join("private");
        mkdir(&private, 0o700);
        let below = private.join("below");
        mkdir(&below, 0o755);
        let e = probe(&below).unwrap_err();
        assert!(
            e.starts_with("identity-tmpdir-ancestry:")
                && e.contains(&format!("{private:?} is mode 0700"))
                && e.contains("intermediate mountpoint"),
            "{e}"
        );
        // A symlink doesn't launder the ancestry, and where two
        // directories refuse, the probe names the first one the
        // kernel would meet rather than the nearer one.
        let alias = base.join("alias");
        std::os::unix::fs::symlink(&below, &alias).unwrap();
        let e = probe(&alias).unwrap_err();
        assert!(e.contains(&format!("{private:?} is mode 0700")), "{e}");
        chmod(&below, 0o700);
        let e = probe(&below).unwrap_err();
        assert!(
            e.contains(&format!("{private:?} is mode 0700"))
                && !e.contains(&format!("{below:?} is mode")),
            "{e}"
        );
        chmod(&private, 0o755);
        let e = probe(&below).unwrap_err();
        assert!(e.contains(&format!("{below:?} is mode 0700")), "{e}");

        // The rest of what Podman would have answered as a job
        // failure: a relative path (doctor, admission, and a Podman
        // spawned in the attempt work directory each resolve it
        // somewhere else), an absent or dangling one, a file, and a
        // directory the worker itself can't write the mountpoint in.
        let plain = base.join("plain");
        std::fs::write(&plain, "").unwrap();
        let dangling = base.join("dangling");
        std::os::unix::fs::symlink(base.join("absent"), &dangling).unwrap();
        for (p, why) in [
            (PathBuf::from("relative/tmp"), "is relative"),
            (base.join("absent"), "can't be resolved"),
            (dangling, "can't be resolved"),
            (plain, "isn't a directory"),
        ] {
            let e = probe(&p).unwrap_err();
            assert!(
                e.starts_with("identity-tmpdir-ancestry:") && e.contains(why),
                "{p:?}: {e}"
            );
        }
        // SAFETY: geteuid has no preconditions and cannot fail.
        if unsafe { libc::geteuid() } != 0 {
            let closed = base.join("closed");
            mkdir(&closed, 0o555);
            let e = probe(&closed).unwrap_err();
            assert!(
                e.starts_with("identity-tmpdir-ancestry:")
                    && e.contains("can't write its intermediate mountpoint"),
                "{e}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn empty_mounts_allow_scratch_and_cache_mounts_fail_closed() {
        validate_empty_mounts(&["/test".into(), "/scratch".into()]).unwrap();
        assert!(validate_empty_mounts(&["/etc".into()]).is_err());
        assert!(validate_empty_mounts(&["/scratch/".into()]).is_err());

        // Verify valid_cache_target rejects non-/cache paths and traversal.
        assert!(crate::shared::valid_cache_target("/cache/target"));
        assert!(crate::shared::valid_cache_target("/cache/kache/scheduler"));
        assert!(!crate::shared::valid_cache_target("/work"));
        assert!(!crate::shared::valid_cache_target("/cache/../work"));

        // Verify format_cache_mount_args rejects nested targets separated alphabetically by '-' or '.'
        // (e.g. ["/cache/a", "/cache/a-b", "/cache/a/b"]) as well as valid non-overlapping mounts.
        let base = std::env::temp_dir().join(format!("farmd-cache-overlap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let d1 = base.join("d1");
        let d2 = base.join("d2");
        let d3 = base.join("d3");
        std::fs::create_dir_all(&d1).unwrap();
        std::fs::create_dir_all(&d2).unwrap();
        std::fs::create_dir_all(&d3).unwrap();

        let ok = format_cache_mount_args(&[
            (d1.clone(), "/cache/a-b".into(), false),
            (d2.clone(), "/cache/a".into(), true),
        ])
        .unwrap();
        assert_eq!(ok.len(), 4);
        assert!(ok[1].ends_with(":/cache/a:rw"));
        assert!(ok[3].ends_with(":/cache/a-b:ro"));

        let nested_dash = format_cache_mount_args(&[
            (d1.clone(), "/cache/a".into(), false),
            (d2.clone(), "/cache/a-b".into(), false),
            (d3.clone(), "/cache/a/b".into(), false),
        ])
        .unwrap_err();
        assert!(nested_dash.contains("overlaps"), "{nested_dash}");

        let nested_dot = format_cache_mount_args(&[
            (d1, "/cache/a".into(), false),
            (d2, "/cache/a.b".into(), false),
            (d3, "/cache/a/b".into(), false),
        ])
        .unwrap_err();
        assert!(nested_dot.contains("overlaps"), "{nested_dot}");

        let _ = std::fs::remove_dir_all(&base);
    }
}
