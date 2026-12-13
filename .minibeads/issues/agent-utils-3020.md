---
title: 'chat-context-socket-parity: Rust chat context keeps the tested socket contract'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T14:56:59+00:00
updated_at: 2026-12-13T14:56:59+00:00
closed_at: 2026-12-13T14:56:59+00:00
---

# Description

[spacecraft-preview] Rust `agentctl chat context` rejects valid socket
pages that Python accepts, and breaks the rest of the tested socket
contract in the same function. Its limit is 200 messages with 32,000 text
bytes each, but `call_socket` in `rs/agentctl/src/chat_context.rs` capped
responses at 1 MiB. Python `SocketTransport` in `py/agentctl/chat_socket.py`
caps them at 8 MiB, the guide states 8 MiB, and the Rust command transport
already uses 8 MiB. A minimal 33-message frame of full-length messages is
1,061,301 bytes and Python accepts all 33; Rust had to refuse it at
1,048,576 bytes. Real rows carry more metadata, so they are larger.

The same Rust function followed a parent symlink with `fs::metadata` where
Python uses `lstat` and refuses it, sent the request with no `SO_PEERCRED`
account check, gave each read a fresh 60-second socket timeout so a late
trickle could run to about 119 seconds (the writes had no timeout at all),
accepted valid JSON that ended at EOF without a newline, parsed only the
first line and ignored a second frame already in the buffer, and ignored
an `error` field, so an error document with valid `messages` could succeed.

This path is live through a configured `transport_socket`. The Rust context
differential covers only the command adapter, so no test covered this
socket reader.

# Design

Change only the socket reader in the Rust context edition. The command
transport and context validation do not move, and the adjacent date check
that accepts 31 February and second 60 is a separate slice, not this issue.

- `symlink_metadata` for the parent as well as the socket, so a symlinked
  parent is not the private directory it points at.
- `crate::headless::approval::peer_credentials` before anything is sent: a
  peer of another account is refused by name, and a peer whose credentials
  cannot be read is refused rather than trusted.
- One deadline, started before the connect. Each read and each write gets
  only the time remaining, an interrupted call is retried inside the same
  deadline, and a timeout is the deadline error, not a bare I/O error. A
  remaining time under a microsecond is still a timeout, never the zero
  socket timeout that means none.
- EOF before a newline, a response over 8 MiB, non-whitespace buffered past
  the frame, and any `error` field, null included, are failures in the
  other edition's words. The error field is never echoed. Whitespace past
  the frame is accepted, because Python strips it before it decides.
- The timeout is a private parameter only so a test can watch a trickle run
  out; production calls keep 60 seconds.

# Acceptance Criteria

- Rust socket tests for a valid context page over 1 MiB through full context
  validation, a parent symlink, unterminated JSON, two buffered frames,
  whitespace past the frame, an `error` field beside valid messages and a
  null one, a response over 8 MiB, a trickle that cannot extend the
  deadline, and an expired deadline refusing the write.
- The Python oracle agrees on the large frame and each refusal above.

# Notes

[spacecraft-preview] Resolution: `call_socket_with_timeout` in
`rs/agentctl/src/chat_context.rs` is the design above, with `call_socket`
pinning the 60-second transport timeout; agentctl 0.3.6 in every copy. No
guide or harness-matrix change, because the guide already states the 8 MiB
response, the peer account check, the private parent, and the 60-second
socket timeout, and no harness support moves.

Residuals, named rather than hidden. The connect itself is still the one
blocking step: the standard library gives `UnixStream::connect` no timeout,
so a connect that never returns is not bounded, though one that returns
after the deadline leaves the write refused. Python bounds its connect.
`peer_credentials` also requires a visible peer PID, so an adapter whose
PID is not visible from this namespace is refused even on the same account,
where Python checks the account alone; that fails closed. A second frame
that arrives after the first read is not seen, exactly as in Python, and a
non-object response is still refused by the context caller in its own
words. A wrong-account peer cannot be staged unprivileged and a blocking
write cannot be staged without assuming a socket buffer smaller than the
1 MiB request bound, so the same-account accept and the expired-deadline
write are what the tests pin.

Evidence is recorded in the commit that closes this issue.
