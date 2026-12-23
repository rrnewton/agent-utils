---
title: 'voice-relay-held-port: a bridge-down test holds its closed port, so a neighbouring test cannot be given it'
status: open
priority: 1
issue_type: bug
assignee: mu-condor
labels:
- vibe-talk
- tests
created_at: 2026-12-23T20:58:25+00:00
updated_at: 2026-12-23T20:58:25+00:00
---

# Description

[galaxy-preview mu-condor] `voice_relay::a_bridge_that_is_down_is_a_502_not_a_socket_that_drops`
opened a socket in a gate, in a case whose whole claim is that nothing can open. The test bound
`127.0.0.1:0`, noted the port and dropped the listener, which hands the port straight back to the
kernel. Tests in one binary run beside each other, so a fake bridge in a neighbouring test can be
given that same port before this server dials it. The relay then reaches a real bridge, relays
happily, and the 502 the case meant to prove never happens.

A server binding `:0` in the same test is part of the window, but it isn't the interesting taker:
its own router would answer the relay's dial with a refusal and still give a 502. A fake that
speaks the protocol is what turns a dead upstream into a live one.

The same claim stood in six more Rust sites. `documents.rs` had a `closed_port()` helper with three
calls, and its proxy case dropped the first port before asking for the second, so the kernel could
hand it the same one twice. `egress_proxy.rs`, `local_tts.rs` and `wit_tts.rs` each dropped a
listener explicitly, while `pairing.rs` and `replay_bridge.rs` let one fall out of scope, which a
search for `drop(` doesn't find. Every one of them asserts something a live fake could satisfy
instead: an unreachable error, a refused fetch that names the missing proxy, a binary saying the
server isn't running, or a hello that goes unanswered.

# Design

One shared fixture, `tests/held_port/mod.rs`, binds a socket to a port the kernel picks and then
never listens on it. The kernel refuses every connection to that address, and because the socket
doesn't set `SO_REUSEADDR`, nobody else can bind it meanwhile. I probed both halves directly
before writing it: a bound socket that never listens refuses connections, but with reuse set on
both sockets another listener can bind and listen on the same address. That matters because the
standard library sets reuse on every listener it makes, so a fixture that set it too would look
right and guarantee nothing.

The fixture's own test pins those two properties plus a third, that two reservations are two ports.
Callers keep the value alive for the whole claim, including the Wit harness, which now hands the
reservation back beside the harness rather than dropping it on the way out.

Two easier shapes weren't good enough. Holding a real listener and dropping whatever it accepts
keeps the port, but the connection succeeds and the handshake dies, which isn't a bridge that's
down and would change what several of these cases assert. Holding a listener and accepting nothing
leaves the relay to its ten-second dial timeout, which is slow and proves a different branch.
`socket2` is a dev-dependency because the standard library can't make a bound socket that doesn't
listen; it's already in the tree at 0.6.5 through tokio and hyper-util, and the binary doesn't
grow.

# Acceptance Criteria

- The relay's bridge-down case still asserts a 502 from a connection the kernel refuses, with the
  port reserved from before the server starts until after the call.
- No vibe-talk Rust test claims a port is closed by binding and letting it go, explicitly or by
  scope. The documents, egress, local and Wit read-aloud, pairing and replay cases all hold theirs,
  and their assertions don't change.
- The fixture proves its own guarantee in a test: connections are refused, another listener can't
  take the address, and two reservations differ.
- Product code doesn't change, and neither does anything a user can see.

# Notes

The survey covered every ephemeral loopback bind under `vibe-talk/tests`, `vibe-talk/src` and
`vibe-talk/scripts`. Of 43 Rust binds in the tests, the seven above claimed a closed port and the
other 36 serve from the listener they bound, as do all 22 in `src`. Fixed ports 1 and 9 appear in
18 files as addresses nothing should serve; they aren't bind-and-drop, an unprivileged test can't
be handed them by `:0` or bind them itself on the hosts this gates on, and most of them never get
dialed at all. This issue doesn't touch them.

The Python binds are nearly all a different claim: 38 in the tests, 35 of them `free_port()`
helpers and three inline copies, three more helpers under `scripts`, plus the flock claim in
`run.sh` and `shots_free` in `test-run-sh.sh`. Nearly every one picks a port for a child server
to bind later, so holding it is the opposite of what's wanted. The exception is worth naming for
whoever files that issue: `pwa_installability.py` puts `free_port()` in a provider's `api_base`
precisely because nobody listens there, and that call wants a held closed port like this one,
though the page opens signed out with polling off and almost certainly never dials it. For the rest the honest fix is larger: the server binding `:0` and reporting the address it got, or a claim
with a retry in the shape `scripts/run.sh` already uses for screenshots, where flock claims and a
re-pick cover the window. That wants its own issue and its own farm, since it touches every browser
walk that starts a server. Nothing here should be read as having settled it.

This lane didn't touch the links gate that caught the relay case, and it didn't deploy anything.
