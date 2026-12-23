//! Executable fakes for tests, written the way the other packages'
//! tests write theirs.

use std::path::Path;

/// Write an executable from a child process, never from this one: a
/// sibling test thread can fork while this process holds a fake open
/// for writing, and that child keeps the descriptor until it execs,
/// so a spawn the planner makes itself — which no test retry can
/// reach — fails with "Text file busy".
pub(crate) fn write_executable(path: &Path, text: &str) {
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut child = std::process::Command::new("/bin/sh")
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
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}
