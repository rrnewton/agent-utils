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
    for path in masked_paths(runtime) {
        if std::path::Path::new(&path).exists() {
            let src = std::ffi::CString::new("/dev/null").unwrap();
            let dst = std::ffi::CString::new(path.clone()).map_err(|_| "bus-masking-path")?;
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
