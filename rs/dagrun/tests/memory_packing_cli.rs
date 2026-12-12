//! Modeled in-run memory packing (#1592): `--max-mem` bounds the footprint
//! of the steps actually running, instead of turning the worst reachable
//! set into one static active-step ceiling for the whole run.
//!
//! The fixture is a barrier, not a timing assertion. The 6-byte step and
//! both 2-byte steps each publish a marker and wait for all three markers,
//! so none can exit before all three are alive together. The 5-byte step
//! is dispatched second: it can pass only by starting after the 6-byte
//! step has finished, while the lighter steps behind it backfill.

use std::process::Command;

#[test]
fn max_mem_packs_running_caps_and_backfills_past_a_blocked_step() {
    let bin = env!("CARGO_BIN_EXE_dagrun");
    let dir = std::env::temp_dir().join(format!("dagrun_memory_packing_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let root = dir.to_string_lossy();
    // Dispatch order is heavy, blocked, light-a, light-b. At a 10-byte
    // budget the static worst-case ceiling is one step (6 + 5 does not
    // fit), but 6 + 2 + 2 does.
    let dag = format!(
        r#"{{
  "mem_cap_floor_bytes": 0,
  "outer_mem_safety_factor": 1.0,
  "steps": [
    {{"group": "pack", "job": "heavy", "priority": 40, "timeout": 20,
      "cpu_timeout": 60, "hint": {{"hard_mem_max_bytes": 6}},
      "cmd": "touch {root}/heavy-started; while [ ! -e {root}/light-a-started ] || [ ! -e {root}/light-b-started ]; do sleep 0.01; done; touch {root}/heavy-done"}},
    {{"group": "pack", "job": "blocked", "priority": 30, "timeout": 20,
      "cpu_timeout": 60, "hint": {{"hard_mem_max_bytes": 5}},
      "cmd": "[ -e {root}/heavy-done ] && touch {root}/blocked-after-heavy"}},
    {{"group": "pack", "job": "light-a", "priority": 20, "timeout": 20,
      "cpu_timeout": 60, "hint": {{"hard_mem_max_bytes": 2}},
      "cmd": "touch {root}/light-a-started; while [ ! -e {root}/heavy-started ] || [ ! -e {root}/light-b-started ]; do sleep 0.01; done"}},
    {{"group": "pack", "job": "light-b", "priority": 10, "timeout": 20,
      "cpu_timeout": 60, "hint": {{"hard_mem_max_bytes": 2}},
      "cmd": "touch {root}/light-b-started; while [ ! -e {root}/heavy-started ] || [ ! -e {root}/light-a-started ]; do sleep 0.01; done"}}
  ]
}}"#
    );
    let dag_path = dir.join("dag.json");
    std::fs::write(&dag_path, dag).unwrap();

    let mut command = Command::new(bin);
    // A fresh top-level run: the test process may itself sit below a
    // parent dagrun, whose delegation must not become this run's budget.
    for name in [
        "DAGRUN_IN_SCOPE",
        "DAGRUN_OUTER_RUN",
        "DAGRUN_DELEGATED_CGROUP",
        "DAGRUN_DELEGATED_UNBOXED",
        "DAGRUN_DIRECT_CGROUP",
        "DAGRUN_FORCE_SCOPE_ATTEMPT",
        "DAGRUN_SCOPE_UNIT",
        "DAGRUN_EXPECTED_OUTER_MEMORY_MAX_BYTES",
        "DAGRUN_EXPECTED_OUTER_CPU_COUNT",
        "DAGRUN_OUTER_MEMORY_MAX_BYTES",
        "DAGRUN_RESOURCE_CAPS_PATH",
    ] {
        command.env_remove(name);
    }
    let output = command
        .args([
            "run",
            "--dag",
            dag_path.to_str().unwrap(),
            "--max-steps",
            "4",
            "--max-cpus",
            "4",
            "--max-mem",
            "10",
            "--unsafe-no-cgroups",
            "--no-profile",
            "--no-profile-feedback",
        ])
        .env("DAGRUN_NO_STEP_LOGS", "1")
        .current_dir(&dir)
        .output()
        .expect("failed to spawn the built binary");
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    let blocked_after_heavy = dir.join("blocked-after-heavy").exists();
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(
        blocked_after_heavy,
        "the 5-byte step must not start beside the 6-byte step:\n{stdout}\n{stderr}"
    );
    assert!(
        stderr.contains(
            "--max-mem 10 -> modeled static ceiling 1 active steps \
             (worst-case 6 bytes fits budget 10 bytes); runtime memory \
             packing may exceed it within budget; base active-step \
             ceiling 4; final --max-steps 4"
        ),
        "the static count stays as the printed planning bound, but the \
         caller ceiling governs the run:\n{stderr}"
    );
    let wait = "[pack.blocked] WAIT memory: modeled footprint 11 bytes \
                (running caps 6 bytes + step cap 5 bytes, with \
                floor/safety) does not fit budget 10 bytes";
    assert_eq!(
        stdout.matches(wait).count(),
        1,
        "one named wait line for the blocked step:\n{stdout}"
    );
}
