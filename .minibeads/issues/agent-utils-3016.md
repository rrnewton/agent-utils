---
title: 'chat-bridge-pid-wrap: SIGTERM chat tests signal the bridge, not its plugin supervisor, after PID wrap'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T02:49:10.734389543+00:00
updated_at: 2026-12-13T02:51:42.652777742+00:00
closed_at: 2026-12-13T02:51:42.652777612+00:00
---

# Description

[spacecraft-preview] Test-only flake in py/tests/test_agentctl_chat_launch_rust.py, distinct from the closed product bug #870 agentctl-service-slow-stop.

Fixture.bridge_processes() matches every /proc command line carrying 'chat run --bridge-state <state>'. The subscription plugin's atomic supervisor is a clone of chat run (#1061 chat-launch-outer-kill-leak), so it carries the same command line, masks every blockable signal, and never exits voluntarily. /proc enumeration is in PID order, so callers taking item zero normally get the bridge, whose PID is lower than its supervisor's. When PIDs wrap between the two spawns, the supervisor's PID is lower, item zero is the supervisor, and SIGTERM (masked) or SIGKILL goes to the wrong process: the bridge never records the stop the #870 tests assert on.

A scan is also not atomic: a supervisor created after the scan passed the bridge's PID can be the only match in that scan.

# Design

In bridge_processes(), drop every matched PID whose parent also matches the bridge command line, checking the parent directly so a non-atomic scan that missed the bridge still excludes its clones (and recovers the bridge). This protects every item-zero caller at once: the #870 SIGTERM tests, bridge-killed-first, and the outer-kill helper. No product change.

# Acceptance Criteria

- A durable unit test pins the wrapped case: supervisor PIDs far below their bridge's are excluded, with the launch gate and another state's bridge still excluded.
- A focused real SIGTERM chat-launch test passes.

# Notes

[spacecraft-preview] Resolution: _bridge_pids() in py/tests/test_agentctl_chat_launch_rust.py drops every matched PID whose parent also matches, checking parents directly so a non-atomic scan that missed the bridge recovers it before dropping clones; Fixture.bridge_processes() delegates to it, so all item-zero callers are covered. Evidence (wrappers RUSTC_WRAPPER/RUSTC_WORKSPACE_WRAPPER/CARGO_BUILD_RUSTC_WRAPPER/CARGO_BUILD_RUSTC_WORKSPACE_WRAPPER unset): the new wrapped-PID unit test plus the five real SIGTERM cases passed (6 passed in 39.11s); bridge-killed-first and outer-kill passed (2 passed in 17.38s); strict mypy on the file clean. The transient missed-bridge scan is handled by the direct parent check and is not separately unit-tested, because a static fake /proc cannot miss a process it contains.
