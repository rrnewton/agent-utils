//! Report-only invocations leave GPU probing to the worker claim loop.

#![cfg(target_os = "linux")]

use serde_json::{json, Value};
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

#[test]
fn show_report_with_no_saved_report_never_starts_a_cuda_probe() {
    let dir = std::env::temp_dir().join(format!("farmd-worker-report-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let probe = dir.join("nvidia-smi");
    fs::write(
        &probe,
        "#!/bin/sh\n: > \"$FARMD_TEST_PROBE_MARKER\"\necho 'Sample GPU, 16384 MiB'\n",
    )
    .unwrap();
    fs::set_permissions(&probe, fs::Permissions::from_mode(0o755)).unwrap();
    let config = dir.join("worker.json");
    let state = dir.join("worker");
    let marker = dir.join("probe-ran");
    for cuda_probe in [
        json!({"enabled": false}),
        json!({"enabled": true}),
        json!({"enabled": true, "argv": [&probe]}),
    ] {
        fs::write(
            &config,
            json!({
                "state_dir": state, "slots": 1, "cpus": 1, "memory_bytes": 1073741824,
                "disk_bytes": 1073741824, "cuda_probe": cuda_probe,
                "profiles": {"test": {"argv": ["/bin/true"], "classes": ["ci"]}}
            })
            .to_string(),
        )
        .unwrap();
        assert!(!state.join("worker-report.json").exists());
        let out = Command::new(env!("CARGO_BIN_EXE_farmd"))
            .args(["adv", "worker", "--show-report", "--config"])
            .arg(&config)
            .env("PATH", &dir)
            .env("FARMD_TEST_PROBE_MARKER", &marker)
            .output()
            .unwrap();
        assert!(
            !marker.exists(),
            "show-report launched a configured or ambient GPU probe"
        );
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert!(report["sent_to_the_farm"]["os_label"].is_string());
        assert_ne!(report["sent_to_the_farm"]["gpu_model"], "Sample GPU");
    }
    fs::remove_dir_all(dir).unwrap();
}
