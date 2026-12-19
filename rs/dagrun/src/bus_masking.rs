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
