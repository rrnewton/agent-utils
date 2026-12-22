//! Dark bus-masking contract; no run enables it yet.
//!
//! The mask binds /dev/null over five manager sockets inside a step's
//! mount namespace. It validates every path before mounting anything:
//! relevant mounts (points between a trusted base and a socket, or the
//! socket itself), symlink ancestors, hardlinks, and socket type. A leaf
//! that's already the parent run's /dev/null mask stays as it is, so
//! nested runs work, while unrelated submounts such as a container tmpfs
//! under the runtime don't refuse an ordinary host.
use std::os::unix::fs::{FileTypeExt, MetadataExt};

/// Contract version.
pub const VERSION: u64 = 1;
/// Runtime sockets.
pub const SOCKETS: [&str; 3] = ["bus", "systemd/private", "systemd/io.systemd.Manager"];
/// System sockets.
pub const SYSTEM: [&str; 2] = [
    "/run/dbus/system_bus_socket",
    "/run/systemd/io.systemd.Manager",
];
/// Masked paths.
pub fn masked_paths(runtime: &str) -> Vec<String> {
    let runtime = runtime.trim_end_matches('/');
    SOCKETS
        .iter()
        .map(|x| format!("{runtime}/{x}"))
        .chain(SYSTEM.iter().map(|x| x.to_string()))
        .collect()
}
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\' && i + 4 <= field.len() {
            if let Ok(s) = std::str::from_utf8(&field[i + 1..i + 4]) {
                if let Ok(n) = u8::from_str_radix(s, 8) {
                    out.push(n);
                    i += 4;
                    continue;
                }
            }
        }
        out.push(field[i]);
        i += 1;
    }
    out
}
/// (root, point, fstype), as bytes.
type Mount = (Vec<u8>, Vec<u8>, Vec<u8>);
fn mounts() -> Result<Vec<Mount>, String> {
    let raw =
        std::fs::read("/proc/self/mountinfo").map_err(|_| "bus-masking-mountinfo".to_string())?;
    parse_mounts(&raw)
}
fn parse_mounts(raw: &[u8]) -> Result<Vec<Mount>, String> {
    let mut out = Vec::new();
    for line in raw.split(|b| *b == b'\n').filter(|l| !l.is_empty()) {
        let sep = line
            .windows(3)
            .position(|w| w == b" - ")
            .ok_or("bus-masking-mountinfo")?;
        let fields: Vec<_> = line[..sep].split(|b| *b == b' ').collect();
        let fstype = line[sep + 3..]
            .split(|b| *b == b' ')
            .next()
            .filter(|x| !x.is_empty())
            .ok_or("bus-masking-mountinfo")?;
        if fields.len() < 5 {
            return Err("bus-masking-mountinfo".into());
        }
        out.push((unescape(fields[3]), unescape(fields[4]), fstype.to_vec()));
    }
    if !out.iter().any(|(_, point, _)| point == b"/") {
        return Err("bus-masking-mountinfo".into());
    }
    Ok(out)
}
fn contains(point: &[u8], path: &[u8]) -> bool {
    path == point
        || (path.len() > point.len()
            && &path[..point.len()] == point
            && (point.ends_with(b"/") || path[point.len()] == b'/'))
}
fn is_null(path: &str) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.file_type().is_char_device() && m.rdev() == libc::makedev(1, 3))
        .unwrap_or(false)
}
/// Apply mask in namespace.
pub fn apply_mask(runtime: &str) -> Result<(), String> {
    apply_mask_with(runtime, &SYSTEM, "/run")
}
pub(crate) fn apply_mask_with(
    runtime: &str,
    system: &[&str],
    system_base: &str,
) -> Result<(), String> {
    if runtime.is_empty() {
        return Err("bus-masking-runtime-absent".into());
    }
    let runtime = if runtime.trim_end_matches('/').is_empty() {
        "/"
    } else {
        runtime.trim_end_matches('/')
    };
    if !runtime.starts_with('/')
        || runtime
            .split('/')
            .skip(1)
            .any(|x| matches!(x, ".." | "." | ""))
    {
        return Err(format!("bus-masking-path: {runtime}"));
    }
    let runtime_base = if runtime.starts_with("/run/") {
        "/run".to_string()
    } else {
        std::path::Path::new(runtime)
            .parent()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/".into())
    };
    let mut targets: Vec<(String, String)> = SOCKETS
        .iter()
        .map(|x| (format!("{runtime}/{x}"), runtime_base.clone()))
        .collect();
    targets.extend(
        system
            .iter()
            .map(|x| (x.to_string(), system_base.to_string())),
    );
    let mounts = mounts()?;
    let mut todo = Vec::new();
    for (path, base) in &targets {
        let mut nested = false;
        for (root, point, fstype) in &mounts {
            if !contains(point, path.as_bytes()) || !contains(base.as_bytes(), point) {
                continue;
            }
            if point == base.as_bytes() {
                if fstype != b"tmpfs" || root != b"/" {
                    return Err(format!("bus-masking-bind: {path}"));
                }
                continue;
            }
            if point == runtime.as_bytes() {
                if fstype != b"tmpfs" || root != b"/" {
                    return Err(format!("bus-masking-bind: {path}"));
                }
                continue;
            }
            if point == path.as_bytes() && root == b"/null" && is_null(path) {
                nested = true;
                continue;
            }
            return Err(format!("bus-masking-bind: {path}"));
        }
        if nested {
            continue;
        }
        for a in std::path::Path::new(path).ancestors().skip(1) {
            if a.as_os_str() != "/"
                && std::fs::symlink_metadata(a)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
            {
                return Err(format!("bus-masking-alias: {path}"));
            }
        }
        let md =
            std::fs::symlink_metadata(path).map_err(|_| format!("bus-masking-absent: {path}"))?;
        if md.file_type().is_symlink() || md.nlink() != 1 {
            return Err(format!("bus-masking-alias: {path}"));
        }
        if !md.file_type().is_socket() {
            return Err(format!("bus-masking-type: {path}"));
        }
        todo.push(path.clone());
    }
    apply_paths(&todo)
}
fn apply_paths(paths: &[String]) -> Result<(), String> {
    for path in paths {
        let src = std::ffi::CString::new("/dev/null").unwrap();
        let dst = std::ffi::CString::new(path.as_str()).map_err(|_| "bus-masking-path")?;
        if unsafe {
            libc::mount(
                src.as_ptr(),
                dst.as_ptr(),
                std::ptr::null(),
                libc::MS_BIND,
                std::ptr::null(),
            )
        } != 0
        {
            return Err(format!(
                "bus-masking-refused: {path} ({})",
                std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
            ));
        }
    }
    Ok(())
}
/// Preflight refusal.
pub fn preflight(allow: bool, expected: u64) -> Option<&'static str> {
    if std::env::var("DAGRUN_BUS_MASKING").ok().as_deref() != Some("1") {
        return None;
    }
    if std::env::var_os("DAGRUN_DIRECT_CGROUP").is_some() {
        return Some("bus-masking-direct-cgroup");
    }
    if allow {
        return Some("bus-masking-cgroup-allowance");
    }
    if expected != VERSION {
        return Some("bus-masking-version-mismatch");
    }
    if std::env::var_os("XDG_RUNTIME_DIR").is_none() {
        return Some("bus-masking-runtime-absent");
    }
    None
}
#[cfg(test)]
mod tests {
    use super::*;
    fn tree(root: &std::path::Path) -> Vec<std::os::unix::net::UnixListener> {
        for d in ["r/systemd", "s/dbus", "s/systemd"] {
            std::fs::create_dir_all(root.join(d)).unwrap();
        }
        [
            "r/bus",
            "r/systemd/private",
            "r/systemd/io.systemd.Manager",
            "s/dbus/system_bus_socket",
            "s/systemd/io.systemd.Manager",
        ]
        .iter()
        .map(|x| std::os::unix::net::UnixListener::bind(root.join(x)).unwrap())
        .collect()
    }
    fn apply(root: &std::path::Path) -> Result<(), String> {
        let a = root.join("s/dbus/system_bus_socket").display().to_string();
        let b = root
            .join("s/systemd/io.systemd.Manager")
            .display()
            .to_string();
        apply_mask_with(
            &root.join("r").display().to_string(),
            &[&a, &b],
            &root.join("s").display().to_string(),
        )
    }
    #[test]
    fn real_sockets_masked() {
        if let Ok(root) = std::env::var("BUS_TEST_ROOT") {
            let root = std::path::Path::new(&root);
            std::fs::create_dir_all(root.join("r/libpod")).unwrap();
            // An unrelated tmpfs under the runtime must not refuse.
            let d = std::ffi::CString::new(root.join("r/libpod").display().to_string()).unwrap();
            assert_eq!(
                unsafe {
                    libc::mount(
                        c"tmpfs".as_ptr(),
                        d.as_ptr(),
                        c"tmpfs".as_ptr(),
                        0,
                        std::ptr::null(),
                    )
                },
                0
            );
            if let Ok(target) = std::env::var("BUS_TEST_BIND") {
                std::fs::create_dir_all(root.join("d")).unwrap();
                let src = std::ffi::CString::new(root.join("d").display().to_string()).unwrap();
                let dst = std::ffi::CString::new(root.join(&target).display().to_string()).unwrap();
                assert_eq!(
                    unsafe {
                        libc::mount(
                            src.as_ptr(),
                            dst.as_ptr(),
                            std::ptr::null(),
                            libc::MS_BIND,
                            std::ptr::null(),
                        )
                    },
                    0
                );
                let e = apply(root).unwrap_err();
                assert!(e.starts_with("bus-masking-bind:"), "{target}: {e}");
                return;
            }
            apply(root).unwrap();
            apply(root).unwrap(); // nested: parent's mask recognised
            for x in [
                "r/bus",
                "r/systemd/private",
                "r/systemd/io.systemd.Manager",
                "s/dbus/system_bus_socket",
                "s/systemd/io.systemd.Manager",
            ] {
                let p = root.join(x);
                assert!(is_null(&p.display().to_string()), "{x}");
                assert_eq!(
                    std::os::unix::net::UnixStream::connect(&p)
                        .unwrap_err()
                        .raw_os_error(),
                    Some(111)
                );
            }
            return;
        }
        let root = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("b{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _socks = tree(&root);
        for bind in [None, Some("r/systemd"), Some("s/dbus"), Some("s")] {
            let mut cmd = std::process::Command::new("unshare");
            cmd.args([
                "--user",
                "--map-root-user",
                "--mount",
                "--propagation",
                "slave",
            ])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "bus_masking::tests::real_sockets_masked",
                "--nocapture",
            ])
            .env("BUS_TEST_ROOT", &root);
            if let Some(bind) = bind {
                cmd.env("BUS_TEST_BIND", bind);
            }
            let status = cmd.status().unwrap();
            assert!(status.success(), "{bind:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
    #[test]
    fn intermediate_symlink_refuses() {
        let root = std::fs::canonicalize(std::env::temp_dir())
            .unwrap()
            .join(format!("l{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let _socks = tree(&root.join("real"));
        std::os::unix::fs::symlink(root.join("real/r"), root.join("link")).unwrap();
        let a = root
            .join("real/s/dbus/system_bus_socket")
            .display()
            .to_string();
        let b = root
            .join("real/s/systemd/io.systemd.Manager")
            .display()
            .to_string();
        let e = apply_mask_with(
            &root.join("link").display().to_string(),
            &[&a, &b],
            &root.join("real/s").display().to_string(),
        )
        .unwrap_err();
        assert!(e.starts_with("bus-masking-alias:"), "{e}");
        assert_eq!(apply_mask("").unwrap_err(), "bus-masking-runtime-absent");
        for bad in ["/run//user", "/run/../run", "/run/./user"] {
            assert!(
                apply_mask(bad)
                    .unwrap_err()
                    .starts_with("bus-masking-path:"),
                "{bad}"
            );
        }
        assert_eq!(parse_mounts(b"").unwrap_err(), "bus-masking-mountinfo");
        assert_eq!(
            parse_mounts(b"1 0 0:1 / /x rw - tmpfs t rw\n").unwrap_err(),
            "bus-masking-mountinfo"
        );
        for raw in [
            &b"1 0 0:1 / / rw - tmpfs t rw
garbage
"[..],
            b"1 0 0:1 / / rw - tmpfs t rw
1 0 / / rw - 
",
            b"1 0 0:1 / / rw - tmpfs t rw
1 0 0:1 / - tmpfs t rw
",
        ] {
            assert_eq!(parse_mounts(raw).unwrap_err(), "bus-masking-mountinfo");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
