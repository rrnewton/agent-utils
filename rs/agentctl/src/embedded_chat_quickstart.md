# agentctl chat quickstart

Connect one registered interactive Herdr agent to an installed event-driven
subscription plugin. The bridge keeps provider replay state, prompt-delivery
state, reply fences, and stable outbound operation IDs under one private state
directory.

The reply loop stays where it was: `agentctl chat reply`, `chat sent` and
`chat thread`, with `status`, `history`, `context`, `close`, `help` and the
guides beside them. Running and repairing the bridge itself is chat
administration, under `agentctl adv chat`, and the commands below spell that
form in full. The old `chat <verb>` spellings remain hidden aliases, quiet on
stdout and noted only on a terminal's stderr, which is why an installed unit
or a prompt a bridge printed earlier still works as written.

1. Confirm that the provider plugin is safely discovered and that the target
   agent is live:

   ```sh
   agentctl capabilities
   agentctl --registry /work/project/.agentctl status coordinator
   ```

2. Create an owner-only `chat.json`. Replace every example authority and path:

   ```json
   {
     "subscription_plugin": "provider-events",
     "subscription_environment": [],
     "channel_ids": ["spaces/example"],
     "allowed_senders": ["users/owner"],
     "max_grant_seconds": 2592000,
     "agent_name": "coordinator",
     "agent_label": "codex coordinator",
     "outbound_enabled": true,
     "backend_configuration": {
       "schema": "provider.example/v1",
       "data": {}
     },
     "outbound_command": {
       "executable": "/absolute/path/to/reply-helper",
       "arguments": [],
       "environment": [],
       "timeout_millis": 30000,
       "shutdown_grace_millis": 2000
     }
   }
   ```

   The helper is independent of the inbound plugin. The bridge reacts to each
   request twice: 👀 once it is admitted and ✅ once its prompt is verified in
   the agent's pane. Eligible human messages that are refused instead receive
   ❌ (Slack `x`), including messages from senders whose grants expired or were
   revoked. Bots, apps, edits, deletes and channel notices receive no rejection
   reaction. Set `ack_reaction`, `receipt_reaction` or `reject_reaction` to
   another emoji to override a default, or to `null`, `""` or `false` to disable
   it. Rejection feedback needs a provider that reports rejected messages and a
   helper that verifies human authors through `ensure_rejection`; the bundled
   Slack provider supplies both. Omit `outbound_command`, set
   `outbound_enabled` to `false`, and set `ack_reaction` to null for an
   intentionally inbound-only bridge. Add only subscription-plugin environment
   variable names to `subscription_environment`; every named value must exist
   when the service starts, while its value is never saved in bridge state.

   With the Slack provider, messages the event stream never carries, such as
   ones with attached files, arrive through the plugin's periodic rescan within
   `rescan_interval_seconds` (90 by default) instead, with each file's ID and the
   command to download it in the request text. The rescan keeps its ledger
   beside the plugin's `diagnostics_log` and stays off without one; the
   userguide's "Messages the event stream never carries" has the details.

3. Initialize once, then run the foreground service:

   ```sh
   chmod 600 chat.json
   agentctl --registry /work/project/.agentctl adv chat init \
     --config chat.json \
     --bridge-state /home/me/.local/state/agentctl/project-chat
   agentctl --registry /work/project/.agentctl adv chat run \
     --bridge-state /home/me/.local/state/agentctl/project-chat
   ```

   Stop with SIGINT or SIGTERM. Run it under a service manager that restarts
   it on failure against the same state directory: a systemd unit needs
   `Restart=on-failure` with `RestartPreventExitStatus=78` and an absolute
   `--herdr-bin` (`install-units --bridge` pins one), and a transient one
   needs `systemd-run --user -p Restart=on-failure -p RestartSec=5
   -p RestartPreventExitStatus=78 ... --herdr-bin /absolute/path/herdr ...`.
   Exit 78 is a missing Herdr binary or an unknown configured target, which
   no restart can heal. Without a restart policy, the first failure
   `adv chat run` cannot recover from stops chat until someone notices. The
   userguide's "Service management" has a full unit.

4. Invite temporary senders without re-initializing or restarting the bridge:

   ```sh
   agentctl adv chat grant --bridge-state DIR U0GUEST001 --for 12h --note 'project discussion'
   agentctl adv chat grant --bridge-state DIR member@example.org --for 7d
   agentctl adv chat grant --bridge-state DIR --all-members --for 30m
   agentctl adv chat grants --bridge-state DIR
   agentctl adv chat revoke --bridge-state DIR U0GUEST001
   agentctl adv chat grant-limit --bridge-state DIR --for 30d
   ```

   `allowed_senders` are permanent owners. Every temporary grant needs `--for`:
   a positive whole number followed by `s`, `m`, `h`, `d` or `w`. The default
   maximum is 30 days (`max_grant_seconds`); `grant-limit` changes it in the
   existing state. Names require a directory-capable outbound helper; raw
   provider IDs work without one. For Slack, take an ID from
   a message the bridge already delivered, or from the operator; a server-backed directory read
   is `#1695`, and no agent looks a person up against Slack directly
   (`#1698`). `--all-members` uses the
   helper to enumerate every configured channel and lists separate grants for
   its current members; later joiners get no permission. The running service
   refreshes its subscription after its current provider item or heartbeat.
   Expired or revoked grants cannot admit a new message, even on an older
   subscription; its cursor still advances. The service logs each expiry once.

Use `agentctl chat status --bridge-state DIR` for a read-only durable status
snapshot. Stop `run` before `agentctl adv chat tick --bridge-state DIR`, which runs
one bounded recovery pass. `agentctl adv chat publish --bridge-state DIR
--channel-id CHANNEL --request-id UUID TEXT` is the explicit way
to send a root message, and with `--thread-id THREAD` a reply in an existing
thread; it prints the posted message's ID and does not mutate bridge state or
act as an event-loop reply. `agentctl chat thread --bridge-state DIR --thread THREAD` prints one
thread's retained messages, oldest first; a request prompt for a reply in an
existing thread prints this command, with absolute paths.

Each request prompt gives the agent one short reply ID, such as `001`, for every
reply to that request: progress updates, the result, and one reply per topic
when a message asks about several things. The numbers count up across requests
and are kept in `reply-aliases.json` in the state directory; one that the agent's pane shows
when a request gets its number is skipped, and none is reused unless that file
is deleted or replaced by an older copy, or the bridge gets a new state
directory. A block under the number of a request whose prompt still waits in the
agent's queue is not posted to that request, then or later, apart from gaps the
userguide lists, and the agent gets a routing-error prompt about it when a
recovery scan reads it. While the closing line of a reply under a short ID is in
view, `run` reads the pane every 2 seconds, because herdr raises no event for
the next reply under the same ID. It also reads the pane every 2 seconds while
the agent works and some request is open, so that a reply block the agent's
later output pushes off the screen is normally read before it goes; the
userguide says what these reads cost, how `run` tells that the agent works, and
when such a block is still lost. Each reply block the agent writes for an open
request is posted once for each distinct text, compared as the userguide
describes, whichever of that request's reply IDs it uses. Rows that start like a
prompt the agent received, or like a tool call's output, are skipped with the
rows that continue them, so a reply block quoted in a message to the agent is
not posted; the userguide describes these rules and where they fail. The bridge
reads only the screen of a pane that herdr reports keeps no scrollback, such as
a Claude Code pane, with two exceptions the userguide gives, so there a block is
posted only when a capture shows the first row of its message and the whole
block, and a block taller than the screen is not posted. A block under a reply
ID that matches no request the bridge knows, or one a capture shows only in
part, is not posted, and the agent gets a routing-error prompt about it, usually
once, as the userguide describes. A block under a well-formed ID of a closed
request is ignored. For an unmatched ID, the prompt lists the open requests
whose prompts reached the agent's queue: first those with no reply yet, most
recent first, and then those already answered.
A block that cannot be posted, such as an empty or oversized one, is skipped
with one log line that begins with the UTC time and then
`agentctl: chat reply capture:`; nothing the agent prints stops `run`.
Every `run` log line begins with the time, and the provider logs each
subscription it opens and each reconnect it waits for.
`agentctl chat userguide` documents plugin safety, the outbound NDJSON contract,
exact local commit receipts, reply capture, explicit route closure and bounded
retirement, provider gaps (admitted at their far side and reconciled from
history, with one alarm), recovery, and service-manager limits. A status with
`healthy: false` and an unresolved gap mixed with other events is not live
success; that one still refuses automatic reconnect.

Only one bridge may serve a channel: a second `run` on a channel that already
has a live bridge on this host exits at startup and names it. To point a running
bridge at another registered agent without restarting it, run
`agentctl --registry REG adv chat repoint --bridge-state DIR --agent NAME`; waiting
requests move to the new agent, and any that may already have reached the old
one are listed as uncertain rather than typed twice.
`agentctl --registry REG adv chat health --bridge-state DIR` prints a one-line
verdict (OK, DEGRADED or DOWN) and why, and `agentctl adv chat latency
--bridge-state DIR` prints each request's time from posted to first reply, with
percentiles, from the bridge's own records. `agentctl adv chat binding-health
--bridge-state DIR` shows every bound thread's durable record state without
tokens, and the bridge target's, through a live rename alias when its
configured name is one; a running bridge publishes the same document as
`binding-health.json` for a local reader. To repair one existing thread
whose agent is missing, stopped, renamed, name-only, ended, or never
bound, without moving the bridge, run binding health, then
`agentctl --registry REG adv chat rebind-thread --bridge-state DIR --thread
THREAD --agent NAME --dry-run`, then the same command without
`--dry-run`, then fresh binding health. Only that thread's retained
permanent-owner work settles by queue evidence, so nothing typed or
uncertain is typed again or dropped, and `adv chat repoint` stays the tool
when the bridge target or every unbound request must move.
`watch-agents` also alerts
on a down bridge (#3059): missing target, old bridge work, or
unreadable state, notify only; `adv chat alarm ack --bridge-down`
acknowledges it.

An event sink's `message.posted` record names who was proved to have
written the post (#3060 chat-authorship-events), or `unknown` where
nothing was proved. A command names a checked proved caller (ancestry
first, no relay proof), never its routed target; nothing verifies the
resolved registry is the bridge's. The userguide's "Event sinks"
gives the closed kinds and origins.
A sink may also name `binding.changed` in its `kinds` list. Then the
running bridge's publisher wakes it after a changed binding-health
revision, with no rows. Poll stays the truth, and a down or stuck bridge
wakes nobody. Upgrade the consumer first, then each bridge, then add the
kind and restart that bridge, because publisher and worker share
startup config. No consumer store or display stands in
this change. A sink may name `short_refs.snapshot` too (#3196
chat-short-refs-push): the running bridge then offers the whole
short-reference document of each channel at its first check, on a
change, and on a five-minute heartbeat, for a reader that doesn't
share its disk. Give it a second sink on its own route, deploy the
consumer first, and only then add the kind, because an older bridge
refuses the whole sinks file. No consumer stands in this change.
