# Discord provider for the agentctl chat bridge

Provider for agent-utils-1587 (agent-teams-relay-discord): it carries
`agent-teams` cross-host messages through a shared Discord channel the same way
the Slack provider does. It adds **no** relay mechanism of its own: envelopes,
receipts and exactly-once delivery stay in `rs/agent-teams/src/relay.rs`.

* `agentctl-discord-plugin` (`chat-subscription.discord`) polls the configured
  channels and their native Discord threads over the Discord REST API and speaks
  `agentctl-chat-subscription` v1. Sender ids are Discord user ids. The cursor
  (`discord.v1;<channel>=<message>`, one entry per channel and per active thread
  read) advances only when the bridge commits.
* `agentctl-discord-outbound` is the bridge's `outbound_command`. It handles
  `send`, which makes sure the native thread exists and posts inside it (used for
  relay receipts too) or posts at channel level, `ensure_reaction` (followed by
  the ACK line, below), and the guarded `ensure_rejection`.

## Addressing (`src/addressing.rs`)

The bridge acts on a post only when its **text** @-mentions this host's bot
user id (`<@ID>`, compared as parsed snowflakes) or names a configured
`@alias`. Seeing a post, a reply-to, the API `mentions` array, or the bot's name
in text does not address it. A post addressing both bots is handled by each bot
for itself. A post addressed only to another bot draws nothing (the MSG-1 case
from 11/15). `<@BOT> agent=NAME@HOST: request` targets one agent: it is
delivered as the bridge's existing `!@NAME request` owner command. An unknown
agent, or another host when only this bot was addressed, is refused. Posts from
peer bots are relay posts for `agent-teams relay-in`, never prompts. This host's
own posts are never acted on.

## Bots that talk in prose (allowed bot senders)

A bot listed in the bridge's `allowed_senders` is classified like a person in
every channel: outside a listen channel it must still @-mention this bot (or
name an alias), and its post then becomes an ordinary request. Use this for
another host's coordinator bot that sends plain-text requests, or an owner's
voice-relay bot. Do not also list it in `peer_bots`: a peer bot's posts are
relay envelopes for `agent-teams relay-in`, never prompts, and the bridge
refuses a sender that is both. A bot that is not listed stays ignored even when
it mentions this bot.

## Listen channels (see every post)

A channel named in the backend setting `listen_channels` is bound to this host
alone, and the bridge sees **every** post in it: no mention is needed, and
posts by bots (a voice-relay bot, for example) and webhooks are classified like
a person's. Only this host's own posts are skipped. Admission is unchanged:
a post reaches the agent only when its author is in the bridge's
`allowed_senders`, so a bot is admitted only when it is listed there (and then
holds owner authority, like any allowed sender). Unaddressed chatter from a
sender that is not allowed is logged by the plugin and checkpointed, with no
rejection reaction; a post that @-mentions this bot from such a sender is
still refused with the reaction. Addressing still works inside a listen
channel (`<@BOT> agent=NAME@HOST: …`), replies join their root's thread, and a
peer bot's post is never a prompt. A listen channel must be one of the
subscription's `channel_ids` and must not be a relay channel; the plugin
refuses to start otherwise. The ACK line is posted only for posts that address
this bot; every admitted post still gets the bridge's acknowledgement reaction.

```json
"backend_configuration": {"schema": "agentctl.discord.v1", "data": {
  "bot_user_id": "<BOT_ID>", "host": "example-host",
  "listen_channels": ["<CHANNEL_ID>"], "token_file": "<TOKEN_FILE>"}}
```

## Gateway doorbell (`"gateway": true`)

With `"gateway": true` the plugin also holds a Discord Gateway connection
(`src/gateway.rs`), used only as a doorbell: a new guild post in a
subscribed channel or one of its known native threads wakes the REST poll at
once, so it is ordinarily seen within one REST poll (several calls, not one
round trip) instead of within `poll_seconds`. That is timing, not a delivery
promise: the page limit and the archived-thread cases below can still lose a
post, connected or not. A thread is its own channel and a
message event names no parent, so the plugin shares the thread ids its REST
listing found, and the gateway adds threads from `GUILD_CREATE`,
`THREAD_CREATE`, `THREAD_UPDATE` and `THREAD_LIST_SYNC` when their parent is
subscribed. A complete listing drops ids known before it that are no longer
active, keeping any learned during it, so the set stays bounded. This is
push-timed REST, not gateway ingest: an edit to an already-cursored post, a
delete and an inbound reaction produce no bridge event (the bridge contract
has none), and direct messages have no gateway intent. See `LIVE_TESTING.md`.
The posts themselves still come from the REST listing after the committed
cursor, so ordering, the cursor and every admission rule are exactly those of
polling mode. While the gateway is connected the plugin still sweeps each
channel every `sweep_seconds` (default 60) to cover a missed event; while it
is not connected it polls every `poll_seconds` as before.

| Setting | Default | Meaning |
|---|---|---|
| `gateway` | `false` | Hold the doorbell connection. |
| `gateway_state_dir` | `$HOME/.agentctl/discord-gateway` | Lock and session files (absolute path). |
| `gateway_url` | `wss://gateway.discord.gg/?v=10&encoding=json` | `ws://` only for a loopback test server. |
| `sweep_seconds` | 60 (10-600) | REST sweep interval while connected. |
| `identify_budget` | 50 (1-900) | IDENTIFYs allowed in any 24 hours. |

Guards:

- **One connection per bot per host.** The plugin takes an exclusive `flock`
  on `<state_dir>/gateway-<bot id>.lock` and refuses to start
  (`gateway_unavailable`) while another process holds it. Every process that
  opens a gateway on this token on this host must take the same lock; a
  process that does not (a Claude session's Discord channel plugin, for
  example) is not stopped by it, so stop that process first (see the cutover
  below).
- **Restarts RESUME.** The session id, resume URL and sequence number are kept
  in `<state_dir>/gateway-<bot id>.json`, and the connection is closed with a
  resumable code when the plugin stops, so a restart asks to resume instead of
  identifying. Discord may still refuse the session, and then it identifies
  once, inside the budget. Discord allows 1,000 IDENTIFYs per token per day
  and resets the token of a bot that exceeds it.
- **IDENTIFY budget.** Each IDENTIFY is recorded (before it is sent) in the
  same file. When `identify_budget` of them fall within 24 hours the gateway
  stops and the plugin keeps polling over REST.
- **Message Content intent.** The doorbell identifies with `GUILDS`,
  `GUILD_MESSAGES` and `MESSAGE_CONTENT`. If Discord refuses the privileged
  intent (close code 4014), or the token (4004), the subscription fails with
  `gateway_refused` instead of running on a misconfigured bot.
- **A refused configuration is not retried.** Every non-retryable failure
  above, the held lock and a bad token file included, ends the bridge once.
  The bridge writes `provider-fatal.json` in its state directory.
  That file holds the reason and a hash of `bridge.json`.
  A later `chat run` reads it before it contacts Discord.
  It then stops cleanly, so `Restart=on-failure` does not restart it.
  This holds for an installed unit, a drop-in, and a transient unit.
  It also holds when a unit has no start limit.
  The watch and restore read the same file for a unit they can recognise.
  They report the reason, and they run no `reset-failed` or `start`.
  `chat health` and `chat status` name the latch too.

  To recover, fix the cause first.
  A changed `bridge.json` is then tried once.
  Some fixes change no byte of that file.
  These include the portal intent with the same token.
  They also include a repaired token file, a released lock, and new code.
  For those, delete `provider-fatal.json` in the bridge state.
  Then start the bridge.
  Each edit earns one trial, so a wrong fix costs at most one IDENTIFY.
  A unit with `Restart=always` still starts the process again.
  The process refuses each time, and it sends no IDENTIFY.
- **Zombie connections.** An unacknowledged heartbeat ends the connection,
  which then resumes.

Two limits are built in, not guarded against:

- **No Gateway discovery and no sharding.** The plugin never calls
  `GET /gateway/bot`. A first connection goes to `gateway_url`, whose default
  is the hardcoded endpoint in the table above; only a resume uses the URL
  Discord sent in `READY`. So it never reads Discord's recommended `shards`
  or its `session_start_limit` (total, remaining, reset time, or concurrency),
  and `identify_budget` is a count of this plugin's own IDENTIFYs, not
  Discord's remaining allowance. The IDENTIFY carries no shard key: this is
  one unsharded connection, and a bot Discord requires to shard is not
  supported.
- **Direct messages have no intent.** The intents are `GUILDS`,
  `GUILD_MESSAGES` and `MESSAGE_CONTENT` only, so no direct message rings the
  doorbell. An unconfigured direct message is never read. A configured one
  (its channel id in `channel_ids`, usually also in `listen_channels` so it
  needs no mention) is read over REST, with no guild and so no native
  threads. While the gateway is connected that read waits for the
  `sweep_seconds` sweep, unless an unrelated guild post or a reconnect rings
  first. Turning the gateway on can therefore make a configured direct
  message slower than polling mode, where `poll_seconds` applies. See Item 24
  of `LIVE_TESTING.md`.

## Replacing a Claude session's Discord channel plugin (cutover)

The bridge can take over a bot token that a Claude session's Discord channel
plugin uses today. Polling mode opens no gateway, so it can run beside the
plugin on the same token (they share the REST rate budget, which polling uses
at about 0.2 calls a second per channel). The gateway doorbell must not: run
it only after the plugin is stopped.

1. **Polling first.** Configure the bridge for the channel with
   `listen_channels` (so it sees every post) and without `gateway`, start it,
   and check that posts reach the bound agent. The Claude plugin keeps running.
2. **Stop the Claude plugin.** In the coordinator session, disable the Discord
   channel plugin and restart the session without it (for example
   `--strict-mcp-config` with no Discord server, or turn the plugin off in its
   settings), then confirm no process still holds a gateway session on the
   token: `pgrep -af 'discord'` shows no plugin server.
3. **Turn on the doorbell.** Add `"gateway": true` to the bridge's backend
   configuration and restart the bridge. Its log shows no
   `gateway stopped` line; `ls <state_dir>` shows the lock and session files.
4. **Roll back** by removing `"gateway": true` (the bridge keeps polling) and
   re-enabling the Claude plugin. Never run both gateways at once for long:
   each holds a session, and every restart of either spends IDENTIFYs from the
   same daily allowance.

## Configuration

The one configuration under `examples/` is an `agentctl chat init`
configuration for a single host. **It uses two channels.** The bridge treats
a relay channel as relay-only: anyone but a listed peer bot posting there,
the owner included, is
refused (with the rejection reaction) and never typed. So the owner talks to
this host in an owner channel (`<OWNER_CHANNEL_ID>`, listed only in
`channel_ids`), and the two hosts' bots exchange envelopes in
#agent-teams-relay, which is in both `channel_ids` and `relay_channels`. The
bridge also requires the relay list to be repeated under
`backend_configuration.data.relay_channels` (channel and peer ids); the
plugin checks it against `peer_bots`. agentctl's test
`discord_example_config_admits_owner_requests_outside_the_relay_channel` admits
the shipped example through the real bridge.

The bot token is read from a dotenv file (`token_file`, `token_key`; default
key `DISCORD_BOT_TOKEN`) or from an environment variable (`token_env`). The
token reaches `curl` only through its standard input (`curl --config -`). It
never appears in argv, a log line or an error. Prefer a token used by nothing
else: another process using the same bot (a Claude session's Discord channel
plugin, for example) shares its rate budget and sees the same posts.

Discord limits a post to 2,000 characters. The helper refuses, rather than
splits, an over-long relay post (one with an `agent-teams-` fence), so set the
relay route's `max_post_bytes` to about 1900: neutralising mentions in the
visible text adds a few characters before the limit applies. Other replies are
split at line breaks, and a code fence crossing a break is closed and reopened
with its language, so long replies with code arrive whole. A one-line fence
(```` ```x``` ````) is ordinary text, and an opener line longer than half a post
is reopened as a bare fence.

curl 7.83 or later is needed for the rate-limit headers (`%header{}` in
`--write-out`); an older curl still works but reads only the 429 body.

## Markdown (`src/markdown.rs`)

Discord stores text byte-for-byte; unlike Slack, it does not rewrite links, so
the relay needs no rescue on receipt. Visible text outside fences has its
mentions neutralised by default (`--text=mentions`). `--text=literal` escapes
markdown as well, and `unescape_markdown` is its exact inverse. Every post sends
`allowed_mentions: {"parse": []}`.

## Rejections

A post addressed to this host is refused with feedback, the bridge's rejection
reaction, in two cases: the sender is not an owner (`sender_not_allowed`), or an
owner named an `agent=` target this host refuses (`target_refused`): an agent it
does not have (when `local_agents` is set), another host when only this bot was
addressed, or a malformed `agent=` header. The plugin log names which.

`ensure_rejection` reacts only after reading that exact message back from
Discord and finding a person as its author: the author id equals the request's
`sender_id`, the author is not marked `bot` or `system`, the post has no
`webhook_id`, and it is an ordinary message. Anything else answers
`author_not_human` and adds nothing. Each operation id is bound, before any
write, in the `--ledger` directory's `rejections/<id>.json`, so a retry cannot
target another message or sender and keeps its first emoji; a finished one
replays its receipt without contacting Discord. Without `--ledger` the action is
refused.

## ACK line (`--ack-host`)

The bridge acknowledges a request with a reaction once it has durably admitted
it, and Discord attributes a reaction only to the bot that added it. With
`--ack-host=HOST --ack-bot-user-id=ID` (plus `--ack-alias`, `--ack-bridge-agent`
and, if the bridge's acknowledgement is not 👀, `--ack-emoji`), the outbound
helper follows that reaction with one reply line naming the host and agent:
`ACK example-host/lane-a: received`. The reaction and the line post in the same
place the request sits, inside its native thread when it has one. It re-reads the
post and applies the same addressing rule to find the agent (`agent=NAME@HOST`,
else the bridge agent; a reply inside an existing reply chain or native thread
names the host only, because the bridge may route it to an agent bound to that
thread). Because it is triggered by the
bridge's own acknowledgement, a post the bridge refuses never gets one. It is
best effort and carries no mention; relay posts get none. The helper reads the
request before reacting: if its acknowledgement is already there (the bridge
re-ran the operation), it posts no second line, however late, and reports
`already_present: true`. The read and the post share an 8 s budget, with
per-call timeouts cut to what is left and no rate-limit waits, so the line
cannot push the helper past the bridge's 25 s timeout.

## Peer-bot posts

A peer bot may post more than relay traffic in the relay channel. Only a post
with a line that opens an `agent-teams-` fence (envelope, receipt, announce),
or the relay's plain-text receipt, goes to `agent-teams relay-in`; that command
quarantines anything it cannot parse, so handing it a peer's chat would raise
an alarm for every reply. Prose that merely names the channel or a fence is not
relay traffic.

## Native threads and thread roots

A send into a thread first makes sure the native Discord thread exists — read the
thread, and only when there is none read the root for its name and create the
thread from it, reusing it when creation reports it already exists — then posts
inside it. Opening a bound thread needs no new bridge behaviour: the binding
acknowledgement is the first threaded send, and it opens the thread. A relay
receipt is a threaded send, so it lands inside the thread with its envelope text
untouched.

No message is dropped for a thread-permission failure. When thread creation is
refused for missing permission (or the thread exists but the bot may not send in
it, or the root is gone), the send falls back to posting in the channel as a reply
to the root, and the fallback is announced, never silent: the posted text carries
`[agentctl chat bridge] WARNING: _could not open a thread here (missing
permission); posted in the channel_`, and the helper logs a warning saying the
same. A relay post keeps its envelope untouched and carries the note as its own
following post. Once the permission is granted, the next threaded send opens the
thread; nothing needs repair by hand.

Inbound, the plugin also reads the native threads of its configured channels. It
learns each channel's guild from one channel read when it starts, lists active
threads once per guild each poll, and reads messages only from a thread whose
latest message has moved past what it already holds for it (its own cursor entry,
or its channel's held position for a thread never read), so an unchanged thread
costs no read and old thread history is not replayed. A thread that is archived
leaves the active set, stops being read and leaves the cursor, which stays bounded
by the channels and their active threads. A channel with no guild to learn is
never listed for threads. Admission, addressing and relay classification are the
configured channel's, unchanged, in a thread as in the channel; the message
identifier names the thread it sits in, where its reactions must go. The gateway
doorbell rings for subscribed channels and their known native threads (above),
so a known thread's post is ordinarily seen within one REST poll while it is
connected.

Archival is the exception, and the doorbell does not close it. Only active
threads are listed, and an archived thread is never read back. Unseen posts in
a thread archived while the bridge is down are lost. While it is connected the
post rings first, so loss there is a race the REST poll may win: the archive
must beat that poll's read of the thread, and a complete listing must then see
the thread gone and drop its cursor entry. If the thread is later unarchived it
is read again from its parent channel's position, so the post is lost for good
once that position has moved past it, and it is never read at all if the thread
stays archived. A post in a thread the doorbell does not know yet does not
even ring.
Item 20 of `LIVE_TESTING.md` times the downtime case, not that race.

A Discord reply chain is the same bridge thread as the native thread of the same
root, keyed by that root message, so a conversation that began as a reply chain
and continues in a native thread stays one bound thread. Replies posted as a
chain before native threads stay in the channel; Discord cannot move them. The
plugin remembers recent roots; for a reply whose parent it does not know (after a
restart, for instance) it reads the parent chain back from Discord, at most 8
messages, so a restart does not split a thread.

## Robustness

A listed message that does not parse is checkpointed past, never fatal, so one
bad item cannot wedge the cursor. A rate limit or server error during the
initial baseline backs off like a poll (heartbeats continue meanwhile); only a
401 or 403 ends the subscription.

## Polling, latency and the rate budget

Each poll is one `GET /channels/{id}/messages?after=<cursor>&limit=100` per
channel, one active-thread listing per guild, and one message read per thread
whose latest message moved; learning a channel's guild is one channel read at the
start, and heartbeats make no call (the fake-provider tests count the calls).

**One page a poll, and a gap over 100 may be lost for good.** There is no
continuation inside a poll: a channel and a moved thread each get that one
100-message page after its held position, and nothing asks for the next
page until a later poll. What that costs depends on which 100 Discord
returns, and no live
run has settled it here. If it is the oldest 100 after the cursor, later polls
drain the rest in order. If it is the newest 100, the committed cursor moves
past everything between, and those posts are permanently lost: no backfill
reads behind the cursor. The gap needs no downtime, only more than 100 unseen
posts in one channel or one thread between two reads of it, and the doorbell
does not change the page. Until Item 19 of `LIVE_TESTING.md` sees the IDs,
treat a gap over 100 as a permanent-loss risk, not as covered. The latency
figures below are for an ordinary post inside one page.

At the default `poll_seconds: 5`:

| Quantity | Value |
|---|---|
| List calls per channel per bot | 12 a minute (0.2 a second) |
| Discord's global limit per bot | 50 a second |
| Time until a new post is seen | at most 5 s plus one REST poll; 2.5 s on average |
| Owner to the other host's agent, via the relay | at most two poll intervals plus the bridge's own delivery |
| Posts per owner request | the reply's chunks, plus one ACK line with `--ack-host` |

`poll_seconds` accepts 2-60. Discord publishes the per-route bucket on every
response rather than documenting it, so the transport reads
`X-RateLimit-Remaining` and `X-RateLimit-Reset-After` and stops calling until a
bucket that reached zero has reset. A 429 holds every later call for its
`retry_after` without contacting Discord again. The subscription moves its next
poll to `retry_after` (never sooner than `poll_seconds`); other retryable
failures back off 30 s. The outbound helper waits out a `retry_after` of at most
5 s once and retries with the same nonce; a longer one is returned as
`rate_limited`, retryable, `not_applied`. Refusing early keeps the bot clear of
Discord's invalid-request limit (10,000 responses of 401, 403 or 429 in 10
minutes). A 401 or 403 ends the subscription instead of polling on. A reply whose thread
root is unknown costs up to 8 extra reads, once. These
figures follow from Discord's published limits
(<https://discord.com/developers/docs/topics/rate-limits>) and the call counts
above; no live traffic has measured them yet.

The Gateway doorbell above cuts an ordinary guild post's latency to one REST
poll while connected, and raises a configured direct message's to the sweep
(above). It does not remove REST: the sweep still covers a missed event inside
one page, and REST after the committed cursor is still the only ingest path.

## Discord permissions

The bot needs, in each configured channel: View Channel, Read Message History,
Send Messages, Create Public Threads, Send Messages in Threads and Add
Reactions. Without Create Public Threads a threaded send still lands in the
channel with its warning note, above. Its application must
also have the **Message Content** privileged intent enabled in the Discord
Developer Portal: without it Discord returns empty text for posts that do not
mention the bot, which includes every relay post from the peer bot.

## Not yet done

A live two-host end-to-end check (`LIVE_TESTING.md` is the checklist; no live
Discord connection has proven the thread doorbell yet), inbound reactions,
edits and deletes, direct-message push, `GET /gateway/bot` discovery and
sharding, a continuation page for a gap over 100, and archived-thread
backfill (the limits are spelled out above: one page a poll, a
configured direct message on the sweep, and archival, where the connected
case is a race the poll may win).

A real release services snapshot is also unproven by anything in this tree's
tests: fake builds and plugin fixtures do not prove one. It counts as proven
only for a named commit, and only with Item 5's evidence for that exact
commit — a builder built from it, a fresh build answering `"built": true`,
`snapshot.json` naming it and the Discord files, hashes and sizes that agree
on disk, and the snapshot's own `agentctl` naming it. A build of another tip,
or a hand-built live run, is not that evidence.

Inline code spans (single backticks) still count as the owner's own words for
addressing; fenced blocks and quotes do not.
