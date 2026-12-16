//! Measure the outputs a step declares, for its profile row.
//!
//! One contract in both editions, because a cell whose meaning changes with the edition is not
//! history anyone can price from:
//!
//! * Containment applies to every file measured, not just the declared path. The declared path
//!   is resolved and must sit strictly inside the run's working directory, so a missing output,
//!   `.` itself, an escape through `..` and a symlink out all drop out. Directory symlinks
//!   found during the walk are never followed, which also ends symlink cycles; a file symlink
//!   counts only when its target resolves inside the root too.
//! * The walk is bounded. It is iterative, it gives up past [`MAX_OUTPUT_ENTRIES`] entries, and
//!   hashing runs under a timeout. Any error — an unreadable directory, a file that vanishes
//!   mid-walk, the entry cap — drops that output whole rather than recording a confident
//!   undercount or a zero. An existing empty directory is a real zero.
//! * Exactly one measured file gets a BLAKE3 digest from `b3sum` when that program is on PATH,
//!   exits zero in time, and prints a digest. Anything else leaves `blake3` null; the digest is
//!   never invented.
//! * The cell is compact JSON with sorted keys and unicode left alone, in declared order. No
//!   measured outputs means a blank cell, never `[]`.
//!
//! Declared inputs have no consumer yet: the loader and serializer carry them, and nothing
//! reads them. Sizes are recorded here, not learned from.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use dagrun_model::io::json_str;

use crate::model::Step;

/// Entries one output's walk may see before it gives up on that output.
pub const MAX_OUTPUT_ENTRIES: usize = 100_000;

/// How long one `b3sum` may take. The step has already finished, so hashing must not be the
/// thing a gate hangs on.
pub const B3SUM_TIMEOUT: Duration = Duration::from_secs(30);

/// The `data_outputs` cell for `step`, measured under `root`.
pub fn measure_outputs(step: &Step, root: &Path) -> String {
    measure_outputs_with(step, root, Some("b3sum"), MAX_OUTPUT_ENTRIES, B3SUM_TIMEOUT)
}

fn measure_outputs_with(
    step: &Step,
    root: &Path,
    b3sum: Option<&str>,
    max_entries: usize,
    hash_timeout: Duration,
) -> String {
    let Ok(root) = root.canonicalize() else {
        return String::new();
    };
    let mut rows = Vec::new();
    for item in &step.outputs {
        if item.path.is_empty() {
            continue;
        }
        let Some(files) = measured_files(&root, &item.path, max_entries) else {
            continue;
        };
        let digest = match (files.as_slice(), b3sum) {
            ([(path, _)], Some(program)) => blake3(path, program, hash_timeout),
            _ => None,
        };
        let bytes: u64 = files.iter().map(|(_, size)| size).sum();
        rows.push(format!(
            "{{\"blake3\":{},\"bytes\":{bytes},\"name\":{}}}",
            digest
                .as_deref()
                .map(json_str)
                .unwrap_or_else(|| "null".to_string()),
            json_str(&item.name)
        ));
    }
    if rows.is_empty() {
        String::new()
    } else {
        format!("[{}]", rows.join(","))
    }
}

/// `candidate` resolved, when it sits strictly inside `root`.
fn contained(root: &Path, candidate: &Path) -> Option<PathBuf> {
    let resolved = candidate.canonicalize().ok()?;
    (resolved != root && resolved.starts_with(root)).then_some(resolved)
}

/// Every regular file one output measures, or `None` to drop it whole.
fn measured_files(root: &Path, declared: &str, max_entries: usize) -> Option<Vec<(PathBuf, u64)>> {
    let target = contained(root, &root.join(declared))?;
    let target_stat = std::fs::symlink_metadata(&target).ok()?;
    if target_stat.is_file() {
        return Some(vec![(target, target_stat.len())]);
    }
    if !target_stat.is_dir() {
        return None;
    }
    let mut files = Vec::new();
    let mut entries = 0usize;
    let mut stack = vec![target];
    while let Some(directory) = stack.pop() {
        let children = std::fs::read_dir(&directory).ok()?;
        for child in children {
            let child = child.ok()?;
            entries += 1;
            if entries > max_entries {
                return None;
            }
            let path = child.path();
            let child_stat = std::fs::symlink_metadata(&path).ok()?;
            let kind = child_stat.file_type();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file() {
                files.push((path, child_stat.len()));
            } else if kind.is_symlink() {
                // Never descend through a link. A contained regular file is the one thing a
                // link may contribute; a directory, a broken or looping link, and an escape
                // contribute nothing.
                let Some(resolved) = contained(root, &path) else {
                    continue;
                };
                let resolved_stat = std::fs::symlink_metadata(&resolved).ok()?;
                if resolved_stat.is_file() {
                    files.push((resolved, resolved_stat.len()));
                }
            }
            // Sockets, fifos and devices are not data a transfer carries.
        }
    }
    Some(files)
}

/// One file's digest from `b3sum`, or `None` for every failure.
fn blake3(path: &Path, program: &str, timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .arg("--no-names")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    let mut stdout = String::new();
    child.stdout.as_mut()?.read_to_string(&mut stdout).ok()?;
    let digest = stdout.trim();
    (digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| digest.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DataItem;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn fixture(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "dagrun-data-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("root")).unwrap();
        dir
    }

    fn step(outputs: &[(&str, &str)]) -> Step {
        let mut step = dagrun_model::io::dag_from_json(
            r#"{"steps": [{"group": "g", "job": "j", "cmd": "true"}]}"#,
        )
        .unwrap()
        .steps
        .remove(0);
        step.outputs = outputs
            .iter()
            .map(|(name, path)| DataItem {
                name: (*name).to_string(),
                path: (*path).to_string(),
                expected_bytes: None,
                measured_bytes: None,
                blake3: None,
                producer: None,
            })
            .collect();
        step
    }

    fn measure(step: &Step, root: &Path) -> String {
        measure_outputs_with(step, root, None, MAX_OUTPUT_ENTRIES, B3SUM_TIMEOUT)
    }

    #[test]
    fn directory_symlinks_never_escape_or_cycle() {
        let dir = fixture("links");
        let root = dir.join("root");
        std::fs::create_dir_all(root.join("out/sub")).unwrap();
        std::fs::write(root.join("out/own"), [0u8; 10]).unwrap();
        std::fs::write(root.join("inside"), [0u8; 7]).unwrap();
        std::fs::write(dir.join("secret"), [0u8; 999]).unwrap();
        symlink("../inside", root.join("out/file-in")).unwrap();
        symlink("../../secret", root.join("out/file-out")).unwrap();
        symlink("../..", root.join("out/dir-out")).unwrap();
        symlink("..", root.join("out/sub/cycle")).unwrap();
        symlink("cycle", root.join("out/sub/loop")).unwrap();
        symlink("nowhere", root.join("out/broken")).unwrap();
        // Own file plus the contained file link; the secret never lands, and the
        // cycle back to the output itself cannot branch.
        assert_eq!(
            measure(&step(&[("héllo", "out")]), &root),
            "[{\"blake3\":null,\"bytes\":17,\"name\":\"héllo\"}]"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_root_empty_and_escapes_drop_out_but_an_empty_directory_is_zero() {
        let dir = fixture("drops");
        let root = dir.join("root");
        std::fs::create_dir(root.join("empty")).unwrap();
        std::fs::write(dir.join("secret"), [0u8; 5]).unwrap();
        symlink("../secret", root.join("link-out")).unwrap();
        let declared = step(&[
            ("missing", "missing"),
            ("root", "."),
            ("root-again", "empty/.."),
            ("blank", ""),
            ("escape", "../secret"),
            ("link", "link-out"),
            ("empty", "empty"),
        ]);
        assert_eq!(
            measure(&declared, &root),
            "[{\"blake3\":null,\"bytes\":0,\"name\":\"empty\"}]"
        );
        assert_eq!(measure(&step(&[("missing", "missing")]), &root), "");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_unreadable_or_over_cap_tree_drops_whole_instead_of_undercounting() {
        let dir = fixture("bounded");
        let root = dir.join("root");
        std::fs::create_dir_all(root.join("out/locked")).unwrap();
        std::fs::write(root.join("out/own"), [0u8; 3]).unwrap();
        std::fs::write(root.join("out/locked/hidden"), [0u8; 5]).unwrap();
        // Two entries are allowed and the tree has three.
        assert_eq!(
            measure_outputs_with(&step(&[("out", "out")]), &root, None, 2, B3SUM_TIMEOUT),
            ""
        );
        if unsafe { libc::geteuid() } != 0 {
            std::fs::set_permissions(
                root.join("out/locked"),
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
            assert_eq!(measure(&step(&[("out", "out")]), &root), "");
            std::fs::set_permissions(
                root.join("out/locked"),
                std::fs::Permissions::from_mode(0o700),
            )
            .unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hashing_needs_a_timed_zero_exit_and_a_real_digest() {
        let dir = fixture("hash");
        let root = dir.join("root");
        std::fs::write(root.join("bin"), [0u8; 123]).unwrap();
        let digest = "a".repeat(64);
        let program = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
            path.to_string_lossy().into_owned()
        };
        let hashed = |program: &str, timeout: Duration| {
            measure_outputs_with(
                &step(&[("bin", "bin")]),
                &root,
                Some(program),
                MAX_OUTPUT_ENTRIES,
                timeout,
            )
        };
        let good = program("good", &format!("printf '%s\\n' {digest}"));
        assert_eq!(
            hashed(&good, B3SUM_TIMEOUT),
            format!("[{{\"blake3\":\"{digest}\",\"bytes\":123,\"name\":\"bin\"}}]")
        );
        let unhashed = "[{\"blake3\":null,\"bytes\":123,\"name\":\"bin\"}]";
        let failing = program("failing", &format!("printf '%s\\n' {digest}; exit 3"));
        assert_eq!(hashed(&failing, B3SUM_TIMEOUT), unhashed);
        let garbage = program("garbage", "printf 'not-a-digest\\n'");
        assert_eq!(hashed(&garbage, B3SUM_TIMEOUT), unhashed);
        let slow = program("slow", "sleep 10");
        let started = Instant::now();
        assert_eq!(hashed(&slow, Duration::from_millis(50)), unhashed);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(hashed("dagrun-no-such-b3sum", B3SUM_TIMEOUT), unhashed);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
