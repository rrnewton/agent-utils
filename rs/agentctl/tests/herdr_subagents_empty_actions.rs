//! Herdr commands route by command, as the main client has them:
//! pane send-text, pane run and tab close answer only by exit
//! status, so a zero exit with empty stdout is their success, while
//! reads and tab rename stay JSON and an empty read never proves
//! existence. The private headless launch cleanup close takes the
//! same action helper as the TUI case driven here, so it needs no
//! second binary.

#![cfg(target_os = "linux")]

use std::path::{Path, PathBuf};

use agentctl::foreign::lifecycle::{
    herdr_call, keeper_ensure_at, keeper_retire_at, kill_window, launch_herdr_tui_at,
};
use agentctl::foreign::registry::AgentRecord;

fn fake_base(test: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "agentctl-empty-actions-{}-{test}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn close_calls(base: &Path) -> Vec<String> {
    std::fs::read_to_string(base.join("calls.log"))
        .unwrap()
        .lines()
        .filter(|line| line.starts_with("tab close "))
        .map(str::to_owned)
        .collect()
}

#[test]
fn empty_stdout_actions_route_by_command() {
    use std::os::unix::fs::PermissionsExt as _;
    let base = fake_base("route");
    let fake = base.join("fake-herdr.sh");
    // One stateful fake: a marker makes the keeper tab appear only
    // after its create, tab creates dispatch by label, and every
    // argv is logged beside the fake.
    std::fs::write(
        &fake,
        r#"#!/bin/bash
dir=$(dirname "$0")
printf '%s\n' "$*" >> "$dir/calls.log"
case "$*" in
"workspace list") echo '{"result":{"workspaces":[{"label":"subagents","workspace_id":"wT"}]}}' ;;
"tab list --workspace wT")
  if [ -f "$dir/keeper-created" ]; then
    echo '{"result":{"tabs":[{"label":"subagents-status","tab_id":"wT:tkeeper"}]}}'
  else
    echo '{"result":{"tabs":[]}}'
  fi ;;
"tab create"*"--label subagents-status"*)
  : > "$dir/keeper-created"
  echo '{"result":{"tab":{"tab_id":"wT:tkeeper","active_pane_id":"wT:pkeeper"}}}' ;;
"tab create"*) echo '{"result":{"tab":{"tab_id":"wT:ttui"},"root_pane":{"pane_id":"wT:ptui"}}}' ;;
"pane send-text"*) ;;
"pane run"*) ;;
"tab rename"*) echo 'rename refused' >&2; exit 1 ;;
"tab get wT:ttui") echo '{"result":{"tab":{"tab_id":"wT:ttui"}}}' ;;
"tab get wT:tempty") ;;
"tab get wT:tgarbage") echo 'not json' ;;
"tab close wT:tkeeper") echo 'close refused on stdout'; exit 1 ;;
"tab close wT:tclose"|"tab close wT:ttui") ;;
*) echo "fake herdr: unsupported $*" >&2; exit 2 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    // HERDR_BIN is read from the process environment by the library;
    // this integration binary runs only this test, so setting it
    // here cannot race a sibling test.
    std::env::set_var("HERDR_BIN", &fake);
    std::env::remove_var("SUBAGENTS_HERDR_WORKSPACE");
    std::env::remove_var("SUBAGENTS_HERDR_TIMEOUT");

    let ensured = keeper_ensure_at(&base, 7);
    assert_eq!(ensured.code, 0, "keeper lines: {:?}", ensured.lines);
    assert_eq!(
        ensured.lines,
        ["[keeper] created wT:tkeeper pane=wT:pkeeper (status every 7s)"],
        "an empty send-text success must not warn"
    );

    kill_window(&AgentRecord {
        backend: "herdr".to_string(),
        tmux_target: "wT:tclose".to_string(),
        ..AgentRecord::default()
    });
    assert_eq!(
        close_calls(&base),
        ["tab close wT:tclose"],
        "an empty close is a success, so the short-id fallback never runs"
    );

    let cwd = base.to_string_lossy().into_owned();
    let error = launch_herdr_tui_at(
        &base,
        Path::new("/proc"),
        "worker-1",
        &cwd,
        None,
        None,
        Some(false),
    )
    .unwrap_err();
    assert_eq!(error.code, "herdr_api_failed", "launch error: {error:?}");
    assert!(
        error.message.contains("rename refused"),
        "launch error: {error:?}"
    );
    assert!(
        close_calls(&base)
            .iter()
            .any(|call| call.as_str() == "tab close wT:ttui"),
        "the empty cleanup close must have run"
    );

    for tab in ["wT:tempty", "wT:tgarbage"] {
        let error = herdr_call(&["tab", "get", tab], None).unwrap_err();
        assert_eq!(error.code, "herdr_api_invalid", "tab get {tab}: {error:?}");
    }

    // A refused action whose detail is on stdout only keeps it.
    let retired = keeper_retire_at(&base, false);
    assert_eq!(retired.code, 1, "keeper lines: {:?}", retired.lines);
    assert!(
        retired
            .lines
            .iter()
            .any(|line| line.contains("close refused on stdout")),
        "keeper lines: {:?}",
        retired.lines
    );
    let _ = std::fs::remove_dir_all(&base);
}
