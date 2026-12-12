---
title: 'chat-wake-socket-long-state-path: the Python chat runner dies with AF_UNIX path too long when its state directory path is long, where the Rust runner runs on without the wake socket'
status: closed
priority: 3
issue_type: bug
assignee: cl-flaketriage
labels:
- agentctl
- chat
created_at: 2026-12-03T18:03:00-05:00
updated_at: 2026-12-03T18:03:00-05:00
---

# Description

The Python chat runner's `agentctl.chat_runtime._LocalWakePump` binds `<state>/.wake.sock`, the datagram socket through which `chat reply` (`agentctl.chat._wake_reply_owner`) wakes the running owner after it stores a reply. A Unix socket address holds at most 107 bytes of path. When the state directory's path pushes the socket past that, `socket.bind` raises `OSError: AF_UNIX path too long` inside `_Runtime.__init__`. `_run_bridge` then exits at start with a traceback instead of a named refusal.

Found during #2746's evidence runs. Under a long local `--basetemp`, the bridge of `test_sigterm_stops_real_event_adapter_and_descendant_and_releases_owner` exited before its adapter wrote a pid file. That test asserts on the pid file before it reads the bridge's stderr, so it showed only `assert pidfile.exists()`.

The Rust edition already handles this. In `rs/agentctl/src/chat_service.rs`:
- `reply_wake_socket` refuses an absolute socket path over 107 bytes (`MAX_SOCKET_PATH_BYTES`).
- `ReplyWakeListener::start` logs the path and the reason and runs on without the listener. Replies that `chat reply` stores then go out at the next reconciliation, or when the agent goes idle.
- A test pins the line: the service listens in a 96-byte state directory and does not in a 97-byte one.

The Python edition has neither the check nor the test. It also binds the path as given, while Rust uses the absolute path.

The bug is latent. Default state directories are far shorter, and gate shards use short basetemps (#2383).

# Design

- Match the Rust edition. Before binding, take the socket's absolute path. Past 107 bytes, log one line naming the path and the limit, and run without the local wake pump, so stored replies go out at the next reconciliation. Bind at that absolute path. `chat reply` already sends best-effort and ignores a missing socket.
- A named refusal at chat init or run is the alternative. Moving the socket to a short path keyed by the state directory would have to change both editions together, since either edition's `chat reply` must reach either edition's runner.
- A socket path that fits is unchanged.

# Acceptance Criteria

- With a state directory whose `.wake.sock` absolute path is 108 bytes or more, the Python runner starts, logs the path and the 107-byte limit, and serves without the wake socket. A reply stored by `chat reply` is still sent at the next reconciliation.
- At a 96-byte state directory (socket path 107 bytes) the runner binds and is woken as today. The test uses a long temporary path on both sides of the line, as the Rust test does.
- `chat reply` against a runner without the socket still stores the reply and succeeds.

# Notes

Filed 2026-12-03 by cl-flaketriage for coordb; the number is from coordb. Found during #2746's evidence runs. Low priority, and not staffed beyond this issue file. Related: #2746, #2383.

[spacecraft-preview] Closed. The pump binds the absolute path only at 107 bytes or less; longer logs path and limit and runs without a socket, sender uses the same absolute path best-effort. Boundary, immediate wake and missed-wake recovery tests pass.
