# Live testing the Discord bridge

This checklist is for #360 chat-discord-provider.
It tests the work in progress against real Discord.
Nothing here is a claim that a test has passed.
Record what you see, including a failure.

The bridge uses the Discord Gateway as a doorbell.
A Gateway event makes it read new posts over REST at once.
The post still comes from REST, after the saved cursor.
So this is push-triggered REST, not direct Gateway message delivery.
While the Gateway is connected, a slow REST sweep still covers a missed event.
While it is not connected, REST polling covers the same ground.

One poll is not one REST round trip.
It calls Discord in turn, with one message list per subscribed channel.
It then lists the active threads once per guild.
It also reads each active thread that needs catching up.
Learning a channel's guild can add a call.
Resolving an unknown reply chain can add more calls.

Use a private test server, disposable agents, and new state.
Do not use a production bot, channel, token, or bridge state.
This checklist does not test the two-host relay.

## Official Discord references

- [Gateway](https://docs.discord.com/developers/events/gateway)
- [Gateway events](https://docs.discord.com/developers/events/gateway-events)
- [Rate limits](https://docs.discord.com/developers/topics/rate-limits)
- [Threads](https://docs.discord.com/developers/topics/threads)
- [Permissions](https://docs.discord.com/developers/topics/permissions)
- [Message](https://docs.discord.com/developers/resources/message)

## Evidence rules

Give every test post a unique marker, such as `LIVE360-CHANNEL-1`.
For each item, save:

- the date and time, with the time zone;
- the code commit and the relevant configuration, with secrets removed;
- channel, thread, message, and author IDs;
- the marker and who posted it;
- posted, admitted, and acknowledged times where timing matters;
- the exact bridge log lines for the item;
- a screenshot or a plain list of the reactions and replies you saw;
- pass, fail, or inconclusive, and why.

`agentctl --registry "$REGISTRY" chat latency --bridge-state "$BRIDGE_STATE" --json`
gives the bridge record.
It includes the provider post time and the admission time.
Use it for timings.
A stopwatch is only a check on that record.

Never save a bot token or a webhook URL in the evidence.
Do not save the Gateway session ID or resume URL either.
IDs for servers, channels, threads, messages, and users are not secrets.
Still, keep the raw evidence private if the test server is private.

Tell both test agents this rule before you start:

> For a marker that starts with `LIVE360-`, do not send a chat reply.
> The one exception is `LIVE360-REPLY-REQUEST`.

This stops an agent reply from ringing the doorbell during a timing test.
The bridge acknowledgement still shows that a post was admitted.

### Paths, registry, log, start, and clean stop

These words mean the same thing in every item.
Set them once, in every terminal you use for the run:

```bash
TEST_DIR=/absolute/path/to/a-new-private-test-dir
REGISTRY="$TEST_DIR/.agentctl"
BRIDGE_STATE="$TEST_DIR/bridge"
BRIDGE_CONFIG="$TEST_DIR/bridge.json"
BRIDGE_LOG="$TEST_DIR/bridge.log"
EVIDENCE="$TEST_DIR/evidence"
export TEST_DIR REGISTRY BRIDGE_STATE BRIDGE_CONFIG BRIDGE_LOG EVIDENCE
install -d -m 700 "$TEST_DIR" "$EVIDENCE"
```

`$REGISTRY` is the one agent registry for this run.
The two disposable agents are registered there, nowhere else.
Every `agentctl` command below passes `--registry "$REGISTRY"`.
Never let a command guess a registry from the current directory.
`AGENTCTL_HOME` is a different thing: the plugin home.
Item 5 sets it, for the hand-built route or for a snapshot.
Do not use the default plugin home, and do not confuse the two paths.
The token file, Gateway state, outbound ledger, and evidence also live
under `$TEST_DIR`, unless an item names a distinct path under it.

The bridge log is `$BRIDGE_LOG`.
It is append-only for the whole run: do not edit or truncate it.
Some plugin lines carry no time of their own, so mark each boundary:

```bash
printf '%s operator: ITEM-OR-EVENT\n' "$(date --iso-8601=seconds)" >>"$BRIDGE_LOG"
```

Write such a marker before each item, start, and stop.
Read the log from a second terminal, for example with `tail -f`.

Run the bridge in the foreground in one terminal, not under a service
manager.
So nothing can restart it in a loop behind your back.
**Start the bridge** means exactly this, with Item 5's binary and
`AGENTCTL_HOME` in force:

```bash
printf '%s operator: start\n' "$(date --iso-8601=seconds)" >>"$BRIDGE_LOG"
agentctl --registry "$REGISTRY" chat run \
  --bridge-state "$BRIDGE_STATE" >>"$BRIDGE_LOG" 2>&1
```

An item with its own state and log names those paths instead.
After each start, record both process IDs from the second terminal:

```bash
pgrep -af 'chat run|agentctl-discord-plugin'
```

The bridge line must name this item's state path.
The plugin is the `agentctl-discord-plugin` child that start made.

**Stop the bridge cleanly** means all of this:

1. Press Ctrl-C once in its terminal, or send `SIGTERM` to the exact
   bridge process ID. Do not signal the plugin first.
2. Wait at most 30 seconds for the shell prompt to return.
3. Confirm that both recorded process IDs are gone.
4. Record the exit status and write the stop marker to the log.

Closing the terminal, `SIGKILL`, and a service-manager stop are not a
clean stop here.
If either process is still alive after 30 seconds, that is a failure.
Record it and use the stop conditions below before you kill anything.
The Gateway lock file stays on disk after a clean stop.
The lock itself is the open file, so the kernel released it at exit.
Never delete the lock file to make a start succeed.

### Global stop conditions

These override every item.
If one occurs, do not start the next item and do not restart to see if
it happens again.
Stop the bridge cleanly at once, unless the bridge is already down.
Keep the log, state, session summary, and process list as they are.
Record the item as fail or inconclusive, with the measured fact.
Resume the run only after you can name the cause in the report.

- **IDENTIFY jump.** The count rises by two or more around one start or
  one reconnect. Or it rises while the bridge runs quietly, with no
  restart and no network cut. Or the main bot's count for this run
  reaches 20, well below the local budget of 50.
  Record session summaries before and after every start, so a jump
  cannot hide between items. One rise at a start is a result to record,
  not a stop condition.
- **Duplicate or reply loop.** One marker is admitted or delivered
  twice. Or one post gets a second ACK line. Or the bot or an agent
  makes two posts that no item asked for, or keeps posting at all.
- **Wrong bot, channel, or agent.** A reaction, ACK line, or reply
  appears outside the test channels of the item. Or it comes from a bot
  the item did not name. Or a marker reaches an agent outside
  `$REGISTRY`, or any agent the item did not name.
- **Token in a log.** The bot token, a webhook URL, or a Gateway session
  ID appears in a log, an argument list, a screenshot, or evidence.
  Do not publish that evidence. Reset the token or delete the webhook
  first, then find how the copy was made.
- **Repeated reconnects.** Three or more reconnect lines appear in
  10 minutes outside the planned cut in Item 15.
  Count `gateway connection lost` and `gateway reconnecting` lines
  together, one count per line.
  Or the bridge or plugin exits and returns without you starting it.
  One such line inside a timing window makes that window inconclusive,
  because a reconnect can ring the doorbell itself.

### How to prove push, not a poll

This run sets `poll_seconds` to 60 and `sweep_seconds` to 600.
Those are test values, not suggested production values.
Use this anchored window for Items 8, 9, and 10:

1. Keep both subscribed channels quiet.
2. Post a warm-up mention in the mention channel.
   It must get its ACK line within 10 seconds.
   If it does not, stop and record that failure first.
3. Let `A` be the time the ACK line appeared.
   Post nothing else in either subscribed channel.
4. At `A + 20 seconds`, post the test marker.
5. The marker should be admitted within 10 seconds.
   So it should be admitted by `A + 30 seconds`.

A poll saw the warm-up, so the earliest disconnected poll is at
`A + 50 seconds` or later.
The connected sweep is much later.
Admission by `A + 30 seconds` therefore proves an event rang the doorbell.
If admission is slower but still before `A + 50 seconds`, record both facts:
push worked, but the 10-second target did not.
Do not post a trigger message to help a late marker.
Wait at least 2 minutes and record when it finally arrived.

### How to record the Gateway session without secrets

The session file is `<gateway_state_dir>/gateway-<bot-user-id>.json`.
This command prints a short hash, the sequence number, and the IDENTIFY count.
It does not print the session ID:

```bash
python3 -c '
import hashlib, json, sys
d = json.load(open(sys.argv[1]))
s = d.get("session_id") or ""
print("session", hashlib.sha256(s.encode()).hexdigest()[:12] if s else None,
      "seq", d.get("seq"), "identifies", len(d.get("identifies") or []))
' /absolute/path/to/gateway-BOT_USER_ID.json
```

The same hash and the same IDENTIFY count after a reconnect show a resume.
A count that rises by one shows a new IDENTIFY.

## 1. Make a dedicated bot application

- [ ] **Setup:** A private Discord server that you control.
  Make two text channels, such as `#bridge-mention` and `#bridge-listen`.
  Turn on Developer Mode in the Discord client, so you can copy IDs.
  You also need a second human account for Item 13.
  That person must see the test channels, but must not be an allowed sender.
- [ ] **Action:** In the Discord Developer Portal, make a new application.
  It is only for this bridge test.
  Add a bot to it.
  Leave the bot private if the portal offers that choice.
  Do not reuse a bot that another bridge, plugin, or script uses.
  Copy the application ID and the bot user ID that the portal shows.
- [ ] **Exact expected:** One new application and one new bot.
  No other process has its token.
  No other process will open a Gateway connection with that token.
- [ ] **Evidence:** Application ID, bot user ID, server ID, and channel IDs.
  Do not capture the token, even in a screenshot.

## 2. Turn on Message Content and grant only the needed permissions

- [ ] **Setup:** The application from Item 1, not yet in the server.
- [ ] **Action:** In the Developer Portal bot settings, turn on the
  **Message Content Intent**.
  It is a privileged intent.
  Presence and Server Members are not needed.
  Then use the portal OAuth2 URL generator with the `bot` scope.
  Select only these permissions, or enter the integer below.
  Invite the bot to the private test server.
  Check both channels for a channel override that removes a permission.

  | Permission | Bit | Value |
  |---|---:|---:|
  | Add Reactions | `1 << 6` | 64 |
  | View Channel | `1 << 10` | 1024 |
  | Send Messages | `1 << 11` | 2048 |
  | Read Message History | `1 << 16` | 65536 |
  | Create Public Threads | `1 << 35` | 34359738368 |
  | Send Messages in Threads | `1 << 38` | 274877906944 |
  | **Total** | | **309237713984** |

- [ ] **Exact expected:** Message Content is on before the first start.
  The bot can see both test channels.
  It has all six permissions in both channels.
  It does not have Administrator or Manage Messages.
  The code identifies with intents `33281`.
  That is `GUILDS` (1), `GUILD_MESSAGES` (512), and
  `MESSAGE_CONTENT` (32768).
- [ ] **Evidence:** A screenshot of the intent switches, with no token shown.
  Also save the permission integer and the bot role permissions.
  Note any channel override.

Without Message Content, REST text can be empty for a post that does not
mention the bot.
The Gateway also refuses to run.
Item 17 tests that refusal with a separate throwaway application.
Do not turn the intent off on this main test bot.

## 3. Store the token in a file and keep it out of command lines

- [ ] **Setup:** A private test directory on the test machine.
  Use mode `0700` for the directory.
- [ ] **Action:** Reset or reveal the token in the Developer Portal once.
  Put it in a token file with a text editor.
  Do not type it in a shell command, because shell history and the process
  list can keep it.
  The file is `$TEST_DIR/token`.
  It holds one line, `DISCORD_BOT_TOKEN=` and then the token.
  Set the file mode to `0600`.
  Point `token_file` and the outbound `--token-file=` at that file.

  An environment variable is the other supported choice.
  Use `token_env` for the plugin and `--token-env=` for the helper.
  List the variable name in `subscription_environment` and in the outbound
  command `environment` list.
  Set the value through your service or secret store, not on a command line.
  Set a token file or a token environment name, not both.
  The rest of this checklist assumes a token file.
- [ ] **Exact expected:** Only the token file holds the token.
  The bridge configuration holds only the file path.
  The plugin passes the token to `curl` on standard input.
  So the token is not in any argument list, log line, or error.
- [ ] **Evidence:** The token file path and mode, from `stat`.
  Do not save the file or its contents.
  Item 25 checks the logs and process list at the end.

## 4. Check the shared-token and one-Gateway rule

- [ ] **Setup:** The dedicated token from Item 3.
  List the processes on the test machine that could use Discord.
- [ ] **Action:** Confirm that no chat plugin, script, or second bridge uses
  this token.
  Do this on every machine that could hold a copy.
  Keep it that way for the whole run.
- [ ] **Exact expected:** This bridge holds the only Gateway connection for
  the token.
  On this machine, it also holds an exclusive lock file in
  `gateway_state_dir`.
  A second copy of this plugin with the same bot and state directory refuses
  to start the Gateway.
  That lock cannot stop another program, another state directory, or another
  machine.
  Two Gateway clients on one token also share one IDENTIFY allowance.
  Discord allows 1,000 IDENTIFYs per token in 24 hours.
  This plugin stops the Gateway at its own lower budget, 50 by default.
  The REST poll then carries on.
  Shared REST use also shares rate limits, even with no Gateway.
- [ ] **Evidence:** The process list you checked, with secrets removed.
  After the first start, save the lock file name and the session summary.
  Do not save the session file itself.

## 5. Build and install the plugin and the outbound helper

- [ ] **Setup:** A clean checkout at the tip under test.
  All work in progress is committed, because a snapshot builds the
  committed tree only.
  Pick one route below, hand-built or snapshot, and record which.
  Use a test account or a test machine.

  ```bash
  CHECKOUT=/absolute/path/to/the/checkout/under/test
  TIP=$(git -C "$CHECKOUT" rev-parse HEAD)
  git -C "$CHECKOUT" status --porcelain   # must print nothing
  export CHECKOUT TIP AGENT_UTILS_CHECKOUT="$CHECKOUT"
  cd "$CHECKOUT"
  ```
  `curl` 7.83 or later is preferred, for the rate-limit headers.
  An older `curl` still works, but it reads only the 429 body.
  Both programs use `/usr/bin/curl` unless the configuration says otherwise.
  Check that file, not another `curl` that may be first on `PATH`.
- [ ] **Action:** Do not use copied examples from another machine.
  They can hold another person's IDs and paths.

  **Route A, hand-built.** This also makes the builder that Route B needs:

  ```bash
  export AGENTCTL_HOME="$TEST_DIR/agentctl-home"
  AGENTCTL_SOURCE_COMMIT="$TIP" AGENTCTL_SOURCE_DIRTY=0 \
    cargo build --release --locked --manifest-path rs/Cargo.toml \
    -p agentctl -p chat-subscription-discord
  install -d -m 700 "$AGENTCTL_HOME" "$AGENTCTL_HOME/plugins" \
    "$AGENTCTL_HOME/plugins/discord" "$TEST_DIR/test-bin"
  install -m 700 rs/target/release/agentctl-discord-plugin \
    "$AGENTCTL_HOME/plugins/discord/"
  install -m 600 rs/chat-subscription-discord/manifest.json \
    "$AGENTCTL_HOME/plugins/discord/"
  install -m 700 rs/target/release/agentctl "$TEST_DIR/test-bin/"
  install -m 700 rs/target/release/agentctl-discord-outbound \
    "$TEST_DIR/test-bin/"
  export PATH="$TEST_DIR/test-bin:$PATH"
  export OUTBOUND="$TEST_DIR/test-bin/agentctl-discord-outbound"
  command -v agentctl
  agentctl --version
  ```

  Copy real files, not symbolic links.
  `command -v` must name `$TEST_DIR/test-bin/agentctl`, not an older copy.
  Its `--version` must name `$TIP` and must not say dirty.

  **Route B, services snapshot.** A real release snapshot is an unproven
  precondition, not a fact this checklist may assume.
  Unit tests, fake builds, plugin fixtures, and an older snapshot do
  not prove one.
  So run a fresh real build here, or cite a build someone already ran
  only when its evidence meets every line below for this same `$TIP`.
  If the tip moved since that build, it no longer counts.
  With neither, use Route A and report the snapshot as not run.

  The builder must be this work in progress itself.
  Use the Route A `agentctl`, whose `--version` names `$TIP`, to run
  the build.
  An installed or `PATH` `agentctl` is not the builder, however new it
  looks: it may lack this tip's snapshot logic.
  Use a new, empty services root, so no snapshot can be reused:

  ```bash
  install -d -m 700 "$TEST_DIR/services-root"
  test -z "$(ls -A "$TEST_DIR/services-root")"
  "$TEST_DIR/test-bin/agentctl" --registry "$REGISTRY" services \
    --root "$TEST_DIR/services-root" build \
    --from "$CHECKOUT" --revision "$TIP" \
    >"$EVIDENCE/snapshot-build.json"
  cat "$EVIDENCE/snapshot-build.json"
  ```

  Require all of this, and save it as the snapshot evidence:

  - exit status 0 from the real release build, with its date;
  - `"built": true` in that JSON, never a reused `"built": false`;
  - its `commit` is `$TIP`, and its `path` is under the new root;
  - `snapshot.json` in that path also names `commit` as `$TIP`;
  - its `files` records `bin/agentctl`, `bin/agentctl-discord-outbound`,
    `home/plugins/discord/agentctl-discord-plugin`, and that plugin's
    `manifest.json`, each with a SHA-256 and a size;
  - `sha256sum` and `stat` on disk agree with every recorded value;
  - the snapshot's `bin/agentctl --version` names `$TIP`.

  Let `SNAPSHOT` be the `path` from that JSON, not a guessed path.
  Then run only the snapshot's files for the rest of the run:

  ```bash
  export SNAPSHOT="<the exact path value from the build JSON>"
  export AGENTCTL_HOME="$SNAPSHOT/home"
  export PATH="$SNAPSHOT/bin:$PATH"
  export OUTBOUND="$SNAPSHOT/bin/agentctl-discord-outbound"
  command -v agentctl
  agentctl --version
  ```

  Item 6 must point `bridge.json` at that same snapshot helper.
  A refresh would not do it for you, because the outbound helper is
  part of the bridge configuration.
  Do not mix snapshot and hand-built files in either route.
  The Route A builder binary is the one exception, and only as builder.

  **Both routes.** Keep the chosen binary directory first on `PATH`.
  Keep `AGENTCTL_HOME` and `OUTBOUND` set in every terminal.
  Run this with the `AGENTCTL_HOME` the bridge will use:

  ```bash
  agentctl --registry "$REGISTRY" capabilities
  ```

  Require a `discord` entry in `chat_subscriptions.plugins.discovered`.
  A `discord-rest-poll` entry does not count as that plugin.
  It is under `chat_subscriptions.reference_backends`, and it is always there.
  It is there even when no Discord plugin is installed.
  Make two disposable agents, registered in `$REGISTRY` only.
  This checklist calls them `test-coordinator` and `test-worker`.
  Give both the `LIVE360-` reply rule above.
- [ ] **Exact expected:** `chat_subscriptions.plugins.discovered` holds `discord`.
  That entry names the capability `chat-subscription.discord`.
  It also names the executable `agentctl-discord-plugin`.
  Its manifest and executable are private files that you own.
  The outbound helper is at `$OUTBOUND`, the path Item 6 will name.
  On Route B, that helper, the plugin, and `agentctl` are all the
  snapshot's, and `snapshot.json` names `$TIP`.
  Nothing is running yet.
- [ ] **Evidence:** Route, `$TIP`, build command, `agentctl --version`,
  `/usr/bin/curl --version` first line, and the file paths and modes.
  On Route B, also the builder's `--version`, the build JSON with
  `"built": true`, `snapshot.json`, and the hash and size check.
  On Route A, this run proves no snapshot.
  Cite the evidence above if a real build of `$TIP` was proven apart
  from it, and say so plainly if none was.
  Save the discovered `discord` entry, not only the reference entry.
  Save the plugin discovery or configuration error in full if it fails.

## 6. Configure one mention channel and one listen channel

- [ ] **Setup:** Four extra test actors, all limited to the test server:
  - an allowed bot, from its own test application, with no Gateway client;
  - an allowed webhook in the listen channel;
  - an unlisted webhook in the listen channel, for rejection and bulk posts;
  - the second human from Item 1, who is not an allowed sender.

  Keep the allowed bot token and both webhook URLs in `0600` files.
  A small local script may post for the bot and the webhooks.
  It must read each secret from its file, never from an argument.
  Have the allowed bot and each webhook post one setup message now.
  Copy the author ID that Discord shows for each message.
  For a webhook, the configuration lists the message author ID.
  Do not guess it from the webhook settings.

  An allowed bot or webhook holds the same authority as any allowed sender.
  Use it only in this private test.
  Do not list the allowed bot as a peer bot.
  There is no relay channel in this run.
- [ ] **Action:** Write a new bridge configuration.
  Replace every value in angle brackets.
  IDs are strings, not numbers.

  ```json
  {
    "subscription_plugin": "discord",
    "channel_ids": ["<MENTION_CHANNEL_ID>", "<LISTEN_CHANNEL_ID>"],
    "allowed_senders": ["<YOUR_USER_ID>", "<ALLOWED_BOT_USER_ID>",
                        "<ALLOWED_WEBHOOK_AUTHOR_ID>"],
    "agent_name": "test-coordinator",
    "agent_label": "Discord test coordinator",
    "outbound_enabled": true,
    "backend_configuration": {
      "schema": "agentctl.discord.v1",
      "data": {
        "bot_user_id": "<BOT_USER_ID>",
        "host": "test-host",
        "aliases": ["discord-test"],
        "local_agents": ["test-coordinator", "test-worker"],
        "listen_channels": ["<LISTEN_CHANNEL_ID>"],
        "token_file": "<ABSOLUTE_TOKEN_FILE>",
        "token_key": "DISCORD_BOT_TOKEN",
        "poll_seconds": 60,
        "gateway": true,
        "gateway_state_dir": "<ABSOLUTE_TEST_DIR>/discord-gateway",
        "sweep_seconds": 600
      }
    },
    "outbound_command": {
      "executable": "<THE $OUTBOUND VALUE FROM ITEM 5>",
      "arguments": [
        "--channel=<MENTION_CHANNEL_ID>",
        "--channel=<LISTEN_CHANNEL_ID>",
        "--token-file=<ABSOLUTE_TOKEN_FILE>",
        "--ledger=<ABSOLUTE_TEST_DIR>/discord-outbound",
        "--timeout-seconds=10",
        "--ack-host=test-host",
        "--ack-bot-user-id=<BOT_USER_ID>",
        "--ack-alias=discord-test",
        "--ack-bridge-agent=test-coordinator"
      ],
      "environment": [],
      "timeout_millis": 25000,
      "shutdown_grace_millis": 2000
    }
  }
  ```

  There is no `require_mention` key.
  `listen_channels` is the setting that removes the mention need.
  `<ABSOLUTE_TEST_DIR>` is `$TEST_DIR`, spelled out.
  `<ABSOLUTE_TOKEN_FILE>` is `$TEST_DIR/token`, spelled out.
  The executable is `$OUTBOUND`, spelled out.
  On Route B that is the snapshot's `bin/agentctl-discord-outbound`.
  Check it by eye before you continue.
  A hand-built helper left in `bridge.json` would still run, and the
  run would prove nothing about the snapshot's helper.
  Write the file at `$BRIDGE_CONFIG` and set its mode to `0600`.
  Create the bridge state, but do not start the bridge yet:

  ```bash
  agentctl --registry "$REGISTRY" chat init \
    --bridge-state "$BRIDGE_STATE" \
    --config "$BRIDGE_CONFIG"
  ```
- [ ] **Exact expected:** Configuration succeeds.
  The mention channel is in `channel_ids` only.
  The listen channel is in both `channel_ids` and `listen_channels`.
  Neither channel is a relay channel.
  The stranger and the unlisted webhook are not allowed senders.
  The test timings are a 60-second disconnected poll and a 600-second sweep.
- [ ] **Evidence:** The full configuration with IDs kept and secrets absent.
  The token file path may stay.
  Also save the actor list: name, kind, and author ID for each actor.

## 7. Baseline: old posts are not replayed

- [ ] **Setup:** Bridge state is new and the bridge has never run.
  In the mention channel, post `LIVE360-OLD-ROOT` with no mention.
  Make a public thread from it and keep the thread active.
  In that thread, mention the bot with `LIVE360-OLD-THREAD`.
  Back in the mention channel, mention the bot with `LIVE360-OLD-MENTION`.
  In the listen channel, post `LIVE360-OLD-LISTEN` with no mention.
- [ ] **Action:** Start the bridge, as defined above.
  That is the foreground command, appending to `$BRIDGE_LOG`.
  Record the bridge and plugin process IDs.

  Wait 2 minutes.
  Post nothing in either subscribed channel.
- [ ] **Exact expected:** No old marker reaches an agent.
  No old post gets a reaction or an ACK line.
  A fresh channel starts at its newest message.
  Its active threads start at their newest messages too.
  The Gateway lock and session files exist.
  The session summary shows one IDENTIFY.
  There is no `gateway stopped` log line.
- [ ] **Evidence:** All old message and thread IDs, the start time, and the log.
  Save the latency or request list that shows no old marker.
  Save the session hash, sequence number, and IDENTIFY count.

## 8. Channel push, mention, alias, and listen channel

- [ ] **Setup:** Item 7 passed and the bridge is still running.
  Both channels are quiet.
- [ ] **Action:** Use the anchored window above.
  The warm-up is a bot mention with `LIVE360-WARMUP-8`.
  At `A + 20 seconds`, mention the bot with `LIVE360-CHANNEL-1`.
  After that result is recorded, do these slower checks in order:
  - post `LIVE360-UNADDRESSED` in the mention channel, with no mention;
  - post `LIVE360-LISTEN-1` in the listen channel, with no mention;
  - post `@discord-test LIVE360-ALIAS` in the mention channel.

  The alias is plain text.
  Do not let the Discord client turn it into a user mention.
- [ ] **Exact expected:** `LIVE360-CHANNEL-1` is admitted within 10 seconds.
  That is before any disconnected poll or connected sweep was due.
  It gets the 👀 acknowledgement reaction from the bot.
  It also gets one reply line, `ACK test-host/test-coordinator: received`.
  The agent sees the marker once, without the bot mention as the request.
  `LIVE360-UNADDRESSED` reaches no agent and gets no reaction.
  `LIVE360-LISTEN-1` reaches the agent once and gets 👀.
  It gets no ACK line, because it did not address the bot.
  `LIVE360-ALIAS` reaches the agent once, with 👀 and one ACK line.
- [ ] **Evidence:** Warm-up and marker IDs, `A`, post time, and admission time.
  Save the latency records for all admitted markers.
  Save screenshots that show the reactions and ACK lines.
  State the measured push delay in seconds.

## 9. Existing native thread push after a restart

- [ ] **Setup:** The thread from Item 7 is still active.
  No one has posted in it since the baseline.
  Record the Gateway session summary.
- [ ] **Action:** Stop the bridge cleanly and start it again.
  Wait 30 seconds, then record the session summary again.
  Use the anchored window, with warm-up `LIVE360-WARMUP-9`.
  At `A + 20 seconds`, post inside the old thread.
  Mention the bot and use `LIVE360-THREAD-EXISTING`.
- [ ] **Exact expected:** The clean restart resumes the Gateway session.
  The session hash is the same and the IDENTIFY count does not rise.
  If the count rises, the thread test can still pass.
  But record that the restart used a new session.
  The thread marker is admitted within 10 seconds.
  So a thread message event rang the doorbell after the restart.
  It was not found by the 600-second sweep.
  The 👀 reaction and the ACK line are inside the thread.
  The ACK line is `ACK test-host: received`.
  It names the host only, because a thread may be bound to another agent.
  The old thread marker still does not arrive.
- [ ] **Evidence:** Thread ID, root ID, marker ID, and both session summaries.
  Save `A`, the post time, the admission time, and the thread screenshot.

## 10. Newly created native thread push

- [ ] **Setup:** Post `LIVE360-NEW-ROOT` in the mention channel.
  Do not mention the bot and do not make a thread yet.
  Wait 30 seconds so the bridge checkpoints the root.
- [ ] **Action:** Use a warm-up mention, `LIVE360-WARMUP-10`.
  Let `A` be its ACK line time.
  At `A + 20 seconds`, make a public thread from `LIVE360-NEW-ROOT`.
  Wait 10 seconds.
  Then post inside the new thread, mention the bot, and use
  `LIVE360-THREAD-NEW`.
- [ ] **Exact expected:** The marker is admitted within 10 seconds of its post.
  It is also admitted before `A + 50 seconds`.
  So the bridge learned the new thread while connected.
  A message in that thread rang the doorbell.
  It did not wait for the 600-second sweep.
  The 👀 reaction and `ACK test-host: received` are inside the new thread.
  The unmentioned root reaches no agent.
- [ ] **Evidence:** Root, thread, warm-up, and marker IDs.
  Save the thread creation time, `A`, post time, and admission time.
  Note who created the thread and how.

## 11. Reply chain

- [ ] **Setup:** The mention channel, with no native thread for this item.
- [ ] **Action:** Mention the bot with `LIVE360-REPLY-ROOT`.
  Wait for its ACK line.
  Use Discord reply on the root and post `LIVE360-REPLY-UNADDRESSED`.
  Do not mention the bot in that reply.
  Wait 30 seconds.
  Then reply to that second post, mention the bot, and use
  `LIVE360-REPLY-2`.
- [ ] **Exact expected:** A reply alone does not address the bot.
  So `LIVE360-REPLY-UNADDRESSED` reaches no agent and gets no reaction.
  `LIVE360-REPLY-2` reaches the agent once.
  The bridge records it in the same bridge thread as the root.
  It does not start a second bridge thread.
  Its ACK line is `ACK test-host: received`, with the host only.
- [ ] **Evidence:** The three message IDs and the parent ID of each reply.
  Save the bridge thread ID for the root and for `LIVE360-REPLY-2`.
  They must be the same string.

## 12. Allowed bot and allowed webhook

- [ ] **Setup:** The allowed bot and allowed webhook from Item 6.
  Their author IDs are in `allowed_senders`.
  Their secrets stay in their `0600` files.
- [ ] **Action:** Have the allowed bot mention the bridge bot in the mention
  channel.
  Use `LIVE360-ALLOWED-BOT`.
  Then have it post `LIVE360-ALLOWED-BOT-UNADDRESSED` with no mention.
  Have the allowed webhook post `LIVE360-ALLOWED-WEBHOOK` in the listen
  channel, with no mention.
  Wait 30 seconds after the last post.
- [ ] **Exact expected:** The allowed bot is treated like a person.
  Its addressed post reaches the agent once and gets 👀.
  Its unaddressed mention-channel post reaches no agent.
  The webhook post reaches the agent once and gets 👀.
  Neither post gets an ACK line.
  The ACK helper only writes that line for an addressed human post.
  No post is treated as relay traffic.
- [ ] **Evidence:** Author ID and message ID for each post.
  Save the request records and a screenshot of the reactions.
  Do not save the bot token, the webhook URL, or the posting script secrets.

## 13. Stranger rejection, and rejection reactions for humans only

- [ ] **Setup:** The second human and the unlisted webhook from Item 6.
  Neither author ID is in `allowed_senders`.
  The bridge has no temporary grant for either one.
- [ ] **Action:** Do these posts in order, with 30 seconds between them:
  - the stranger mentions the bot in the mention channel,
    with `LIVE360-STRANGER`;
  - the stranger posts `LIVE360-STRANGER-CHATTER` in the listen channel,
    with no mention;
  - the unlisted webhook mentions the bot in the listen channel,
    with `LIVE360-WEBHOOK-REJECTED`.
- [ ] **Exact expected:** No marker reaches an agent.
  `LIVE360-STRANGER` gets one ❌ reaction from the bridge bot.
  It gets no 👀 and no ACK line.
  `LIVE360-STRANGER-CHATTER` gets no reaction.
  The plugin logs that the listen channel post was not admitted, because the
  sender is not allowed.
  `LIVE360-WEBHOOK-REJECTED` also gets no ❌.
  The outbound helper reads the exact message back first.
  It adds a rejection reaction only for a verified human author.
  A bot, a system author, or a webhook gets `author_not_human` and no write.
- [ ] **Evidence:** Author and message IDs, screenshots of all three posts,
  and the bridge log lines.
  If the bridge log does not show `author_not_human`, say so.
  The missing ❌ is the live result.
  Do not invent a log line that was not there.

## 14. ACK, reactions, named agent, and outbound reply

- [ ] **Setup:** Both test agents are running and idle.
  `test-worker` is in `local_agents`.
  The reply rule allows a reply for this one marker.
- [ ] **Action:** In the mention channel, mention the bot first.
  On that same first line, add this text:

  ```text
  agent=test-worker@test-host: LIVE360-REPLY-REQUEST
  Reply with LIVE360-OUTBOUND-1 and one fenced code block that says ok.
  ```

  Then mention the bot with a refused target:

  ```text
  agent=no-such-agent@test-host: LIVE360-TARGET-REFUSED
  ```
- [ ] **Exact expected:** The first post goes to `test-worker`, once.
  It gets 👀 after durable admission.
  Its ACK line is `ACK test-host/test-worker: received`.
  A receipt reaction follows when the agent takes the prompt.
  Record the exact receipt emoji.
  It can show delivery time instead of ✅ if delivery was slow.
  The first threaded send opens a native thread from the request root.
  The agent reply lands inside that thread, once.
  It keeps the marker and the code fence.
  No mention in the reply pings anyone.
  The refused target reaches no agent.
  It gets ❌, no 👀, and no ACK line.
  The plugin log names `target_refused`.
- [ ] **Evidence:** Request, thread, ACK, reply, and refused message IDs.
  Save the agent name in each request record.
  Save a screenshot inside the thread and one in the channel.
  If the reply lands in the channel with a thread warning, save that warning.
  That is a failure for this item, because Item 2 granted thread permissions.

## 15. Network loss, RESUME, and IDENTIFY count

- [ ] **Setup:** The bridge runs in a virtual machine or on a test machine.
  You can cut its network without stopping the bridge process.
  You have Discord on another network, such as a phone.
  Record the Gateway session summary.
  Both channels are quiet.
- [ ] **Action:** Cut the test machine network for 90 seconds.
  Do not stop or restart the bridge.
  While the network is down, mention the bot from the other network.
  Use `LIVE360-WHILE-OFFLINE` in the mention channel.
  Restore the network and wait up to 3 minutes.
  Record the session summary again.
  Then run one anchored window with `LIVE360-AFTER-RESUME`.
- [ ] **Exact expected:** The log shows the Gateway connection was lost.
  It says the plugin is reconnecting, with a backoff time.
  REST poll failures during the cut are also normal.
  After the network returns, the session hash is the same.
  The IDENTIFY count does not rise.
  The sequence number does not go back.
  That is the RESUME result.
  `LIVE360-WHILE-OFFLINE` reaches the agent once, with 👀 and an ACK line.
  Delivery alone is not resume proof.
  A REST poll may find the post before the Gateway resume finishes.
  `LIVE360-AFTER-RESUME` then passes the anchored push window.
  If the IDENTIFY count rises by one, record a new session.
  Do not call that a resume.
- [ ] **Evidence:** Cut and restore times, the exact network method, and logs.
  Save both session summaries and the marker times.
  Save the IDENTIFY count before and after in plain text.

## 16. Invalid session and token reset: do not test these destructively

- [ ] **Setup:** The fake Gateway tests in this crate.
  No live Discord action is needed for this item.
- [ ] **Action:** Run the fake tests:

  ```bash
  cargo test --locked --manifest-path rs/Cargo.toml \
    -p chat-subscription-discord --test gateway
  ```

  Do not edit the live session file to force an invalid session.
  Do not send a made-up resume.
  Do not reset the main bot token.
  Do not spend IDENTIFYs to reach a Discord limit.
- [ ] **Exact expected:** The fake tests cover Gateway opcode 9.
  Opcode 9 is Invalid Session.
  When Discord says the session can resume, the code resumes.
  When it says the session cannot resume, the code drops the session.
  It may then IDENTIFY once, inside the local budget.
  The fake tests also cover a reconnect request before HELLO.
  They cover close code 4004 for a wrong or reset token.
  That close is a configuration failure, not a retry loop.
  The live run gives no evidence for opcode 9 or a token reset.
  Mark those two cases as fake-tested only.
  If opcode 9 happens by chance in Item 15, use the session summary.
  The same IDENTIFY count means resume.
  A count higher by one means a new IDENTIFY.
- [ ] **Evidence:** The full fake test output and the test names.
  State in the report that opcode 9 and token reset were not live-tested.

## 17. Close code 4014 in a throwaway application

- [ ] **Setup:** A second throwaway application and bot.
  Leave its **Message Content Intent** off.
  Invite it to the test server with the Item 2 permissions.
  Give it one new private channel, such as `#bridge-4014`.
  That channel is in no other configuration in this run.
  The main mention and listen channels are in no part of this one.
  Do not change the main test bot, its token, or its state.
  Stop the main bridge cleanly first, and record its session summary.
  So one bridge at a time uses `$REGISTRY` and its agents.

  Everything else is distinct too.
  Make `$TEST_DIR/4014/` at mode `0700` first, and keep in it:
  `bridge.json`, `bridge/` state, `bridge.log`, `token`, `gateway/`,
  and `outbound/` ledger.
  The token file is a new `0600` file holding only this bot's token.
  The registry, binaries, plugin home, and `$OUTBOUND` stay Item 5's.
  Write `$TEST_DIR/4014/bridge.json` at mode `0600`, spelled out:

  ```json
  {
    "subscription_plugin": "discord",
    "channel_ids": ["<4014_CHANNEL_ID>"],
    "allowed_senders": ["<YOUR_USER_ID>"],
    "agent_name": "test-coordinator",
    "agent_label": "Discord 4014 test",
    "outbound_enabled": true,
    "backend_configuration": {
      "schema": "agentctl.discord.v1",
      "data": {
        "bot_user_id": "<THROWAWAY_BOT_USER_ID>",
        "host": "throwaway-host",
        "aliases": ["discord-4014"],
        "local_agents": ["test-coordinator"],
        "token_file": "<ABSOLUTE_TEST_DIR>/4014/token",
        "token_key": "DISCORD_BOT_TOKEN",
        "poll_seconds": 60,
        "gateway": true,
        "gateway_state_dir": "<ABSOLUTE_TEST_DIR>/4014/gateway",
        "sweep_seconds": 600
      }
    },
    "outbound_command": {
      "executable": "<THE $OUTBOUND VALUE FROM ITEM 5>",
      "arguments": [
        "--channel=<4014_CHANNEL_ID>",
        "--token-file=<ABSOLUTE_TEST_DIR>/4014/token",
        "--ledger=<ABSOLUTE_TEST_DIR>/4014/outbound",
        "--timeout-seconds=10",
        "--ack-host=throwaway-host",
        "--ack-bot-user-id=<THROWAWAY_BOT_USER_ID>",
        "--ack-alias=discord-4014",
        "--ack-bridge-agent=test-coordinator"
      ],
      "environment": [],
      "timeout_millis": 25000,
      "shutdown_grace_millis": 2000
    }
  }
  ```

  There is no listen, relay, or peer-bot entry.
  The allowed bot, the webhooks, and the stranger are not senders here.
  Check by eye that no main channel ID, bot ID, token path, state path,
  or ledger path appears in the file.
  Then create only its state:

  ```bash
  agentctl --registry "$REGISTRY" chat init \
    --bridge-state "$TEST_DIR/4014/bridge" \
    --config "$TEST_DIR/4014/bridge.json"
  ```
- [ ] **Action:** Start this second bridge once, in the foreground.
  It uses its own state and log, as the start definition allows:

  ```bash
  printf '%s operator: item 17 start\n' "$(date --iso-8601=seconds)" \
    >>"$TEST_DIR/4014/bridge.log"
  agentctl --registry "$REGISTRY" chat run \
    --bridge-state "$TEST_DIR/4014/bridge" \
    >>"$TEST_DIR/4014/bridge.log" 2>&1
  ```

  Post nothing in `#bridge-4014`.
  Watch that log from the second terminal.
  Record the time the refusal line appears.
  Do not stop the bridge when that line appears, unless a global stop
  condition fires.
  A fatal Gateway result does not ring the doorbell.
  So the driver may not see it until its next heartbeat check.
  That can be up to about 30 seconds in this setup.
  Wait a full 90 seconds from the refusal line.
  In that time, the bridge must exit by itself with `gateway_refused`.
  If no refusal line appears within 90 seconds of the start, that is
  a failure too.
  Only after the full wait, stop a bridge that is still running cleanly
  by hand.
  That manual stop is a failure, not the expected end of this item.
  Start it no second time, whatever the result.
  Then start the main bridge again and wait 2 minutes.
  Record its session summary, so Item 18 begins with it running.
- [ ] **Exact expected:** Discord closes the Gateway with code 4014.
  The plugin log says the Gateway stopped as a configuration failure.
  It names 4014 and the Message Content privileged intent.
  Within 90 seconds of that line, the bridge exits by itself.
  The subscription fails with `gateway_refused`, with no manual stop.
  The bridge does not settle into quiet REST polling on a wrong setup.
  The throwaway session summary shows one IDENTIFY, the refused one.
  There is no repeated IDENTIFY beyond that one in the wait or after it.
  Two or more is the IDENTIFY-jump stop condition.
  Nothing is posted, reacted to, or delivered in any channel.
  The main bridge then runs again on its own state and log.
  Its session summary follows the usual restart rule.
  After the test, delete the throwaway application.
  Keep its `0600` token file until Item 25, so that scan can include it.
- [ ] **Evidence:** Throwaway application, bot, and channel IDs.
  Save its configuration, with secrets absent, and its whole log.
  Save the start, refusal, and exit times and the exit status.
  State whether a manual stop was needed.
  Save a screenshot of the intent being off, with no token shown.
  Save its session summary before you delete the state.
  Save the main session summaries from before and after the item.

This foreground item does not test watch or systemd.
Nothing here can restart the bridge, so it cannot show a restart loop.
A separate deployment test must show that a fatal configuration does
not loop under watch or systemd.
Do not report that result from this item.

For Items 18 and 19, bulk posts come from the unlisted listen webhook.
They have no mention, so each one logs as not admitted.
No bulk marker reaches an agent.
The posting script must:

- read the webhook URL from its `0600` file;
- post one message at a time, with no parallel requests;
- ask Discord to return the created message, so it can save the ID;
- wait for the full `retry_after` after a 429, then retry that one marker;
- save one line per marker, with the marker and message ID;
- never print the webhook URL.

The plugin log names message IDs, not marker text.
Use the saved marker-to-ID file to read the result.

## 18. Backfill after downtime: fewer than 100 posts

- [ ] **Setup:** The main bridge is running and both channels are quiet.
  The Item 9 thread is still active.
  Wait 30 seconds, then record the newest message ID in each channel.
  Stop the bridge cleanly.
- [ ] **Action:** While it is down, post 20 unlisted webhook messages in the
  listen channel.
  Use `LIVE360-GAP20-01` to `LIVE360-GAP20-20`, with no mentions.
  In the mention channel, mention the bot with `LIVE360-GAP20-AGENT`.
  In the Item 9 thread, mention the bot with `LIVE360-GAP-THREAD`.
  Start the bridge again and wait 2 minutes.
  Post nothing else.
- [ ] **Exact expected:** The gap fits one 100-message page in each place.
  Each message list asks for messages after the cursor, with a limit of 100.
  Do not expect only one list, or only one poll, for the whole item.
  A poll is several REST calls in turn, as the start of this file says.
  The bot's own ACK lines can ring the doorbell after the first poll.
  A READY or RESUMED ring can also cause another poll.
  Later polls can list the channels again, and any thread that moved again.
  Judge this item by the marker IDs, not by a list count.
  The bridge log does not count successful REST lists.
  Extra polls must not deliver a marker twice.
  The log has one not-admitted line for each of the 20 webhook IDs.
  Those IDs are in rising ID order.
  No webhook ID is missing and none appears twice.
  `LIVE360-GAP20-AGENT` and `LIVE360-GAP-THREAD` each reach the agent once.
  Each gets 👀 and an ACK line in the place where it was posted.
  No marker from before the stop arrives again.
- [ ] **Evidence:** Stop and start times, newest IDs before the stop, and logs.
  Save the marker-to-ID file for all 22 posts.
  Save the count, missing list, and duplicate list.
  The last two lists should be empty.

## 19. Backfill after downtime: more than 100 posts

This item asks a question that the Discord documents do not settle here.
With `after=<cursor>` and `limit=100`, does Discord return the oldest 100
posts after the cursor, or the newest 100?
The code reads one page of 100 for a channel in each poll.
There is no continuation loop inside a poll, for a channel or a thread.
That poll still makes its other REST calls in turn.
So the answer decides if a large gap loses posts.
Record the answer exactly.
Do not mark this item as a pass before you see the IDs.

- [ ] **Setup:** Both channels are quiet for 30 seconds.
  Record the newest listen channel message ID.
  Stop the bridge cleanly.
- [ ] **Action:** While it is down, post 150 unlisted webhook messages in the
  listen channel.
  Use `LIVE360-GAP150-001` to `LIVE360-GAP150-150`, with no mentions.
  Post nothing else in either subscribed channel.
  Start the bridge.
  Wait until the log has been quiet for 2 minutes.
  Record the set of webhook IDs in the log at that point.
  Then mention the bot in the mention channel with
  `LIVE360-GAP150-TRIGGER-1`.
  That event makes the bridge read every channel again.
  Wait 2 minutes and record the set again.
  If posts are still missing, use one more trigger,
  `LIVE360-GAP150-TRIGGER-2`, and wait 2 more minutes.
- [ ] **Exact expected:** One of these results, stated in these terms:
  - **Oldest window, pass:** the pages cover `001` to `100`, then `101` to
    `150`.
    All 150 IDs appear once by the end.
    The second page may arrive before your trigger.
    A READY or RESUMED ring during the first drain can cause a second poll.
  - **Newest window, fail:** the first page covers `051` to `150`.
    The cursor moves past `001` to `050`.
    No trigger brings `001` to `050` back.
    That is message loss in a gap over 100, and it needs a code fix.
  - **Any other set:** record the exact ranges.
    Mark the item fail or inconclusive, with the reason.

  Do not claim a page boundary unless log times show one.
  The final ID set still settles the main question.
  This item tests a channel.
  Threads use the same list call, but a thread gap over 100 is not observed
  here.
- [ ] **Evidence:** Cursor-side newest ID before the stop and the full
  marker-to-ID file.
  For each stage, save the count of distinct IDs, the lowest and highest
  markers, every missing range, and every duplicate.
  Save trigger IDs and times.
  Keep the raw log.

## 20. Thread archived while the bridge is down

- [ ] **Setup:** In the mention channel, post an unmentioned root.
  Make a public thread from it.
  In the thread, mention the bot with `LIVE360-ARCHIVE-BEFORE`.
  Wait for its ACK line, then stop the bridge cleanly.
- [ ] **Action:** While the bridge is down, post in that thread.
  Mention the bot and use `LIVE360-ARCHIVED-WHILE-DOWN`.
  Then close or archive the thread.
  Start the bridge and wait 2 minutes.
  Mention the bot in the parent channel with `LIVE360-ARCHIVE-CHANNEL`.
  Wait for its ACK line.
  Unarchive the thread without posting in it.
  Wait 2 minutes.
- [ ] **Exact expected:** This is a known loss, not a pass for delivery.
  The bridge lists active threads only.
  So the archived thread is not read at restart.
  `LIVE360-ARCHIVED-WHILE-DOWN` reaches no agent and gets no reaction.
  `LIVE360-ARCHIVE-CHANNEL` arrives once and moves the channel cursor past
  the lost post.
  Unarchiving the thread after that still does not deliver the lost post.
  Report it as observed known loss.
  Downtime is not required for this kind of loss.
  A thread can be archived just after an unseen post, while the bridge runs.
  The post can then be lost in the same way.
  That needs the archive to beat the REST read of the active thread.
  A complete poll must then see the thread as archived.
  The parent cursor must also move past it before the thread is unarchived.
  This item does not time that race, because the REST poll may win.
  Still, do not report the loss as a downtime case only.
- [ ] **Evidence:** Root, thread, before, lost, and channel message IDs.
  Save stop, post, archive, start, and unarchive times.
  Save the request list that shows the lost marker is absent.

## 21. Edits, deletes, inbound reactions, and an unconfigured direct message

These are known unsupported cases.
The bridge event kinds have no edit, delete, or inbound reaction event.
The Gateway intents do not ask for guild reactions or direct messages.
There is no direct-message intent at all, configured or not.
This item's direct message channel is unconfigured, so REST never
reads it either.
Item 24 configures that channel and times what then happens.

- [ ] **Setup:** The main bridge is running and the channels are quiet.
- [ ] **Action:** Mention the bot with `LIVE360-EDIT-BEFORE`.
  Wait for its ACK line.
  Edit that post to `LIVE360-EDIT-AFTER`, and keep the bot mention.
  Mention the bot with `LIVE360-DELETE-ME` and wait for its ACK line.
  Delete that request post.
  Add a 🔥 reaction to a bot ACK line and to one of your own posts.
  Send the bot a direct message, `LIVE360-DM`.
  The direct message channel is not in the configuration.
  Then mention the bot in the mention channel with
  `LIVE360-UNSUPPORTED-TRIGGER`.
  Wait 2 minutes.
- [ ] **Exact expected:** `LIVE360-EDIT-BEFORE` arrives once, as first seen.
  The edit may ring the doorbell.
  But REST after the cursor cannot return a post the cursor has passed.
  So `LIVE360-EDIT-AFTER` does not arrive as a new or changed request.
  The deleted request is not taken back, and no delete request arrives.
  The 🔥 reactions cause no request.
  The direct message causes no request, reaction, or reply.
  `LIVE360-UNSUPPORTED-TRIGGER` arrives once.
  That proves a later REST read ran and still found no supported event.
  Report all four as observed unsupported, not as working features.
- [ ] **Evidence:** Original, edited, deleted, reaction, and trigger IDs.
  Save post, edit, delete, reaction, direct message, and trigger times.
  A deleted post may have no screenshot after the fact.
  Capture its ID before you delete it.
  Save the request list for the whole item.

## 22. Rate limit 429

- [ ] **Setup:** The full bridge log from this run.
  The bulk webhook script may have seen its own 429s.
  Those are webhook limits.
  They do not test the bridge bot token.
- [ ] **Action:** Search the bridge log for `rate_limited`, `429`, and
  `poll failed`.
  Do not hammer Discord to force a limit.
  If no bridge 429 happened, you may make one bounded helper attempt.
  Stop the bridge first.
  Send at most 12 `ensure_reaction` requests to the outbound helper.
  Use one test message, distinct non-ACK emoji, and no pauses.
  Run the helper once per request, because it reads one request and exits.
  Use the arguments from the configured `outbound_command` each time.
  Give each request its own ID.
  Each request goes on standard input, in the helper format from
  `src/outbound.rs`.
  Stop at the first `rate_limited` response.
  Do not repeat the burst and do not raise the count.
  Start the bridge again after the attempt.
- [ ] **Exact expected:** A 429 that fails a poll logs `poll failed`.
  That log line also names `rate_limited`.
  It states a next-poll wait of at least 60 seconds in this run.
  The wait is `poll_seconds` or `retry_after`, whichever is longer.
  So a `retry_after` under 60 seconds does not shorten it.
  The deadline runs from the poll failure.
  A doorbell ring does not pull the next poll before that deadline.
  No plugin poll before the deadline is normal, ring or no ring.
  So a second `poll failed` line in that window is a failure.
  An early `(not sent)` poll line in that window is a failure too.
  `(not sent)` may be the first failure itself.
  That happens when an earlier call left a local transport hold in force.
  It is not the expected result of an early retry after the backoff.
  The backoff covers plugin polls only.
  The Gateway can stay connected during it.
  The outbound helper is another process, with its own transport.
  The subscription stays alive and later posts still arrive once.
  The outbound helper waits once for a `retry_after` of at most 5 seconds.
  It then retries the same call.
  A longer wait returns `rate_limited`, retryable, and `not_applied`.
  A slow success alone does not prove a 429.
  If no log or response names a 429, mark the live case inconclusive.
  The deterministic 429 and bucket-header cases stay in the fake tests.
- [ ] **Evidence:** The exact log or helper response lines and their times.
  For a bridge poll failure, save the stated wait and the deadline.
  Save any post known to have rung the doorbell in that window.
  Save its time, and when that post was admitted, if it was.
  Save the time of the first later poll line too.
  Keep any later poll line before the deadline as failure evidence.
  Do not file it as an expected early retry.
  If no ring is known in the window, say that case was not exercised.
  If the log gives no usable times, the timing is inconclusive.
  Save the `retry_after` value if one was shown.
  Save the number of helper requests you sent.
  State plainly if no live bridge 429 was observed.

## 23. Cursor restart and duplicate check

- [ ] **Setup:** The main bridge is running.
  Mention the bot with `LIVE360-CURSOR-1` in the mention channel.
  Post `LIVE360-CURSOR-LISTEN` in the listen channel.
  In the Item 9 thread, mention the bot with `LIVE360-CURSOR-THREAD`.
  Wait until all three have 👀.
  Save the request list and the Gateway session summary.
- [ ] **Action:** Stop the bridge cleanly and start it with the same state.
  Wait 2 minutes and post nothing.
  Then mention the bot with `LIVE360-CURSOR-2`.
  Wait for its ACK line.

  Then run the `SIGKILL` and lock case.
  It is for this disposable test state only.
  Do not kill a shared service or another person's bridge.
  Record the bridge and plugin process IDs and the session summary.
  The lock file is `$TEST_DIR/discord-gateway/gateway-<BOT_USER_ID>.lock`.
  Send `SIGKILL` to the exact bridge process ID only:

  ```bash
  kill -KILL <recorded-bridge-pid>
  ps -o pid,ppid,stat,args -p <recorded-bridge-pid> -p <recorded-plugin-pid>
  ```

  Run that `ps` at once, after 5 seconds, and after 30 seconds.
  Post nothing meanwhile.
  The lock is an `flock` on an open file, not the file's existence.
  So the file staying on disk says nothing by itself.
  Never delete it: a new file could be locked beside a live orphan.

  If the plugin is gone within 30 seconds, its lock is released.
  Start the bridge again with the same state and wait 2 minutes.
  If the plugin is still alive after 30 seconds, do not start anything.
  That orphan may still hold the lock and the Gateway connection.
  Record the sub-case as a failure first.
  Then send `SIGTERM` to that exact plugin process ID.
  Wait 30 seconds, and `SIGKILL` that same ID only if it is still there.
  Confirm both IDs are gone before you start the bridge again.
  The later duplicate result does not turn the orphan into a pass.
  If a start still says the lock is held, stop and name the holder.
  `fuser` on the lock file may name it, when that command exists.
- [ ] **Exact expected:** The cursor is saved only when the bridge commits.
  Do not expect an entry for every channel and active thread.
  An empty channel or an empty thread can have no entry.
  An unchanged active thread can also have no entry.
  That is so when it has not moved past its parent channel's position.
  It must also have no older entry of its own.
  Reading a thread alone does not promise a new entry.
  The entry comes with a committed position for that thread.
  An archived thread's entry can leave the next committed cursor.
  That needs a complete active-thread listing first.
  A missing entry of that kind is not a failure for this item.
  None of the three cursor markers arrives again after the restart.
  No marker gets a second ACK line.
  `LIVE360-CURSOR-2` arrives once.
  After `SIGKILL`, the plugin exits within 30 seconds, with no signal
  from you.
  The next start takes the lock, with no `gateway_unavailable` line and
  no lock-held refusal, although the lock file was never removed.
  An orphan plugin, or a lock refusal with no plugin alive, is a
  failure for that sub-case.
  After the crash, an uncommitted post may be read again.
  The bridge request record must still hold it once.
  The agent must not get the same request twice.
  Record the IDENTIFY count.
  A clean restart should resume.
  A crash may also resume from the last saved sequence number.
  If the count rises, say so and do not call it a resume.
- [ ] **Evidence:** Marker IDs and request lists before and after each start.
  Save session summaries and stop, kill, and start times.
  Save the three `ps` results and the lock file path.
  State which lock outcome happened, in those terms.
  Save a duplicate list.
  It should be empty.

## 24. A configured direct message slows to the sweep

The Gateway intents hold no direct-message intent.
So a direct message never rings the doorbell.
Configuring its channel still lets REST read it.
While the Gateway is connected, that read waits for the slow sweep.
An unrelated guild post or a reconnect can ring earlier, by accident.
So this item keeps the guild quiet and times the delay.
Turning the Gateway on can therefore make a configured direct message
slower than polling mode, not faster.

- [ ] **Setup:** Stop the main bridge cleanly and record its summary.
  With Developer Mode on, copy the channel ID of the direct message
  conversation from Item 21.
  If the client offers no such ID, mark this item inconclusive.
  Do not use the bot token in an ad hoc script to find it.
  Make `$TEST_DIR/dm/` at mode `0700`.
  Its `bridge.json`, `bridge/` state, `bridge.log`, and `outbound/`
  ledger are new.
  The bot, token file, Gateway state, registry, binaries, and
  `$OUTBOUND` stay the main run's, because it is the same bot.
  Write `$TEST_DIR/dm/bridge.json` at mode `0600`, spelled out:

  ```json
  {
    "subscription_plugin": "discord",
    "channel_ids": ["<MENTION_CHANNEL_ID>", "<DM_CHANNEL_ID>"],
    "allowed_senders": ["<YOUR_USER_ID>"],
    "agent_name": "test-coordinator",
    "agent_label": "Discord direct message test",
    "outbound_enabled": true,
    "backend_configuration": {
      "schema": "agentctl.discord.v1",
      "data": {
        "bot_user_id": "<BOT_USER_ID>",
        "host": "test-host",
        "aliases": ["discord-test"],
        "local_agents": ["test-coordinator", "test-worker"],
        "listen_channels": ["<DM_CHANNEL_ID>"],
        "token_file": "<ABSOLUTE_TOKEN_FILE>",
        "token_key": "DISCORD_BOT_TOKEN",
        "poll_seconds": 60,
        "gateway": true,
        "gateway_state_dir": "<ABSOLUTE_TEST_DIR>/discord-gateway",
        "sweep_seconds": 120
      }
    },
    "outbound_command": {
      "executable": "<THE $OUTBOUND VALUE FROM ITEM 5>",
      "arguments": [
        "--channel=<MENTION_CHANNEL_ID>",
        "--channel=<DM_CHANNEL_ID>",
        "--token-file=<ABSOLUTE_TOKEN_FILE>",
        "--ledger=<ABSOLUTE_TEST_DIR>/dm/outbound",
        "--timeout-seconds=10",
        "--ack-host=test-host",
        "--ack-bot-user-id=<BOT_USER_ID>",
        "--ack-alias=discord-test",
        "--ack-bridge-agent=test-coordinator"
      ],
      "environment": [],
      "timeout_millis": 25000,
      "shutdown_grace_millis": 2000
    }
  }
  ```

  The direct message channel is the listen channel, so it needs no
  mention.
  The mention channel is there only to anchor the timing.
  The 120-second sweep is a test value, shorter than Item 6's 600.
  Create the state with `chat init`, as in Item 17.
  Use `$REGISTRY`, `$TEST_DIR/dm/bridge`, and `$TEST_DIR/dm/bridge.json`.
- [ ] **Action:** Start this bridge in the foreground, with its own
  state and `$TEST_DIR/dm/bridge.log`.
  Mark the log and record both process IDs, as defined above.
  Wait 30 seconds, with both channels quiet.
  `LIVE360-DM` from Item 21 must not arrive: a fresh channel starts
  at its newest message.
  Then mention the bot in the mention channel, with
  `LIVE360-DM-WARMUP`.
  Its ACK line must appear within 10 seconds.
  If it does not, stop the item as inconclusive.
  The Gateway may not be connected, so the timing proves nothing.
  Let `A` be the time that ACK line appeared.
  At `A + 20 seconds`, send the bot `LIVE360-DM-CONFIGURED`.
  Post nothing else anywhere, and add no reaction.
  Record whether the marker is admitted at `A + 80 seconds`.
  Then wait until `A + 180 seconds`.
  Stop this bridge cleanly, start the main bridge again, and wait
  2 minutes for Item 25.
- [ ] **Exact expected:** The marker is not admitted at `A + 80 seconds`.
  Disconnected polling every 60 seconds would have read it by then.
  The sweep admits it once by `A + 180 seconds`.
  It gets 👀 and no ACK line, because it did not address the bot.
  No native thread is read for it, because it has no guild.
  No threaded reply is tested here: this is inbound timing only.
  Report the measured delay and call it the sweep, not push.
  An arrival by `A + 80 seconds` after a guild post or a reconnect
  line is inconclusive, because that ring read every channel.
  An early arrival with no such ring is a failure of this expectation.
  Record it as measured; do not invent a direct-message intent.
  No arrival by `A + 180 seconds` is a failure, unless the log names
  a rate limit or another cause that makes it inconclusive.
- [ ] **Evidence:** Direct message channel ID and both marker IDs.
  Save the configuration with secrets absent, and the whole log.
  Save the start time, `A`, post time, the `A + 80 seconds` check, and
  the admission time from the bridge record for `$TEST_DIR/dm/bridge`.
  Save the session summaries from before and after the item.

## 25. Secret scan and final report

- [ ] **Setup:** The main bridge is running again.
  All of `$TEST_DIR` is in scope: every log, state, ledger, and the
  evidence, including Items 17 and 24.
  The token files themselves are not evidence.
  If Item 17 ran, its token file is still present for this scan.
- [ ] **Action:** Scan for both tokens without typing either one.
  The command names the main token file and the Item 17 token file.
  If Item 17 did not run, remove its argument and record that.
  If it ran but the file was deleted early, that part is inconclusive.
  Do not drop the argument and call the throwaway token scanned.
  This script reads the token files itself.
  It skips those files and prints only paths:

  ```bash
  python3 - "$TEST_DIR" "$TEST_DIR/token" "$TEST_DIR/4014/token" <<'PY'
  import pathlib, sys
  root = pathlib.Path(sys.argv[1])
  token_files = [pathlib.Path(name) for name in sys.argv[2:]]
  tokens = []
  for token_file in token_files:
      lines = token_file.read_text().splitlines()
      token = next(x.split("=", 1)[1].strip() for x in lines
                   if x.startswith("DISCORD_BOT_TOKEN=")).encode()
      if not token:
          raise SystemExit(f"empty token in {token_file}")
      tokens.append((token_file, token))
  hits = []
  paths = [root] if root.is_file() else root.rglob("*")
  for path in paths:
      if path.is_file() and path not in token_files:
          try:
              data = path.read_bytes()
          except OSError:
              continue
          hits.extend(f"{token_file}: {path}"
                      for token_file, token in tokens if token in data)
  for path in pathlib.Path("/proc").glob("[0-9]*/cmdline"):
      try:
          data = path.read_bytes()
      except OSError:
          continue
      hits.extend(f"{token_file}: {path}"
                  for token_file, token in tokens if token in data)
  print("token matches:", hits)
  PY
  ```

  Run it while the main bridge is still running.
  Then check the evidence by eye for webhook URLs and session IDs.
  After a clean scan, delete the Item 17 token file.
  Stop the main bridge cleanly when the run is done.
- [ ] **Exact expected:** `token matches: []`.
  No argument list, log, state file, ledger, or evidence file holds
  either token.
  No evidence file holds a webhook URL or a Gateway session ID.
  If a match appears, do not publish the evidence.
  Reset the named bot token if that bot still exists.
  Then find how the copy was made.
- [ ] **Evidence:** The scan command with paths only, and its one output line.
  State whether both token files were included.
  Do not save a matching file until the secret has been removed.

### Report form

Copy this table into the test report.
It holds every item, setup included, so no item can go missing.
Use only `pass`, `fail`, `inconclusive`, `not run`, `known loss`,
`observed unsupported`, or `fake-tested only`.
A setup item you could not complete is a result, not a blank.
Name any global stop condition that fired, in that item's row.

| Item | Result | Measured fact or reason |
|---|---|---|
| 1 dedicated bot application | | application and bot IDs |
| 2 Message Content and permissions | | permission integer; intents |
| 3 token file | | path and mode, never the token |
| 4 shared token, one Gateway | | processes checked; lock file |
| 5 build and install | | route; tip; snapshot built or not run |
| 6 mention and listen configuration | | channel IDs; helper path |
| 7 baseline, no replay | | IDENTIFY count |
| 8 channel push | | push delay in seconds |
| 9 existing thread push | | push delay; IDENTIFY count |
| 10 new thread push | | push delay in seconds |
| 11 reply chain | | same bridge thread, yes or no |
| 12 allowed bot and webhook | | |
| 13 stranger and human only | | |
| 14 ACK, reactions, outbound | | |
| 15 network loss and resume | | IDENTIFY count before and after |
| 16 opcode 9 and token reset | fake-tested only | |
| 17 close code 4014 | | throwaway IDENTIFY count |
| 18 gap under 100 | | counts, missing, duplicates |
| 19 gap over 100 | | oldest or newest; missing ranges |
| 20 archived while down | | archived and channel markers |
| 21 edit, delete, reaction, unconfigured DM | | marker outcomes |
| 22 rate limit 429 | | live, or inconclusive |
| 23 cursor, SIGKILL, and lock | | duplicates; lock outcome |
| 24 configured DM sweep | | delay in seconds; early, or not |
| 25 secret scan | | token matches |

Name the commit, the test date, and the test configuration in the report.
Name the route from Item 5 too.
A hand-built run is not snapshot evidence, and a snapshot of another
tip is not evidence for this one.
Do not claim live verification for an item you did not run.
A fake test result is not a live result.
