---
title: 'spawn-trampoline: boxed agents spawn siblings through infrastructure'
status: open
priority: 0
issue_type: feature
created_at: 2026-12-20T05:30:00+00:00
updated_at: 2026-12-20T05:30:00+00:00
---

# Description

[galaxy-preview storage030] Owner 138: a sub-coordinator could "punch out of
its container to make a call to the agent control infrastructure that lives
outside of it... Any agent in our tree could register child agents and spawn
them by trampolining back to the infrastructure layer and doing it properly."

Nothing does this for agents today. Agentctl MCP is a stdio shell over the
same CLI, so a boxed caller still needs registry access, and wrkslotsd has no
daemon or socket. Farmd's HTCondor launcher is the precedent: a host-side Unix
socket where the container sends a bounded request and the launcher validates
caps before running anything.

Mirror it. The infrastructure layer reads peer identity from the socket,
records parentage itself, accepts only allowlisted profiles, enforces
direct-report caps and strict slot plus build-cache provisioning, and never
gives the caller registry or sibling writes. A confused lane can ask for a
child it doesn't need; it can't name paths, widen isolation, or spawn past
its cap. This bead also owns a real agentctl pause that preserves queue and
session, since today's pause only holds automation input.

First slice built 2026-12-20: socket protocol, host validator, dry-run and
live start paths, and a disposable proof. A boxed sub-coordinator spawned a
provisioned sibling in dry run, while unknown profile and direct-report cap
refused and every request landed in the audit log. Service installation and
real suspension remain separate. Agentctl pause only holds automation input,
and no harness has a proved cgroup-freeze pause in this slice.

Real spawn proof, 2026-12-20: a userns-boxed parent in a disposable strict
project requested a sibling through the host socket. Infrastructure proved
the peer by ancestry from the parent's live pinned process and its recorded
slot path, provisioned the child slot cache and build-out link, and started
the child running under userns with managed_by recording the parent. The
child ran its trivial turn, and only the two disposable agents were stopped.
The socket directory must be blessed in the box config, because host /tmp
isn't visible inside a fresh tmpfs and slot paths can exceed Unix socket
limits; service installation owns that wiring.

Pause: systemd scope freeze is the harness-agnostic route for slotted
agents. The child's wrkslots scope froze and thawed cleanly, with
FreezerState and cgroup.events proving it. That doesn't yet pause the main
violator shape, an unslotted pane sharing Herdr's session scope, because
freezing that scope would pause the server and every pane. A real pause
therefore needs per-agent scopes at launch first, or a proved process-tree
suspension; hand signals stay out.

Per-agent scopes now cover unslotted interactive panes on Herdr and tmux.
Agentctl moves the fresh shell through StartTransientUnit, so its pid and
terminal identity don't change. A disposable unslotted agent then proved
the whole ladder: first notice, louder while pause stayed off, frozen only
after its provable violation aged past grace with opt-in, and thawed with
its queued prompt delivered. A harness that escaped into a launcher or
session scope refuses by name instead of freezing neighbours. That recorded
`agent_scope` is still the only unit the freeze reaches: a slotted pane
enters its wrkslots scope, and a headless lane takes a slot since #3328 and
runs under its wrapper unit, but launch records neither unit, so an aged
provable violation in either shape reports the freeze refused by name.
Recording and proving those units is what a wider pause still needs.
