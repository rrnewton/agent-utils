---
title: 'test-deep-path-sockets: Rust tests that bind sockets under the checkout fail in deep worktrees'
status: closed
priority: 2
issue_type: bug
assignee: mu-docreader
created_at: 2026-11-09T03:04:42.000000000+00:00
updated_at: 2026-12-13T10:54:18.091287519+00:00
closed_at: 2026-12-13T10:54:18.091287519+00:00
---

# Description

Found gating #1081 documents-relative-links from a nested subagent worktree (path prefix 161 bytes: `worktrees/slots/<slot>/.muse/worktrees/subagent-v2-<uuid>-<uuid>/`). Two Rust suites fail there and pass from a shallow checkout of the identical tree, because they place filesystem paths under the checkout/test working directory:

- `rust.agentctl.test`: thread 'chat_service::tests::the_wake_socket_is_named_by_the_absolute_path_that_a_prompt_prints' panicked at agentctl/src/chat_service.rs:19222:14: "a working directory shorter than 95 bytes" (1 of 2,422 cases). The wake socket's absolute path is bounded by the 107-byte socket-address limit, so any checkout deeper than ~95 bytes breaks this test by construction.
- `rust.chat-subscription.slack`: rescan tests (12 threads) panicked with `slack_configuration_invalid`: "diagnostics_log must be a nonempty single-line string of at most 256 bytes" — the test-built diagnostics_log path under the deep worktree exceeds the product's own 256-byte cap.

Both are real test bugs, not load: they fail deterministically in a deep checkout and pass in a shallow one (verified 2026-11-08: deep run red, shallow `gate.py --rerun` of the same tree green, 2,422/2,422 and 178/178). Nested worktrees are now the normal shape for subagent work, so any lane gating from one reads these as its own failures.

# Design

- Tests that bind Unix sockets or build config paths with byte caps should root them in a short temp dir (e.g. the system temp dir with a short prefix, as the chat wake socket itself already does at runtime under /dev/shm) instead of the checkout-relative working directory; where a test's subject IS the working-directory path (the wake-socket naming test), create the short working directory explicitly rather than asserting the harness provided one.
- Audit for siblings: other tests asserting on cwd length, socket paths under target/, or config path byte caps, in agentctl and chat-subscription crates first.

# Acceptance Criteria

- `rust.agentctl.test` and `rust.chat-subscription.slack` pass from a checkout nested at 160+ bytes (the subagent worktree shape), not only from shallow slots.
- No other gate step's verdict changes.

# Notes

[watermelon-full-preview] mu-docreader, thread 214. Found while gating #1081 documents-relative-links; the shallow-rerun evidence is in that landing's report.

## Resolution

[spacecraft-preview] The agentctl half was #1485 agentctl-wake-socket-test-cwd-length (afb52e98a): the wake test makes and enters its own short temp directory. This change is the Slack half. The rescan `scratch` and process `workspace` helpers now root in `std::env::temp_dir()` instead of `CARGO_TARGET_TMPDIR` under the checkout, so the paths they feed the plugin's 256-byte configuration cap no longer grow with checkout depth; the cap itself is unchanged. The process root is flattened, pid-bearing, and `0o700`, because concurrent runs share one temp directory and it holds an executable fake client. The other four `CARGO_TARGET_TMPDIR` roots in the crate (`directory.rs`, `outbound.rs`, and two in `bridge_wire.rs`) were audited and feed no capped path, so they stay; `warm.rs` already rooted in `temp_dir()`. Honouring `TMPDIR` keeps these in the short private run root, but a deliberately deep `TMPDIR` can still break them, as it breaks the wake and warm tests; that is not this issue.

Deep proof, exactly as run: a 200-byte checkout with the gate step's `--target <host> --target-dir rs/target/validation-tests` shape (so `CARGO_TARGET_TMPDIR` was 256 bytes) and a short 23-byte private `TMPDIR`, tests serial. Before the edit, `rate_limited_listing_logs_method_and_channel` and `plugin_process_commits_a_proven_position_only_after_the_events_before_it` both failed `slack_configuration_invalid` on the 256-byte cap (`diagnostics_log` and `cli_path`). After it, the same two passed, the whole `-p chat-subscription-slack` suite passed there (204 passed, 0 failed), and the agentctl wake case `the_wake_socket_is_named_by_the_absolute_path_that_a_prompt_prints` passed by name. The whole agentctl suite was not rerun in the deep tree.
