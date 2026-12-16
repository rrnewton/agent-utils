---
title: 'mesh-relay-auth: one authenticated hub hop, current link health'
status: closed
priority: 1
issue_type: feature
labels:
- agent-teams
created_at: 2026-12-16T16:18:28Z
updated_at: 2026-12-16T16:18:28Z
closed_at: 2026-12-16T16:18:28Z
---

# Description

[pluto_preview_int] Mesh foundation slice 1. Agent-teams is the layer a
star of hosts should grow from, because its signed envelopes, one
end-to-end ID, ambiguity handling and receiver ledger already carry
the hard semantics. Before a hub spool builds on that layer, the gate
the October design specified in sections 10.3 and 11.6 has to exist:
the relay trace bound to the authenticated peer, exactly one hop,
and link health judged by its age.

One correction to the survey that prompted this slice is worth
recording. #779 agent-teams-host-scoped-allow already compared the
first hop's hub with the route peer, so another peer naming an
accepted hub has refused since then. What it didn't do is say how
strongly that peer was named, read the rest of the trace, or reach
the paths that never passed a trace along. A two-hop trace whose
first hop was the accepted hub was accepted, which the new test
reproduced before the fix, and a malformed trace read as no trace.

# Design

- The ledger reads `relay_trace` itself, so serve, local accept, the
  chat relay and quarantine drain all judge the same envelope. Absent
  and empty stay direct. Anything else must be exactly one
  well-formed hop, with `relay`, `from_peer`, `peer_auth` and
  `received_at` as section 11.6 records them.
- `ssh enroll` writes `--peer-auth key` beside `--peer` in the forced
  command, and no route passes that flag. Only a peer authenticated
  that way may carry a relayed envelope. An owner's ssh configuration
  and a command route stay asserted, because the caller runs the
  command and names itself, so a hub pushing that way can't relay.
  It needs a dedicated key on the destination, or the destination
  pulls once pull exists. Shell access isn't contained by this, since
  shell access is already account access; a restricted key or a route
  is what stops being able to vouch for a third host.
- The hop's hub must be that peer and appear in `accepts_relay_from`,
  the hop must name the envelope's origin, origin and hub and
  destination must differ, and a private body may not arrive by hub
  relay. Failures are route refusals before any claim, so a forged
  copy of a delivered ID isn't answered `known`. Sender policy still
  applies, the same-host coordinator default doesn't, and delivered
  text says who vouched for whom.
- A down link skips a route only while `checked_at` is fresher than
  twice `link.ping_seconds`, exactly as section 10.3 specified. A
  missing, unparseable or future stamp proves nothing, so the sender
  tries the route. `link down` stays down however old it is, legacy
  records included, because a decision isn't an observation. The
  runner now honours `link.ping_seconds` (default 30) and
  `link.down_after_failures` (default 3), which the example routes
  had carried all along, and `link status` names a stale record.

Nothing produces a `relay_trace` yet, so no live traffic moves. A line
enrolled before `--peer-auth` still carries direct mail and needs
the flag before that peer relays anything.

# Acceptance Criteria

- [x] Two hops in either order, a malformed trace, an origin the hop
  doesn't name, an asserted peer, a private body and a hub that
  isn't a hop between two other hosts all route-refuse, with nothing
  delivered and nothing claimed. The two-hop case failed first.
- [x] One well-formed hop from the key-authenticated, accepted hub is
  delivered once, its delivered text names the vouching, and a forged
  second copy of that ID refuses on its trace.
- [x] Fresh down skips, stale and unstamped and future records don't,
  the window follows the route's own interval with its edge on the
  stale side, manual down stays, and status names stale health
  through the real binary. The stale case failed first.
- [x] Guides state plainly that the runner pings and writes health
  rather than supervising a master, and that no spool exists yet.

# Notes

## Later slices, not this issue

Pull with a durable hub spool, custody receipts and forwarding
status; globally unique node and session identities; deciding
whether persistent links start and supervise a master or keep the
honest smaller claim; route measurements before anyone argues for a
daemon. Each needs its own issue when it's taken up.
