---
title: 'rust-primary-agentctl-chat-readers: Rust chat history and context readers'
status: closed
priority: 2
issue_type: task
created_at: 2026-10-26T19:56:33.565034111+00:00
updated_at: 2026-12-13T09:47:12.000000000+00:00
---

# Description

[muse watermelon] rust-primary campaign milestone 2, first slice (plan of
record step 2: flesh out the python-only corners of Rust agentctl, Google
Chat path first).

Implement `agentctl chat history` and `agentctl chat context` in the Rust
edition against the same durable bridge state the Python edition reads,
with differential tests against the Python implementation on fixture state.
These two are pure readers (no network, no harness), so they can move first;
`chat launch` (the polling launcher) is the following slice and stays
python-primary until then. Remove history/context from the Rust edition's
PYTHON_ONLY_CHAT_COMMANDS only when the Rust behavior matches, and update
validation/editions.json in the same commit so the mirror model stays true.

[muse watermelon] Slice landed (f66fd17a + b47763b2): Rust `chat history` only. `chat launch` and `chat context` remain python-primary (context needs live provider transport; launch is the polling supervisor) and are the next slices of milestone 2, so this issue stays open for them.

[muse watermelon] Context slice landed: Rust `chat context` over socket/command adapter transports (built-in provider transport refuses clearly). Remaining in milestone 2: `chat launch`, then mcp/migrate/reset/repair and headless workers. Issue stays open.

[muse watermelon] MCP slice landed: `agentctl mcp` served by the Rust edition (thin JSON-RPC shell over this executable's CLI). Remaining python-only: chat launch, migrate, reset, repair (headless-worker operations). Issue stays open.

[muse watermelon] Reset slice landed (native Rust reset; migrate/repair fold into the herdr-subagents port per coordinator decision). Python-only agentctl surface now: chat launch (held until the chat-delivery-latency lane lands), migrate, repair. Issue stays open.

[muse watermelon] Chat launch landed (9086ca74): Rust `agentctl chat
launch` drives the current Rust bridge generation (generation B,
coordinator decision 2026-10-28: the owner retired Google Chat on
2026-10-26 and every live bridge already runs Rust `chat run`, so
the Python polling loop was not ported). It pins the invoking Herdr
shell pane, refuses doomed config/plugin/registry authority before
spawning, spawns the harness through an inert pidfd launch gate,
registers it under the config's agent_name via adopt, creates or
reopens Rust bridge state (a persisted `--agent-label` override
included), spawns `chat run` of the same executable, and supervises
both for the coordinator's lifetime with bridge.log draining,
coordinator exit-code propagation, bridge-first-exit as an error,
and SIGTERM returning 0. A Python-format chat config or Python
polling bridge state is refused with a pointer to `chat init`;
never converted, never read. Tested only with fake providers
(fake herdr, fake harness, chat-subscription-fake-plugin): 8
integration cases in py/tests/test_agentctl_chat_launch_rust.py.
Adversarial review found two Highs (agent-label no-op into state;
relaunch spawning before the registered-name refusal) plus
log-follow, join-bound, CLOEXEC, pre-activation SIGTERM, and
startup-validation findings; all fixed with tests. Known
divergences: state is reopened rather than re-initialized, the
registry record persists after the coordinator exits (lifecycle
tools own it), and `chat run`'s own tuning beyond
--ready-timeout/--reconcile-interval is not forwarded. Gates
49-51: gate 49 caught rustdoc foreign/development-history terms
in the new module (reworded; packages pass all 9 crates); final
commit's own gate passed every agentctl step (Rust tests 1624,
Python shards, 785 + 104 differentials); remaining failures were
load timeouts passed alone (wrkslots shards 535 + 534, infra 113,
vibe-talk keyboard) and host-environment failures proven
identical on untouched origin/main exports (two lifecycle
process-scan tests, the standalone wrkslots lifecycle, a
real-host liveness test that then passed 3/3). Python-only
agentctl surface now: migrate, repair (folded into the
herdr-subagents port). Issue stays open for those.

Repair ported to Rust (#545 remaining corners, slice 1 of 2):
manager.repair -> worker_repair::recreate_window in the runtime home
(registry lock, unknown/TUI/dead-runner refusals, already_present,
tmux break-pane, transcript-view launch in tmux or Herdr).
Differential py/tests/test_agentctl_repair_rust.py with fake tmux
and a live sleeper runner. Removed from PYTHON_ONLY_COMMANDS and
from the editions python-only subcommands. Migrate remains
python-only, ported next. Fixture-only; no live workers touched.

[spacecraft-preview] Migrate ported to Rust, this issue's last slice,
so it closes. `ManagedAgents::migrate` calls the headless runtime's
own migration in process under the canonical lifecycle lock -- no third
migration -- with reset's turn-runner, paused and runtime-home
refusals, the record's current name rather than a caller's rename
alias, and interactive mapped to the runtime's TUI mode. The seam the
wiring needed: the runtime's presentation wrapper re-executes the
current binary as `__runner NAME`, which only herdr-subagents
dispatched, so agentctl now hosts that hidden entry beside
`--chat-launch-gate` (raw arguments to the runtime dispatcher, no
registry resolution or layout migration, no sibling binary, so
snapshots stay self-contained); without it every headless migration
would stage a destination that never identifies itself and roll back.
The answer is Python's document: the result's eight fields and the
row re-read after the operation or null, with the sidecar-only
`runner_boot_id` inserted into the response record only, never into
registry.json, then the shared turn-runner record sync. Runtime
refusals answer the message alone, because Python discards the
structured code before its CLI; there is no subprocess bound (the
operation's own ready, Herdr/tmux and TUI bounds apply, as reset and
repair already dropped theirs) and no `--herdr-bin` threading, because
both editions' runtime reads `HERDR_BIN`. Migrate writes the registry
(layout auto-migration and the stale-build refusal apply),
`PYTHON_ONLY_COMMANDS` is empty with both refusal lists kept for the
editions check, the lock-report allowlist names the new subcommand,
and validation/editions.json records no agentctl subcommand
exceptions. Its differential exposed a pause-handshake race, fixed in
both editions: a runner stays paused whenever the pause marker exists
but acknowledges it only when its pid and start name that runner, and
writing a pause under the registry lock first removes any
acknowledgement an earlier migration left, so only an acknowledgement
written in response can confirm it (no new field, so live old runners
keep working). Differential py/tests/test_agentctl_migrate_rust.py:
herdr-to-tmux success with each edition's real source runner and a
fake tmux that spawns the real wrapper (its markers never simulated) and
no migration marker surviving, rollback acknowledging in response to
the pause, a stale acknowledgement alone confirming nothing, the
refusals at the same exit status and stderr, a rename alias, and the
existing MCP `agent_migrate` tool reaching the command. Unverified
remainder: no live Herdr or tmux, no successful TUI-conversion proof,
whose health-check delivery needs a real composer, and the
tmux-to-herdr and legacy tmux-source directions, which share the port
but have no differential of their own.
#1125 herdr-subagents-differentials still owns every subagents
command and the parity job, so herdr-subagents stays
paused in the editions model. Fixture registries and scripted
tmux/Herdr only.
