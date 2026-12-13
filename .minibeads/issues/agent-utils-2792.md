---
title: 'test-fake-exe-etxtbsy: wrkslotsd audit and wrkviz summarize tests exec a fake executable while a concurrent fork holds its write fd'
status: open
priority: 2
issue_type: bug
labels:
- tests
- flake-triage
- wrkslots
- wrkviz
created_at: 2026-12-04T14:37:00-05:00
updated_at: 2026-12-13T13:15:51.000000000+00:00
---

# Description

Two Rust tests went red in one full gate (no load figures recorded for that run) with "Text file busy (os error 26)" (ETXTBSY), and both pass solo on the change's tree and on main:

- wrkslotsd `audit_state.rs:2632`, `a_live_git_reading_just_under_the_allowance_lets_the_command_finish`: "cannot execute Git: Text file busy (os error 26)".
- wrkviz `summarize_core.rs:3108`, `claude_backend_receives_each_callers_own_schema`: "could not start claude backend: Text file busy (os error 26)".

Both write a fake executable and exec it while a fork happening at the same moment in the same test process (another test thread spawning a child) still holds the write fd open in the child until it execs. Same class as #1114 and #1471. Under the hot-machine rule (owner, 2026-11-10: gating checks must be robust above 75% CPU), these are load-sensitive and must be fixed, not retried.

# Design

The fix removes the race instead of retrying around it: the written file is never executed while a test process may still hold it open for writing. Renaming a temporary file into place does not help, because a sibling forked while the write descriptor was open still holds the same inode until its own exec.

- Kind A (the test starts the script itself): start it through its interpreter (`/bin/sh script`, `python3 script`), so the written file is only read.
- Kind B (the test hands the path to product code that executes it): b1, write the file in a short-lived child process, so the test process never holds the write descriptor (a `cp` child for copied binaries); b2, a test-only lock keeping spawns and script writes apart; or b3, a logged retry ("ETXTBSY retry n" in the test output) as a last resort.

Grep the repository for every other fake-executable writer (Rust test support, Python test fixtures, shell stand-ins: a file written, given an executable mode, then run) and record each one's kind and fix in Notes. Change 1 fixes the two named tests; later changes take the rest by component.

# Acceptance Criteria

- Both named tests start their stand-in through its interpreter: wrkslotsd through the test-only `nested_git_seams::PROGRAM` seam as (`/bin/sh`, script), wrkviz as `["python3", script]`. Neither executes the file it wrote.
- A deterministic test, with no sleeps or wall-clock budgets, shows the race and the fix. A child holds the fresh script open for writing; executing the script directly fails with ETXTBSY (the old helper's way), and the interpreter form succeeds. A mutation that makes the helper execute the written file again turns it red.
- The issue's Notes list every other fake-executable writer the grep found, with its kind and planned fix, or out of scope with the reason.
- Both tests pass under a CPU-quota scope that reproduces load (the team's CPUQuota repro recipe).

# Notes

Found by the liaison in gate log 1796376874783131336-87cc009b while attributing #2759's run-B reds (12-04): solo reruns of both steps passed on the fix tree 25801545d (246/0, 26/0) and on main 50c0fc2c2 (261/0, 26/0). Until this lands, a re-gate red on exactly this ETXTBSY signature in either test goes to the liaison for a STEP-WAIVER decision citing this issue; any other red is real.

2026-12-04: in the head-to-head of #2759's custody runner against main's (paired rounds, the same code under test), round 5's custody arm alone went red here. The test was `audit_state.rs:2601`, `a_live_git_reading_at_the_allowance_refuses_the_command`, with "cannot execute Git: Text file busy (os error 26)" (custody run 1796425037948864295-df798c39 red; main run 1796425037947367606-e8261fa9 green, started 3 s apart). The attribution of the reds seen so far now points at #2759 (see its Notes). This issue stays open: a helper that writes a file and then executes it is fragile on its own, under any runner that forks from a test thread (the liaison, 2026-12-04). The fix is staffed (change 1: the two named tests, a deterministic race test, and a survey of every fake-executable writer).

## Survey of fake-executable writers (change 1, 2026-12-04, cl-flaketriage)

A read-only survey of the tree at 215e035ff found 184 files with 411 sites that write a script or a copied binary and give it an executable mode: 7 kind A, 15 A+B, 104 B, 1 PRODUCT and 57 NA. The two change-1 rows count as A: a seam or argv the test controls lets the interpreter form apply there.
Each file was classified by reading its sites, with a read-only helper agent, and I spot-checked the key rows. Each row is to be re-checked when its component's change is made.
- Kind A: the test starts the script itself. Fix: start it through its interpreter (`/bin/sh script`, `python3 script`), so the written file is never executed.
- Kind B: the test hands the path to product code that executes it. Fix: b1, write the file in a short-lived child process, so the test process never holds the write descriptor (a `cp` child for copied binaries); b2, a test-only lock keeping spawns and script writes apart; or b3, a logged retry ("ETXTBSY retry n") as a last resort. Renaming a temp file does not help, because a forked sibling holds the same inode.
- PRODUCT: runtime code that writes and runs a file; noted for a follow-up, out of this issue's test scope.
- NA: not a fake-executable writer (a directory mode, a shebang used for detection, a script never executed).

Change 1 fixes the two named tests (first two rows). The rest follow by component in later changes, ETXTBSY-heavy crates first (wrkslotsd, wrkviz, agentctl). Two silent ETXTBSY retries already in the code are marked "silent retry: to be made logged or replaced": `rs/dagrun/src/systemd_run.rs` (around line 43, up to 50 retries in the product's probe) and `rs/merge-queue/src/validate.rs` (lines 2039-2073, #1471's rename plus up to 5 retries). A silent retry hides exactly the evidence #2759 needs.

| Component | File | Sites | Kind | How the path is used | Plan |
|---|---|---|---|---|---|
| wrkslotsd | `rs/wrkslotsd/src/audit_state.rs` | 1 | A | stand_in_git via the test-only nested_git_seams::PROGRAM seam, which the test controls, so the interpreter form applies | change 1 |
| wrkviz | `rs/wrkviz/src/summarize_core.rs` | 1 | A | fake claude via run_claude_json's argv, which the test controls, so the interpreter form applies | change 1 |
| agent-queue | `rs/agent-queue/src/registry.rs` | 2 | NA | hook script written, never executed (registry listing test) | NA: hook file never executed |
| agent-teams | `rs/agent-teams/src/deliver.rs` | 1 | B | fake_cloudctl via AGENT_TEAMS_AGENTCLOUDCTL env (CLOUD_ENV_LOCK only serialises env) | b1 |
| agent-teams | `rs/agent-teams/src/proof.rs` | 6 | B | fake agentctl via AGENT_TEAMS_AGENTCTL env; 4 ctl stand-ins via probe_cloud_liveness_with(ctl) arg; 1 site find_on_path only (NA) | b1 |
| agent-teams | `rs/agent-teams/tests/model_harness.rs` | 2 | B | AGENT_TEAMS_SELF_BIN + AGENT_TEAMS_AGENTCTL env (FAKE_BIN_ENV_LOCK is env-only) | b1 |
| agent-teams | `rs/agent-teams/tests/relay_e2e.rs` | 6 | B | routes.d post_argv/list_argv (post/list/flaky/hang.sh) + tools --argv (possibly.sh) to the CLI | b1 (alt: argv lists could take /bin/sh first) |
| agent-usage | `rs/agent-usage/src/limits.rs` | 1 | B | fake sqlite3 passed as the sqlite arg of CodexLogIndex::update_with (seam fn) | b1 |
| agent-usage | `rs/agent-usage/tests/cli.rs` | 1 | B | Sandbox::script -> AGENT_USAGE_CURL / AGENT_USAGE_SQLITE3 / AGENT_USAGE_CODEX_BIN env | b1 |
| agentctl | `rs/agentctl/src/agent_watch_scale_tests.rs` | 1 | B | FAKE_HERDR passed through the HerdrClient::with_executable seam | b1 |
| agentctl | `rs/agentctl/src/chat_event_sink.rs` | 1 | B | fake_curl path set as sink config curl.executable; product runs Command::new(executable).args(arguments) | config takes executable+arguments: executable=/bin/sh, arguments=[script] (better than b1) |
| agentctl | `rs/agentctl/src/chat_runtime.rs` | 3 | B | relay script set as RelayChannelConfig.command argv[0]; the bridge runs it | command is an argv vec: use [/bin/sh, script] (better than b1) |
| agentctl | `rs/agentctl/src/chat_service.rs` | 2 | B | herdr_stand_in and silent_herdr_client go through the HerdrClient::with_executable seam | b1 |
| agentctl | `rs/agentctl/src/chat_service/reply_reminders.rs` | 2 | B | fake claude path given to the ClaudeAgents::new seam; the second site rewrites the script in place | b1 |
| agentctl | `rs/agentctl/src/client.rs` | 8 | B | FakeExecutable herdr and dialog herdr via with_executable, fake-muse via pretrust_muse_hooks_at; 4 grep sites + 3 python3 + 1 nonexistent-interpreter | b1 in FakeExecutable::set_response/set_script; EXECUTABLE_FIXTURE mutex covers only this module |
| agentctl | `rs/agentctl/src/client/tests/herdr_compatibility.rs` | 2 | B | python3 herdr written into the FakeExecutable root, run via HerdrClient::with_executable | b1 (reuse the FakeExecutable writer) |
| agentctl | `rs/agentctl/src/foreign/daemon.rs` | 1 | B | fake codex path in the CODEX_BIN env of the re-executed test-binary daemon child | b1 |
| agentctl | `rs/agentctl/src/headless/claude.rs` | 3 | NA | launcher scripts parsed, never executed | NA: launcher scripts parsed, never executed |
| agentctl | `rs/agentctl/src/headless/wrapper/tests.rs` | 1 | B | launcher.sh set as config.command[0]; the wrapper spawns it as the harness | command is argv and the launcher execs: [/bin/sh, launcher] keeps the chain; else b1 |
| agentctl | `rs/agentctl/src/inbox.rs` | 1 | B | fake agentcloudctl passed with the --agentcloudctl-bin flag to in-process cli::main | b1 |
| agentctl | `rs/agentctl/src/inbox/watch.rs` | 1 | B | executable() helper (about 10 calls): herdr/claude paths in Sources, plus query()/claude_sessions_by_pane program arg | b1 in the executable() helper |
| agentctl | `rs/agentctl/src/plugins.rs` | 1 | B | shebang backend script never spawned (NA); native_plugin fs::copy of /bin/sh or /bin/true as the manifest executable, then spawns it | b1 (copy in a child, e.g. cp) |
| agentctl | `rs/agentctl/src/profiles.rs` | 1 | B | HangingGit path in the TEST_IGNORE_CHECK thread-local git seam (also used by chat_service.rs) | b1 |
| agentctl | `rs/agentctl/src/restore.rs` | 1 | B | fake wrkslots path given to the bind_slot_owner(&SystemHost, path) seam | b1 |
| agentctl | `rs/agentctl/src/services/refresh.rs` | 1 | NA | operator rollback script, never executed | NA: operator rollback script, never executed |
| agentctl | `rs/agentctl/src/services/tests.rs` | 8 | NA | fake binaries; the fake Host intercepts every run | NA: fake binaries; the fake Host intercepts every run |
| agentctl | `rs/agentctl/src/services/turnover.rs` | 3 | PRODUCT | write_private 0o755 writes the global agentctl, then binary_commit runs global --version (extra: not a shebang match) | product path; out of scope for #2792's test fixes, note for a follow-up |
| agentctl | `rs/agentctl/src/skill_install.rs` | 1 | B | executable() helper: muse path to the install_muse_with seam; the planted PATH canary must never run | b1 in the executable() helper |
| agentctl | `rs/agentctl/src/stale_composer.rs` | 1 | B | FAKE_HERDR passed through the HerdrClient::with_executable seam | b1 |
| agentctl | `rs/agentctl/src/subagents.rs` | 2 | B | one site already uses write_executable (short-lived sh child); the other writes CloudTools.agentcloudctl with fs::write | b1 using the existing write_executable helper |
| agentctl | `rs/agentctl/src/subagents/cloud.rs` | 2 | B | fake agentcloudctl and agentterm passed through the CloudTools seam | b1 (reuse subagents.rs write_executable) |
| agentctl | `rs/agentctl/src/subagents/tests/headless_takeover.rs` | 1 | B | launcher path given to the manager.run_headless harness argument | b1 (the test needs the launcher run as given) |
| agentctl | `rs/agentctl/src/subagents/tests/hooks_trust.rs` | 2 | NA | hook file only listed, never run | NA: hook file only listed, never run |
| agentctl | `rs/agentctl/src/subagents/tests/restore.rs` | 1 | NA | hook file only listed, never run | NA: hook file only listed, never run |
| agentctl | `rs/agentctl/src/subagents/tests/revive.rs` | 4 | B | fake wrkslots path in the manager.revive_wrkslots_executable seam field | b1 (reuse write_executable) |
| agentctl | `rs/agentctl/src/tab_order.rs` | 1 | NA | shebang detection only, never executed | NA: shebang detection only, never executed |
| agentctl | `rs/agentctl/src/term.rs` | 3 | NA | shebang parsing and pinning, never executed | NA: shebang parsing and pinning, never executed |
| agentctl | `rs/agentctl/src/units.rs` | 1 | NA | launcher rendered into unit text only | NA: launcher rendered into unit text only |
| agentctl | `rs/agentctl/tests/chat_reply.rs` | 1 | B | fs::copy of /bin/sh as outbound_command.executable for the agentctl chat publish child (extra: not a shebang match) | b1 (cp in a child), or point at /bin/sh if a private copy is not required |
| agentctl | `rs/agentctl/tests/console_pty.rs` | 1 | B | fake claude in a PATH dir (bin/claude) for the agentctl binary child | b1 |
| agentctl | `rs/agentctl/tests/goal_bounds.rs` | 1 | B | stand-in herdr passed with the --herdr-bin flag to the agentctl child | b1 |
| agentctl | `rs/agentctl/tests/headless_turnover.rs` | 1 | B | fake claude in a PATH dir (bin/claude) for the agentctl binary child | b1 |
| agentctl | `rs/agentctl/tests/herdr_subagents_gate.rs` | 1 | B | fake codex in the CODEX_BIN env of the agentctl binary child | b1 |
| agentctl | `rs/agentctl/tests/herdr_subagents_tui_launch.rs` | 1 | B | HERDR_BIN env set in-process with std::env::set_var | b1 |
| agentctl | `rs/agentctl/tests/herdr_subagents_tui_read.rs` | 1 | B | HERDR_BIN env set in-process with std::env::set_var | b1 |
| agentctl | `rs/agentctl/tests/legacy_cloud_attribution.rs` | 2 | B | --herdr-bin flag, and agentcloudctl in a PATH dir, for the herdr-agent child | b1 in the install() helper |
| agentctl | `rs/agentctl/tests/service_stop.rs` | 2 | B | stand-in herdr passed with the --herdr-bin flag to agentctl watch/restore children | b1 |
| agentctl | `rs/agentctl/tests/services_reload_safe.rs` | 2 | B | fake systemctl passed with the --systemctl flag; snapshot bin/agentctl has no x bit, so it is not run | b1 |
| agentctl | `rs/agentctl/tests/status_requests.rs` | 1 | B | stand-in herdr passed with the --herdr-bin flag to the agentctl child | b1 |
| agentctl | `rs/agentctl/tests/team_manifest.rs` | 1 | B | stand-in herdr passed with the --herdr-bin flag to the agentctl child | b1 |
| agentctl | `rs/agentctl/tests/team_shepherd.rs` | 11 | B | --herdr-bin; muse/claude/codex in PATH fakebin; systemctl/systemd-run seam paths; escalation page argv | b1 in the install_executable() helper |
| agentctl | `rs/agentctl/tests/tmux_lifecycle.rs` | 3 | B | fake claude in AGENTCTL_CLAUDE_BIN env; fake-tui and fake-other typed into a tmux pane and run there (extra: not a shebang match) | b1 |
| chat-subscription-slack | `rs/chat-subscription-slack/tests/directory.rs` | 1 | B | fake slack-cli via --cli flag to the outbound binary; also fs::copy'd helper run as outbound_command.executable | b1 (copy the helper in a child too) |
| chat-subscription-slack | `rs/chat-subscription-slack/tests/process.rs` | 1 | B | fake slack-cli via plugin config cli_path and the --cli flag | b1 |
| chat-subscription-slack | `rs/chat-subscription-slack/tests/warm.rs` | 1 | B | fake slack-cli via --cli flag to the outbound worker/helper | b1 |
| claude-stream-session | `rs/claude-stream-session/tests/session.rs` | 1 | B | fake-claude via SessionConfig.program (Session::spawn) | b1 |
| cross | `cross/agentctl_differential.py` | 6 | B | AGENTCTL_MUSE_BIN target replaced by copyfile of python; --herdr-bin copy of fake-herdr; 3 registry dirs + hostile-PATH git decoy (must not run) are NA | b1 (copy via cp child); low risk: harness single-threaded, editions run in sequence |
| cross | `cross/agentctl_nested_records.py` | 1 | NA | registry directory mode | NA: registry directory mode |
| cross | `cross/differential.py` | 2 | B | guest script is a DAG step cmd that dagrun py+rs run through a shell; other site already run as 'bash script' (NA) | test owns the cmd string, so use interpreter form: cmd '/bin/sh <guest>'; ThreadPool only around runs |
| cross | `cross/herdr_agent_differential.py` | 4 | A+B | fake-herdr via --herdr-bin/<HERDR>; fake-muse-skills and fake-muse-runtime (python copy) via AGENTCTL_MUSE_BIN; host-CLI guard stubs in PATH dir; agentctl_differential also runs fake-herdr directly | b1 for writes (A use could be sys.executable fake-herdr); low risk: single-threaded |
| cross | `cross/herdr_differential.py` | 7 | B | fake git in PATH dirs (5 sites); herdr in fake-account .local/bin (one no-shebang, expects ENOEXEC); root dir + systemd-run decoy NA | b1; low risk (no threads found) |
| dagrun | `rs/dagrun/src/profile_capture.rs` | 4 | B | fake wprof as ToolPreflight binary (usable(kind,&fake)); the product spawns it | b1 |
| dagrun | `rs/dagrun/src/systemd_run.rs` | 1 | B | shim via probe_no_expand(program) arg; product already has an unlogged ETXTBSY retry | silent retry: to be made logged or replaced; b1 (then the product's silent retry can go or be logged) |
| dagrun | `rs/dagrun/tests/max_mem_outer_scope_smoke.rs` | 1 | B | systemd-run/systemctl recorders in a PATH dir for the dagrun binary | b1 |
| dagrun | `rs/dagrun/tests/scope_attempt_smoke.rs` | 2 | B | systemd-run shim in a PATH dir for the dagrun binary | b1 |
| dagrun | `rs/dagrun/tests/scope_reexec_expand_env.rs` | 1 | B | write_shim systemd-run/systemctl in a PATH dir | b1 |
| dagrun | `rs/dagrun/tests/sweep_target_time_smoke.rs` | 2 | NA | already run as "sh {probe}"; no chmod | NA: already runs through sh |
| dagrun | `rs/dagrun/tests/termination_attribution_smoke.rs` | 1 | NA | suite run as "bash suite.sh"; no chmod | NA: already runs through bash |
| gh-paced | `rs/gh-paced/tests/cli.rs` | 2 | B | FAKE_GH via GH_PACED_REAL_GH env (+gh-no-interpreter stand-in); fake editor via GH_EDITOR string run by fake gh | b1 |
| gh-paced | `rs/gh-paced/tests/gh_team.rs` | 1 | B | real-gh via GH_PACED_REAL_GH env (bin/gh is a symlink to the repo's gh-team) | b1 |
| herdr-run | `rs/herdr-run/src/client.rs` | 4 | B | executable() stand-ins run by product bounded_output via child PATH dir / direct path (exec semantics); 2 sites resolve-only (NA) | b1 (tests exec/ENOEXEC semantics; interpreter can't apply) |
| local-ci-hub | `rs/local-ci-hub/tests/publish_e2e.rs` | 1 | B | git shim in a PATH dir (process PATH set_var + child PATH) | b1 |
| local-ci-hub | `rs/local-ci-hub/tests/run_engine_e2e.rs` | 4 | NA | validate.sh run as "sh validate.sh"; fsmonitor/hook/lie.sh sentinels must never run | NA: interpreter form or never executed |
| merge-queue | `rs/merge-queue/src/validate.rs` | 3 | B | write_fake_dagrun (4 callers) via ValidatorConfig.dagrun; rename trick (useless) + unlogged retry in run_fake | silent retry: to be made logged or replaced; b1 (replaces rename + silent retry) |
| merge-queue | `rs/merge-queue/tests/cli_daemon_review.rs` | 2 | B | script() agentctl stand-ins via Notifier::new(vec![path]) argv | b1 |
| merge-queue | `rs/merge-queue/tests/cli_notify.rs` | 1 | B | fake agentctl via init --agentctl flag | b1 |
| merge-queue | `rs/merge-queue/tests/cli_notify_mode.rs` | 1 | B | fake agentctl via init --agentctl flag | b1 |
| merge-queue | `rs/merge-queue/tests/cli_precheck.rs` | 1 | B | fake agentctl via init --agentctl flag (precheck already "sh script") | b1 |
| merge-queue | `rs/merge-queue/tests/cli_serve.rs` | 1 | NA | cargo stand-in only checked by is_executable_file | NA: stand-in checked, never run |
| merge-queue | `rs/merge-queue/tests/cli_serve_sync.rs` | 1 | B | SLOW_GH stub via --gh flag (chmod via a chmod child) | b1 |
| merge-queue | `rs/merge-queue/tests/cli_stackgate.rs` | 1 | B | fake-dagrun via init --dagrun flag | b1 |
| merge-queue | `rs/merge-queue/tests/cli_submit_registry.rs` | 1 | B | fake agentctl via --agentctl flag (precheck already "sh script") | b1 |
| merge-queue | `rs/merge-queue/tests/cli_sync.rs` | 5 | B | gh stub via --gh flag (rewritten in place mid-test, 3 sites); fake agentctl via --agentctl | b1 (rewrites need the child writer too) |
| pr-landing-planner | `rs/pr-landing-planner/src/cli.rs` | 1 | B | fake gh per label via --gh-cmd flag (one program, in-process invoke) | b1 |
| py:agentctl | `py/agentctl/agent.py` | 1 | NA | private directory mode | NA: private directory mode |
| py:agentctl | `py/agentctl/foreign/tests/test_agent_runner.py` | 8 | B | CODEX_BIN/AGY_BIN env into agent_runner child (6); lib.CODEX_BIN monkeypatch seam, in-process (2) | b1 |
| py:agentctl | `py/agentctl/subagents.py` | 2 | NA | backup directory modes | NA: backup directory modes |
| py:dagrun | `py/dagrun/profile_capture.py` | 4 | NA | capture directory modes | NA: capture directory modes |
| py:herdr_run | `py/herdr_run/state.py` | 1 | NA | state directory mode | NA: state directory mode |
| py:local_ci_hub | `py/local_ci_hub/runner.py` | 2 | NA | state directory modes | NA: state directory modes |
| py:tests | `py/tests/adapter_cache.py` | 1 | B | in-process shutil.copyfile of the cached real adapter binary into rs/target; tests run it directly or as the edition path | b1: place the copy with a cp child (ELF, so the interpreter form can't apply) |
| py:tests | `py/tests/conftest.py` | 1 | NA | per-test lock dir mode 0o700 | NA: per-test lock dir mode 0o700 |
| py:tests | `py/tests/test_adapter_cache.py` | 2 | A | FakeBuild #!/bin/sh 'b' (placed by adapter_cache) run directly by _found_from; 2nd site is a tamper, never run | run as ['/bin/sh', b] ($0 stays the path, so self-location still works) |
| py:tests | `py/tests/test_agent_log_archive_fetcher.py` | 11 | A+B | PATH-dir fakes tmux/ssh/rsync/ssh-add/node-exec run by fetch_agent_logs; copy2'd fetch_agent_logs.sh run directly; 2 dir modes | A: ['bash', fetch_agent_logs.sh]; B: b1 |
| py:tests | `py/tests/test_agentctl_adopt.py` | 4 | NA | queue/inbox directory modes only | NA: queue/inbox directory modes only |
| py:tests | `py/tests/test_agentctl_chat_atomic.py` | 1 | NA | state directory modes only | NA: state directory modes only |
| py:tests | `py/tests/test_agentctl_chat_context_cli.py` | 1 | B | PATH-dir herdr stub for agentctl chat context (the test asserts it is never run) | b1 |
| py:tests | `py/tests/test_agentctl_chat_launch_rust.py` | 4 | B | PATH-dir fake herdr + codex; plugin backend = in-process copy of the real plugin binary (manifest executable); 1 dir | b1 (cp child for the binary copy) |
| py:tests | `py/tests/test_agentctl_client_launch.py` | 6 | A | in-process copies of /usr/bin/sleep and /bin/sleep run directly with Popen; 3 AGENTCTL_MUSE_BIN stand-ins never run (fake Runner) | b1-style: make the ELF copies with a cp child (no interpreter form) |
| py:tests | `py/tests/test_agentctl_lifecycle.py` | 6 | B | fake-wrkslots via AGENTCTL_WRKSLOTS_BIN env (revive); the other 5 sites are dir modes | b1 |
| py:tests | `py/tests/test_agentctl_registry_isolation.py` | 2 | NA | registry directory modes only | NA: registry directory modes only |
| py:tests | `py/tests/test_agentctl_repair_rust.py` | 2 | B | PATH-dir fake tmux for py and rust agentctl repair | b1 |
| py:tests | `py/tests/test_agentctl_restore_drill.py` | 4 | B | herdr wrapper via --herdr-bin; liveness.py via wrkslots --liveness-command; ELF fake from a cc child (already child-written); 1 dir | b1 for the wrapper and liveness.py |
| py:tests | `py/tests/test_agentctl_sessions.py` | 1 | B | fake wrkslots via AGENTCTL_WRKSLOTS_BIN env | b1 |
| py:tests | `py/tests/test_agentctl_skill_install.py` | 1 | A+B | scripts passed as argv to skill_install._run_muse_installer; one PATH-dir muse stub asserted never run | A: argv ['/bin/sh', script]; B stub: b1 |
| py:tests | `py/tests/test_case_timings.py` | 1 | B | fake cargo as argv after -- to scripts/case_timings.py run-cargo; fake test binaries via the artifact executable field | b1 |
| py:tests | `py/tests/test_cli.py` | 1 | B | PATH-dir systemd-run/systemctl shims for the dagrun re-exec | b1 |
| py:tests | `py/tests/test_cpuset_allocator.py` | 1 | B | path argument to dagrun systemd_run.probe_no_expand | b1 |
| py:tests | `py/tests/test_cross_env_is_hermetic.py` | 9 | B | git core.fsmonitor/upload-pack helper run by real git (positive control); PATH/--herdr-bin/env stubs asserted never run; 2 dirs | b1 |
| py:tests | `py/tests/test_editions.py` | 1 | A+B | copy2'd engine-resolver run directly via the tick-hub symlink; resolver execs the rs/bin stub by repo layout | A: ['bash', common/bin/tick-hub]; B: b1 |
| py:tests | `py/tests/test_engine_resolver_default.py` | 2 | A+B | copy2'd resolver run directly via tool symlink; rs/bin stub run by the resolver; 2nd site drops the x bit | A: bash common/bin/TOOL; B: b1 |
| py:tests | `py/tests/test_engine_resolver_local_ci_hub_optin.py` | 1 | A+B | copy2'd resolver run directly; rs/bin stub run by the resolver (repo layout) | A: bash common/bin/TOOL; B: b1 |
| py:tests | `py/tests/test_engine_resolver_real_python.py` | 3 | A+B | copy2'd resolver run directly; fake interpreter via AGENT_UTILS_PYTHON env; 2 cache dir modes | A: bash common/bin/TOOL; B: b1 |
| py:tests | `py/tests/test_engine_resolver_source_pin.py` | 2 | A+B | copy2'd resolver/cargo-runner run directly and by layout; cargo/git/cp wrappers on PATH; RUSTC env wrapper | A: bash common/bin/tick-hub; B: b1 |
| py:tests | `py/tests/test_engine_resolver_wrkslots_optin.py` | 1 | A+B | copy2'd resolver run directly; rs wrkslotsd and soak stubs run by the resolver (layout) | A: bash common/bin/TOOL; B: b1 |
| py:tests | `py/tests/test_engine_resolver_wrkviz_optin.py` | 1 | A+B | copy2'd resolver run directly; rs wrkvizd stub run by the resolver (layout) | A: bash common/bin/TOOL; B: b1 |
| py:tests | `py/tests/test_gate_admission.py` | 3 | B | path argument to gate._systemd_run_no_expand_args; PATH-dir systemctl stubs for gate.py | b1 |
| py:tests | `py/tests/test_gh_resolve.py` | 1 | A+B | resolve_gh runs a PATH-dir gh stand-in; the test runs the resolved gh-paced stand-in directly | A: [sys.executable, *command]; B: b1 |
| py:tests | `py/tests/test_herdr_agent.py` | 1 | NA | processed directory mode check | NA: processed directory mode check |
| py:tests | `py/tests/test_herdr_run_client.py` | 3 | B | no-shebang script path to bounded_control_command, expects ENOEXEC (ETXTBSY would fail it); 2 never run | b1 (the interpreter form would defeat the ENOEXEC check) |
| py:tests | `py/tests/test_herdr_run_runner.py` | 1 | NA | spool root directory mode | NA: spool root directory mode |
| py:tests | `py/tests/test_herdr_subagents.py` | 1 | NA | .agentctl directory mode | NA: .agentctl directory mode |
| py:tests | `py/tests/test_host_limits.py` | 1 | NA | state root directory mode | NA: state root directory mode |
| py:tests | `py/tests/test_local_ci_hub.py` | 1 | NA | host-state directory mode | NA: host-state directory mode |
| py:tests | `py/tests/test_private_tmp.py` | 1 | NA | python3 stub only found by shutil.which, never run | NA: python3 stub only found by shutil.which, never run |
| py:tests | `py/tests/test_profile_capture.py` | 1 | B | fake wprof path via the monkeypatched preflight_capture_tools seam; product capture threads spawn it | b1 |
| py:tests | `py/tests/test_rebase_delta_guard.py` | 2 | B | PATH-dir tool stand-ins; textconv converter via git config diff.collapse.textconv | b1 |
| py:tests | `py/tests/test_repo_dispatch_wiring.py` | 2 | NA | mode asserts on tracked launchers | NA: mode asserts on tracked launchers |
| py:tests | `py/tests/test_run_agent_prompt.py` | 1 | B | fake harness via --<harness>-command flag (shlex-split) and profile TOML command field (one absolute path) | flag: 'python3 script' command line; profile command: b1 |
| py:tests | `py/tests/test_run_parallel_limits.py` | 1 | B | PATH-dir fake systemd-run for cgroup.systemd_scope_available | b1 |
| py:tests | `py/tests/test_timeline_claude_backend.py` | 2 | A | fake claude/muse passed as claude_command/muse_command argv tuple to summarize_jobs | argv (sys.executable, script) |
| py:tests | `py/tests/test_timeline_github_metadata.py` | 2 | B | PATH-dir gh/gh-paced stand-ins for fetch_pull_request; GhApiTransport(gh=path) seam | b1 |
| py:tests | `py/tests/test_timeline_interrupts.py` | 1 | A | fake claude path as argv to the child harness, which passes it as the claude_command tuple | claude_command=(sys.executable, script) |
| py:tests | `py/tests/test_timeline_pipeline.py` | 1 | A+B | fake codex as codex_command tuple (A) and through the wrkviz --codex-command CLI flag (one path, B) | A: (sys.executable, script); B: b1 |
| py:tests | `py/tests/test_transcript_export.py` | 1 | A | test runs the ./timeline launcher that export_transcripts writes in-process (python3 shebang) | run [sys.executable, launcher, ...] |
| py:tests | `py/tests/test_wrkslots_soak.py` | 1 | A+B | copy2'd resolver/soak/shadow run directly via the wrkslots symlink; rs/bin/wrkslotsd stub run by layout | A: bash common/bin/wrkslots; B: b1 |
| py:tests | `py/tests/test_wrkviz_github_metadata_rust.py` | 1 | B | fake gh via AGENT_UTILS_GH env (the py and rs resolvers both split it as a command line) | AGENT_UTILS_GH='/bin/sh script'; else b1 |
| py:tests | `py/tests/test_wrkviz_refresh_rust.py` | 1 | B | fake gh via AGENT_UTILS_GH env (the py and rs resolvers both split it) | AGENT_UTILS_GH='/bin/sh script'; else b1 |
| py:tests | `py/tests/test_wrkviz_summarize_rust.py` | 1 | B | fake codex/claude/muse via wrkviz --X-command CLI flags (one executable, not split) | b1 |
| py:wrkslots | `py/wrkslots/cli.py` | 8 | NA | directory modes and mode checks | NA: directory modes and mode checks |
| py:wrkslots | `py/wrkslots/sandbox.py` | 1 | NA | directory mode | NA: directory mode |
| py:wrkslots | `py/wrkslots/tests/accept_coordinator_box.sh` | 2 | B | $BASE/wrkslots wrapper via AGENTCTL_WRKSLOTS_BIN; liveness.py NA (wrkslots runs .py via sys.executable) | none needed: single-threaded shell, no concurrent fork |
| py:wrkslots | `py/wrkslots/tests/accept_root_harness.sh` | 2 | NA | .py liveness via interpreter; probe run as 'sh probe' | NA: .py liveness via interpreter; probe run as 'sh probe' |
| py:wrkslots | `py/wrkslots/tests/e2e_coordinator_images.sh` | 1 | NA | liveness .py run via interpreter | NA: liveness .py run via interpreter |
| py:wrkslots | `py/wrkslots/tests/e2e_foreign_namespace.sh` | 1 | NA | liveness .py run via interpreter | NA: liveness .py run via interpreter |
| py:wrkslots | `py/wrkslots/tests/e2e_images.sh` | 1 | NA | liveness .py run via interpreter | NA: liveness .py run via interpreter |
| py:wrkslots | `py/wrkslots/tests/e2e_stress.py` | 1 | NA | liveness .py run via interpreter | NA: liveness .py run via interpreter |
| py:wrkslots | `py/wrkslots/tests/test_admin_tool_path.py` | 1 | B | btrfs stub in a _ADMIN_TOOL_FALLBACK_DIRS seam / PATH dir; in-process worktreesimage._run execs it | b1 |
| py:wrkslots | `py/wrkslots/tests/test_cache_plan_budget.py` | 1 | NA | directory mode restore | NA: directory mode restore |
| py:wrkslots | `py/wrkslots/tests/test_census_threads.py` | 1 | NA | fake /proc fd dir mode | NA: fake /proc fd dir mode |
| py:wrkslots | `py/wrkslots/tests/test_cli.py` | 3 | B | systemctl/sudo/systemd-escape in PATH dir; hostile git in PATH dir; 1 site refused, never run | b1 |
| py:wrkslots | `py/wrkslots/tests/test_create_text_rust.py` | 1 | NA | committed hook; slot copy written by git | NA: committed hook; slot copy written by git |
| py:wrkslots | `py/wrkslots/tests/test_direct_census_found_evidence.py` | 2 | NA | fake fd directory modes | NA: fake fd directory modes |
| py:wrkslots | `py/wrkslots/tests/test_eden_restart.py` | 1 | B | fake eden in PATH dir | b1 |
| py:wrkslots | `py/wrkslots/tests/test_git_stand_in.py` | 1 | B | real-git script path compiled into C stand-in (-DREAL_GIT), which execs it | b1 |
| py:wrkslots | `py/wrkslots/tests/test_lifecycle.py` | 39 | B | 10 B: pre-receive hook; git filter.clean (shell-run); with-proxy PATH dir; setup-hooks.sh via _run_one_setup_hook_installer; fake git PATH (3); ext:: transport; lsof seam. 29 NA: dirs, .py liveness, strings, never run | b1; the filter.clean site can use '/bin/sh <script>' in the filter config |
| py:wrkslots | `py/wrkslots/tests/test_network.py` | 4 | B | with-proxy and git wrappers in PATH dir; git-remote-https via PATH/GIT_EXEC_PATH; FLEET_REAL_GH env | b1 |
| py:wrkslots | `py/wrkslots/tests/test_ownerless_clone.py` | 3 | B | fake lsof path passed to _lsof_slot_use (seam); remote pre-receive hook (git); core.fsmonitor hook (git) | b1 |
| py:wrkslots | `py/wrkslots/tests/test_proc_status.py` | 4 | A+B | copies /bin/sleep bytes in-process, then runs it (ELF, exe must sit in slot); sudo stub in PATH dir for child wrkslots (expected unused); 2 dirs NA | A: copy via 'cp /bin/sleep' child (b1-style); B: b1 |
| py:wrkslots | `py/wrkslots/tests/test_recover_cache_write_rust.py` | 1 | NA | checkout directory mode | NA: checkout directory mode |
| py:wrkslots | `py/wrkslots/tests/test_release_frozen_rust.py` | 1 | NA | checkout directory mode | NA: checkout directory mode |
| py:wrkslots | `py/wrkslots/tests/test_remote_ssh.py` | 2 | B | fake ssh in PATH dir; shim as ssh_command, which becomes GIT_SSH_COMMAND | b1; the GIT_SSH_COMMAND site can pass 'sh <shim>' (shell-run) |
| py:wrkslots | `py/wrkslots/tests/test_remove_fenced_lock_scope.py` | 1 | NA | fenced directory mode restore | NA: fenced directory mode restore |
| py:wrkslots | `py/wrkslots/tests/test_sandbox_scope_fallback.py` | 1 | B | fake systemd-run in PATH dir (in-process sandbox probe) | b1 |
| py:wrkslots | `py/wrkslots/tests/test_slot_images.py` | 8 | B | fake-home .local/bin/tool in a box layer, run by a bash probe inside the box (2 sites); 6 NA: 3 .py liveness, 2 dirs, resize2fs decoy | b1 (the exec is what the probe checks) |
| py:wrkslots | `py/wrkslots/tests/test_transfer_owner_write_rust.py` | 1 | B | fake eden/sl/git in PATH dir, both editions | b1 |
| py:wrkslots | `py/wrkslots/tests/test_unit_proof_teardown.py` | 3 | NA | btrfs stub never run (run faked); dirs | NA: btrfs stub never run (run faked); dirs |
| py:wrkslots | `py/wrkslots/tests/test_yamlconfig.py` | 1 | NA | liveness .py run via interpreter | NA: liveness .py run via interpreter |
| py:wrkviz | `py/wrkviz/archive.py` | 1 | NA | writes archive tool; never executed | NA: writes archive tool; never executed |
| scripts | `scripts/agent-log-archive/fetch_agent_logs.py` | 1 | NA | destination directory mode | NA: destination directory mode |
| scripts | `scripts/check_rust_only.py` | 3 | A+B | --self-test: copy2 of engine-resolver run directly through common/bin symlink (A); rs/bin/tick-hub stub exec'd by engine-resolver (B); py/bin stubs never run | A: 'bash <symlink>' (keeps $0); B: b1; single-threaded |
| scripts | `scripts/check_rust_packages.py` | 1 | NA | extracts crate sources; not exec'd | NA: extracts crate sources; not exec'd |
| scripts | `scripts/check_standalone.py` | 1 | NA | unsure: copied liveness .py; py wrkslots runs .py via interpreter (NA only for the Python edition) | NA: copied liveness .py; py wrkslots runs .py via interpreter (NA only for the Python edition) |
| scripts | `scripts/private_tmp.py` | 1 | NA | base directory mode | NA: base directory mode |
| site | `site/demos/vibe-talk/record_demo.py` | 1 | NA | run directory mode | NA: run directory mode |
| vibe-talk | `vibe-talk/scripts/local_clone.py` | 1 | NA | work directory mode | NA: work directory mode |
| vibe-talk | `vibe-talk/scripts/test-run-sh.sh` | 1 | B | fake-engine via ENGINE_FOR_RUN env, exec'd by run.sh; written by a cat child | none needed: single-threaded shell, file already written in a child |
| vibe-talk | `vibe-talk/src/documents.rs` | 1 | B | fake_helper gh stand-ins via TokenSource helper argv/HelperFallbacks paths; product reads script bytes | b1 (product reads the script file, so must be the path) |
| vibe-talk | `vibe-talk/src/render/highlight.rs` | 1 | NA | shebang text in a highlight test | NA: highlight test string only |
| vibe-talk | `vibe-talk/tests/documents.rs` | 1 | B | gh-good fallback helper via TokenSource::command_with_fallbacks | b1 |
| vibe-talk | `vibe-talk/tests/search_reach_server_browser.py` | 1 | NA | temp directory mode | NA: temp directory mode |
| vibe-talk | `vibe-talk/tests/thread_layout_server_browser.py` | 1 | NA | corner directory mode | NA: corner directory mode |
| vibe-talk | `vibe-talk/tests/whole_threads_server_browser.py` | 1 | NA | temp directory mode | NA: temp directory mode |
| wrkslotsd | `rs/wrkslotsd/src/tests.rs` | 2 | B | fake-ssh via fetch_remote ssh_command -> GIT_SSH_COMMAND; liveness.py site never run (NA) | b1 |

Limits of change 1's evidence (from its cold review): the new race test proves the race and the interpreter route in isolation, not through `Seams::install` and `nested_git_run`. A regression that passed the bare script path to the seam again would be caught only by the flake itself; a test through the seam is an optional follow-up. The ETXTBSY assertion relies on the kernel's text-busy check on exec, which these hosts have.

## Change 2: wrkslotsd (2026-12-04, cl-flaketriage)

The survey's wrkslotsd row (`rs/wrkslotsd/src/tests.rs`, listed as B, plan b1) is fixed as kind A: the test chooses the GIT_SSH_COMMAND string, so `fetch_remote_really_uses_the_declared_ssh_command` now passes `sh '<shim>'` and no longer makes the shim executable. The second site in that row, the liveness `.py`, is never run and stays NA. Product code is unchanged.

During the fetch, a child holds the shim open for writing, as a forked sibling would. Unlike change 1's race test, this check goes through the product path: `fetch_remote` sets GIT_SSH_COMMAND and Git runs it.

Evidence, one small run with each test in its own user scope, load1 167 to 197:
- The test passes 3 of 3 plain and 3 of 3 at CPUQuota=25%.
- Main's form (shebang, chmod, the bare path), with the held writer kept, is RED: "fatal: cannot exec '<scratch>/fake-ssh': Text file busy". After restoring, the test passes again.
- The wrkslotsd lib suite: 261 passed, 3 ignored, 1 failed. The failure is `validation_exclusion::tests::trusted_root_uses_configured_candidate_on_same_filesystem`, which needs a root-owned sticky parent on the same filesystem and finds none under my scratch TMPDIR. It is the same environment red as in change 1's local run; it passed in change 1's gate.
- Clippy on wrkslotsd (all targets, warnings denied) is clean. `cargo fmt --check` wanted rustfmt's own layout for the shim write, applied as printed.

## Change 2 gate: first result FLAKY (2026-12-05, cl-flaketriage)

The first full gate on c510f825e (run 1796441675508259190-4e38eac7, 67 steps) failed one step: `python-lifecycle.host.shard-1`, 1 failed, 98 passed. The failure was `test_bounded_lsof_reports_installed_binary_file_and_alias_matches`, "privileged read-only census exceeded 21.9997s", at step load1 146 to 190. It is counted as FLAKY. The test is Python wrkslots running lsof under a real 22 s budget, and change 2 touches only Rust test code. Tracked as #2806.

A one-step rerun of that step on c510f825e was planned, but it was not run. The same test failed the same way on an unrelated head, b0d212762 (#2804, which touches no wrkslots file): in its gate 1796444554703032682-091eccd2 and alone in its rerun 1796447066474548401-421dc0f5. The liaison waived the step for both heads instead (STEP-WAIVER c510f825 and b0d21276, `python-lifecycle.host.shard-1`). Change 2 landed as 6958340b3 (three commits, ec66a51d9 to 6958340b3). The test file and this issue file are byte-identical to the gated c510f825e. The case is being quarantined under #1267. This section records the first result as it was; no later green replaces it.

## Change 3: the agentctl argument-list rows (2026-12-13)

[spacecraft-preview] The three survey rows where the test controls an executable plus arguments or a whole argument list now name `/bin/sh` first, so no test executes a file it just wrote. Each written script loses its shebang and its executable bit (mode 0600), so a bare path would fail at once with a permission error and every success test is a direct proof that the interpreter read it. No product code changed, and no new holder test was added, because change 1 already pins the kernel race with a held writer.

- `rs/agentctl/src/chat_event_sink.rs`: one test helper returns the fake `curl` settings as `json!({"executable": "/bin/sh", "arguments": [script]})`, used by `configure` and by both sinks in the two-sink test. The `json!` form also stops a path being pasted raw into JSON. Standard input, exit status and standard output are the same, the curl words are still the script's ignored positional words, and the token stays on standard input.
- `rs/agentctl/src/chat_runtime.rs`: one `shell_script_command` helper beside `copied_shell` serves all five `RelayChannelConfig` lists. The survey counted three sites, because the receipt relay test landed after it was taken; that test and the validation-only second list in the failure test are included, so four written relay scripts and five lists are covered. With `/bin/sh` first, `$@` is still the relay words, so the `--peer-sender` assertion still judges the product. The failure test no longer passes when the script never starts: it pins the one alarm detail as `relay command exit 3: boom`.
- `rs/agentctl/src/headless/wrapper/tests.rs`: `use_exec_launcher` names `/bin/sh` and the launcher path. The export, the sleep and the `exec` line keep their substance, in the same process a shebang exec already ran, so both pin tests still judge the post-exec harness and not the launcher.

The copied outbound helper in the receipt test needs no fix and is unchanged at mode 0700. It must be owned by this user, and product code copies its bytes into a sealed memfd and runs that image. So the written copy is read, never executed, and it has no ETXTBSY race; pointing it at `/bin/sh` would break the owner rule.

This issue stays open. Still open are the about 31 one-path agentctl rows, which need a child-written file or a copied binary, the other components in the survey, and the product services-turnover note, which stays out of this issue's test scope.

Evidence here is limited: a validation gate was running on this host, so no Cargo, clippy or `make validate` ran for this change and the focused Rust tests are unrun in this commit. They are `chat_event_sink::tests`, `relay_receipt_posts_carry_the_agentctl_tag`, `relay_posts_are_dispatched_never_typed_and_owner_posts_in_relay_channels_are_refused`, `relay_dispatch_is_at_most_once_per_message_id_and_receipts_are_not_refed`, `relay_failure_blocks_cursor_then_alarms_and_strangers_dispatch`, and the two `an_execing_launcher` tests. Rustfmt on the three edited Rust files, client-names, confidential-names, issue-parse, issue-numbers and the diff check were clean. A static and shell probe found no 0755 test script in `chat_runtime.rs` or the wrapper tests and no fake curl at 0700, counted five relay helper lists and four 0600 relay scripts, rendered both sink settings literals to valid JSON, and showed a 0600 script refused bare but read by `/bin/sh` with its positional words, its exit 3 and `boom`, and its export and `exec` chain intact. That probe is not the Rust tests.
