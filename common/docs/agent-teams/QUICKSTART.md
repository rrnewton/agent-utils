# agent-teams quickstart

**Problem.** Several teams of agents run on several hosts, each led by a
coordinator. Reaching another team's coordinator today means knowing by hand
which host it is on and how to type into it, and that knowledge goes stale. A
retry after an unclear outcome then delivers the same message twice.

**What agent-teams does.** A team's coordinator, a lieutenant it granted a
team-speaker right, or a registered service sends a message to another team
with one command. The message
carries one ID on every route; the receiving host's own `agent-teams accept`
claims that ID in the team's ledger before handing it to a local deliverer,
so a second route or a retry can never deliver it twice. Nothing drives a
remote host's terminal: the receiving host does its own typing.

A team is one host's agents under one coordinator. A fleet is all the
teams across hosts on the same repository; in `FLEET@HOST` the name before
the `@` is the fleet and the whole address names one team.

**Dependencies.** One Rust binary per host. No Herdr, no agentctl and no chat
bridge are required: with the `hook-inbox` deliverer a harness hook prints
messages at the next turn boundary. With agentctl, the `agentctl-queue`
deliverer enqueues into the recipient's queue and wakes idle agents.

## Install

```bash
python3 scripts/build_stamped.py agent-teams
mkdir -p ~/.local/lib/agent-teams ~/.local/bin
install -m 0755 rs/target/release/agent-teams ~/.local/lib/agent-teams/agent-teams
ln -sf ~/.local/lib/agent-teams/agent-teams ~/.local/bin/agent-teams
```

## Set up two teams on one host

```bash
mkdir -p ~/.config/agent-teams/routes.d
cat > ~/.config/agent-teams/teams.json <<'JSON'
{
  "schema": "agent-teams-teams/v1",
  "comment": "Owner-level routing hints; each host's declaration is authoritative.",
  "hosts": {"host-a": {"routes": ["local"]}},
  "teams": {
    "tools": {"primary": "host-a", "entries": [{"host": "host-a", "contacts": [{"kind": "host"}]}]},
    "sim": {"primary": "host-a", "entries": [{"host": "host-a", "contacts": [{"kind": "host"}]}]}
  }
}
JSON
# From inside each coordinator session:
agent-teams init tools --coordinator-self --deliver hook-inbox --accepts-from sim
agent-teams init sim --coordinator-self --deliver hook-inbox --accepts-from tools
agent-teams check
```

## Send

```bash
# From inside the sim coordinator:
agent-teams send tools --text "Please hold landing until the mirror is repaired." \
  --kind hold --topic ci-hold
# The tools coordinator sees it at its next turn boundary (hook-inbox) with
# its ID and a reply command. Re-running the same send is a retry, not a copy.
agent-teams reply tm-sim-... --text "Holding; say when clear."
```

Workers never send: a worker that needs another team asks its coordinator.
A lieutenant (an agent that manages others but is not the registry's
designated coordinator) does the same, unless the root granted that
lieutenant a revocable team-speaker right with `agentctl org speaker grant
NAME`. A granted speaker on a registry team with an agentctl queue then
sends as themselves, `send --to-agent NAME` addresses one agent at the
other end, and replies reach the lieutenant without a flag. Policy, tags
and team identity don't move, and an old receiver still delivers the mail
to its coordinator. Until this is deployed the route is local handoff: the
lieutenant sends exact text to the root with `agentctl send`, the root sends
it through agent-teams, and the root forwards replies and receipts back.

See `agent-teams userguide` for routes (ssh, managed links, the star
topology), exits, and the exactly-once rules.

## Optional: the chat relay

A third delivery route can run through a shared chat channel (Slack,
Discord, or any provider that reports sender IDs), so hosts can reach each
other with neither ssh nor a node-exec runtime, and the owner can read the
traffic. Run `agent-teams relay setup` for the owner steps and config
snippets; it creates no channel. Unconfirmed bots in the channel are loud
strangers — quarantined and alarmed to the coordinator, never silently
dropped — until confirmed (`relay confirm`) or banned (`relay ban`).

Two relay options build on that. **Per-fleet routes:** a fleet or one of its per-host team
entries in teams.json may carry its own `routes` list (the entry's wins,
then the fleet's, then the host's), and a relay inherited from a host list
is used only when both teams' declarations name `relay_channels` for it —
so the relay is a fallback for relay-enabled teams when a direct route is
down, and never carries a team with no relay. Upgrade every build sharing
the config before adding a relay to any host list. **Mirror:** `"mirror": true`
on the relay route definition also posts a copy of every message delivered
over a direct route (same envelope, same ID) for relay-enabled teams, so
the owner can watch all traffic; `--private` messages are never mirrored,
a mirror failure never changes the delivery, and the receiving ledger
absorbs the copy quietly (`receipt: delivered`, `delivered already`).
Replies get at least 24 hours of TTL by default. See `agent-teams
userguide` for the full rules.

`agent-teams help` groups every command by job, and `agent-teams help send`
(or `send --help`) gives one command's flags, its `--json` document, and the
exit codes it returns -- 75 not settled, 76 uncertain, 65 terminal, 77 where
backpressure queued nothing. Under `--json` stdout is one document even when
the command fails, so a script never parses prose on the unhappy path.
