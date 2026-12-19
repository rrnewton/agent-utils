//! Dark bus-masking contract; no run enables it yet.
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
    SOCKETS
        .iter()
        .map(|x| format!("{runtime}/{x}"))
        .chain(SYSTEM.iter().map(|x| x.to_string()))
        .collect()
}
/// Apply mask in namespace.
pub fn apply_mask(runtime: &str) -> Result<(), String> {
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
    if info
        .lines()
        .filter_map(|l| l.split_whitespace().nth(4))
        .any(|p| p.starts_with(&format!("{runtime}/")))
    {
        return Err("bus-masking-bind".into());
    }
    apply_paths(&masked_paths(runtime))
}
fn apply_paths(paths: &[String]) -> Result<(), String> {
    for path in paths {
        use std::os::unix::fs::MetadataExt;
        for a in std::path::Path::new(path).ancestors().skip(1) {
            if std::fs::symlink_metadata(a)
                .map(|m| m.file_type().is_symlink())
                .unwrap_or(false)
                && a.as_os_str() != "/"
            {
                return Err(format!("bus-masking-alias: {path}"));
            }
        }
        let md =
            std::fs::symlink_metadata(path).map_err(|_| format!("bus-masking-absent: {path}"))?;
        if md.nlink() != 1 || md.file_type().is_symlink() {
            return Err(format!("bus-masking-alias: {path}"));
        }
        if !std::path::Path::new(&path).exists() {
            return Err(format!("bus-masking-absent: {path}"));
        }
        {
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
                return Err(format!("bus-masking-refused: {path}"));
            }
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
    #[test]
    fn real_sockets_masked() {
        if let Ok(root) = std::env::var("BUS_TEST_ROOT") {
            apply_paths(
                &SOCKETS
                    .iter()
                    .map(|x| format!("{root}/{x}"))
                    .collect::<Vec<_>>(),
            )
            .unwrap();
            for x in SOCKETS {
                assert!(
                    std::os::unix::net::UnixStream::connect(format!("{root}/{x}"))
                        .unwrap_err()
                        .contains("bus-masking-alias")
                );
            }
            return;
        }
        let root = std::env::temp_dir().join(format!("b{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("systemd")).unwrap();
        let _socks: Vec<_> = SOCKETS
            .iter()
            .map(|x| std::os::unix::net::UnixListener::bind(root.join(x)).unwrap())
            .collect();
        for x in SOCKETS {
            std::os::unix::net::UnixStream::connect(root.join(x)).unwrap();
        }
        let status = std::process::Command::new("unshare")
            .args([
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
            .env("BUS_TEST_ROOT", &root)
            .status()
            .unwrap();
        assert!(status.success());
        let _ = std::fs::remove_dir_all(&root);
    }
}
#[cfg(test)]
mod link_tests {
    use super::*;
    #[test]
    fn intermediate_symlink_refuses() {
        let root = std::env::temp_dir().join(format!("l{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("real/systemd")).unwrap();
        let _s: Vec<_> = SOCKETS
            .iter()
            .map(|x| std::os::unix::net::UnixListener::bind(root.join("real").join(x)).unwrap())
            .collect();
        std::os::unix::fs::symlink(root.join("real"), root.join("run")).unwrap();
        assert!(apply_paths(
            &SOCKETS
                .iter()
                .map(|x| format!("{}/run/{x}", root.display()))
                .collect::<Vec<_>>()
        )
        .unwrap_err()
        .contains("bus-masking-alias"));
        let _ = std::fs::remove_dir_all(&root);
    }
}
