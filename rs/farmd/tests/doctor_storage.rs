//! `doctor --config` storage lines through the real binary (#3065
//! passive-worker-tiers, slice 1), and bare doctor pinned byte for
//! byte: the lines are a config's tiers, so without a config there
//! is nothing new to say. The arithmetic boundaries are unit
//! fixtures in `doctor_storage`; here the host profile keeps the
//! run free of any runtime, and no number is priced against the
//! host filesystem's free space.

// Not on Windows: `doctor` refuses by name on Windows, where there's no worker to inspect.
#![cfg(not(windows))]

use serde_json::json;
use std::path::PathBuf;
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_farmd");

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "farmd-doctor-storage-cli-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn doctor(dir: &std::path::Path, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(BIN)
        .arg("doctor")
        .args(args)
        // An empty PATH directory: host only, whatever runtimes the
        // box running the suite happens to carry.
        .env("PATH", dir)
        .env_remove("CONTAINER_HOST")
        .env_remove("CONTAINER_CONNECTION")
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8(out.stdout).unwrap(),
        String::from_utf8(out.stderr).unwrap(),
    )
}

#[test]
fn bare_doctor_is_byte_identical() {
    let dir = scratch("bare");
    let (ok, stdout, stderr) = doctor(&dir, &[]);
    assert!(ok, "{stdout}{stderr}");
    assert_eq!(stderr, "");
    assert_eq!(
        stdout,
        "host: executor host\n  host processes, proven process group recorded for a successor when ungoverned (setsid descendants and the no-successor window survive it); Unix sockets only (seccomp); cpuset off; accident boundary, trusted code only\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn config_doctor_names_missing_tiers_without_creating_or_failing() {
    let dir = scratch("config");
    let state = dir.join("absent").join("state");
    let cfg = dir.join("w.json");
    std::fs::write(
        &cfg,
        json!({
            "state_dir": state, "slots": 1, "cpus": 4,
            "memory_bytes": 512 * 1024 * 1024u64, "disk_bytes": 1000,
            "bundle_cache_bytes": 400,
            "profiles": {"h": {"argv": ["/bin/true"], "classes": ["ci"]}}})
        .to_string(),
    )
    .unwrap();
    let (ok, stdout, stderr) = doctor(&dir, &["--config", cfg.to_str().unwrap()]);
    assert!(ok, "a missing tier failed doctor:\n{stdout}{stderr}");
    for want in [
        "storage state_dir:",
        "storage bundles:",
        "storage attempts:",
        "missing (filesystem of nearest existing ancestor",
        "st_dev=",
        "capacity_bytes=",
        "available_bytes=",
        "quota_bytes=400",
        "storage worst-case: ungoverned, no hard disk quota: declarations are accounting, retention is 20 directories of any size",
    ] {
        assert!(stdout.contains(want), "doctor missing {want:?}:\n{stdout}");
    }
    assert!(
        !stdout.contains("kache") && !stdout.contains("RUSTC_WRAPPER"),
        "{stdout}"
    );
    assert!(
        !dir.join("absent").exists(),
        "doctor created a tier:\n{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn storage_audit_is_read_only_and_names_no_role_as_usage() {
    let dir = scratch("audit-cli");
    // No role named is a usage error; a missing state is a finding.
    let out = Command::new(BIN)
        .args(["storage", "audit"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8(out.stderr)
        .unwrap()
        .contains("--state DIR, --config FILE, or both"),);
    let absent = dir.join("absent");
    let out = Command::new(BIN)
        .args(["storage", "audit", "--state", absent.to_str().unwrap()])
        .output()
        .unwrap();
    let stdout = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success(), "{stdout}");
    for want in [
        "storage audit: read-only, nothing created, mounted, locked, or contacted",
        "audit server blobs:",
        "missing",
        "audit server blob-roles:",
        "no token, identity, or credential content is read",
    ] {
        assert!(stdout.contains(want), "audit missing {want:?}:\n{stdout}");
    }
    assert!(!absent.exists(), "the audit created state:\n{stdout}");
    let out = Command::new(BIN)
        .args(["help", "storage"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8(out.stdout)
        .unwrap()
        .contains("farmd storage audit"),);
    let _ = std::fs::remove_dir_all(&dir);
}
