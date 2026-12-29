# agentctl chat — durable event-driven coordinator bridge

`agentctl chat` connects an already registered interactive agent to a chat
subscription plugin. The plugin supplies normalized inbound events through the
provider-neutral `chat-subscription` traits. A separately configured one-shot
command performs replies and reactions. Neither executable obtains authority
from its manifest: the operator chooses routing, sender allowlists, environment
names, and the exact outbound helper path.

The bridge admits each provider batch and its replay cursor durably before it
acknowledges that batch. It writes a bounded `prepared` receipt first, calls the
plugin commit callback, waits for the exact matching `Committed` frame, and only
then atomically replaces that slot with a `committed` receipt containing the
delivery ID, provider sequence, host batch sequence, cursor, event count, and
timestamp. A `prepared` receipt is never reported as confirmed. This artifact
proves that the local plugin callback was released and returned exact protocol
confirmation; it does not prove a later provider network or server-side action.
The bridge then sends the request to the configured named agent.
Replies use the exact `CHAT_REPLY` fence supplied in the prompt and are retained
with one stable outbound UUID before any send attempt. A restart retries the same
operation identity; an unknown transport result is never converted into success.

## Where the chat commands live

`agentctl chat` keeps what an agent types while it's answering someone:
`reply`, then `sent` to confirm, `thread` beside them, and `status`,
`history`, `context`, `close`, `help`, `quickstart` and `userguide`.
Everything that runs, inspects or repairs the bridge moved under
`agentctl adv chat` in 0.45.0 — `init`, `run` and `tick`, the grants,
`publish` and `open-thread`, the binding commands, the gap repairs, and
the incident verbs `health`, `latency`, `inspect`, `jam`, `stranded`,
`settle`, `held`, `alarm` and `retire`, whose help says what each one does
to a live bridge, since that's when you type them. Bare `agentctl adv chat`
lists them all with a line each, and `--help` says the same thing.

Each moved verb keeps its `chat <verb>` spelling as a hidden alias. The
alias prints nothing extra on stdout, and the note naming the new spelling
appears on stderr only when stderr is a terminal, so a script parsing
`--json` sees the document it saw before. Inside `adv` a person may use an
unambiguous prefix for the group or the verb, with an exact name always
winning; scripts and this guide spell commands in full, and an ambiguous
prefix lists its candidates and exits 2 instead of guessing.

Units and printed commands deliberately keep the old spelling for this
cycle. The `ExecStart` and transient-unit examples below spell `chat run`,
because a unit outlives a binary upgrade and services discovery reads its
command line back, and the reply and `sent` commands a bridge prints into
a prompt, its alarm notices and its exact remedies stay as they were,
because a prompt sitting in a queue may be read by an older binary than
the one that wrote it. The hidden `chat graceful-stop-main` helper didn't
move at all: an `ExecStop` line spells it, and argv there is a wire format.
Discovery and the other command-line readers accept the canonical `adv`
form too, so a unit you write by hand either way is still recognised as a
bridge, with a bridge's `--state` still meaning bridge state.

## Configuration

Create a private owner-only JSON file (normally mode `0600`):

```json
{
  "subscription_plugin": "provider-events",
  "subscription_environment": ["PROVIDER_CERT", "PROVIDER_KEY"],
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
    "environment": ["PROVIDER_ACCOUNT"],
    "timeout_millis": 30000,
    "shutdown_grace_millis": 2000
  }
}
```

A top-level key this agentctl does not know (one a newer agentctl reads) is
named in a warning and otherwise ignored, so a configuration written for a newer
build still starts an older one; `adv chat init` does not store it, because its
value was never checked. The required keys (`subscription_plugin`,
`channel_ids`, `allowed_senders`, `agent_name`, `agent_label`) stay required.
A key beside `backend_configuration`'s `schema` and `data`, or inside
`outbound_command`, `labels`, `reply_alias_range`, a `relay_channels` or a `system_senders` entry,
is treated like an unknown top-level key and named by its path; the keys inside
`data` are the plugin's to judge. The saved `bridge.json` follows the same rule
at every level: a key a newer build saved there is ignored with a warning and
kept when an older build rewrites the file (`grant-limit`, `repoint`), except
inside `reply_alias_range`, where it is dropped.

The other files in the state directory follow it too, so a rollback to an older
build reads a state a newer one wrote: a key it does not know in a request,
reply, checkpoint, alarm or other record is named once per file in a warning
and read around. A request or reply record keeps the key when the older build
rewrites it; the other records drop it at their next write. Two records stay
strict: a sender grant, because an older build that ignored a newer key
narrowing a grant would grant more than meant, and the provider part of
`delivery-alarm-sources.json`, where a key it cannot read makes the saved value
untrusted, so the provider record is read again rather than reported clear.

The subscription plugin is discovered below `$AGENTCTL_HOME/plugins` (default
`~/.agentctl/plugins`) using its private manifest. A manifest key this agentctl
does not know is ignored, warned about once, and listed under the plugin's
`ignored_manifest_keys` in `agentctl capabilities`; the plugin still loads when
the fields this build needs are valid. The bridge revalidates and
pins the manifest directory and executable before every generation. Provider
credentials do not belong in the manifest or saved bridge state. When a plugin
needs credential paths or tokens from the service environment, list only their
variable names in `subscription_environment`. Names must be unique shell
identifiers, at most 128 bytes each, with no more than 64 names. Every named
value must be present before the plugin can be launched. The host clears the
plugin environment, restores its small documented non-secret baseline, then
adds exactly these operator-selected names. Values are neither serialized nor
reported by `chat status`; a plugin manifest has no authority to add names.

The outbound helper receives exactly one newline-terminated JSON request and
must emit exactly one newline-terminated JSON response. It is started inside the
same reviewed pidfd/private-process-group supervisor used for subscription
plugins, with a cleared environment plus only the configured names. The host
sets `AGENTCTL_PROCESS_SUPERVISED=1`. The helper must not create another process
group. Its operation deadline is positive and at most 30 seconds. At service
startup the host validates and hashes a native helper of at most 64 MiB, copies
those exact bytes into a sealed in-memory executable, and retains that image for
the generation. Reply and reaction operations neither reopen nor rehash the
source path.

### Relay channels (agent-teams chat relay)

A bridge may carry a third, narrower admission class for inter-team relay
traffic (see the `agent-teams` user guide, "Chat relay"). Add
`relay_channels` to the configuration:

```json
{
  "relay_channels": [
    {
      "channel": "C0RELAY000",
      "peer_senders": {"U0PEERBOT1": "sim@host-b"},
      "command": ["agent-teams", "relay-in", "--route", "relay-coord"]
    }
  ]
}
```

The rules are strict, because `allowed_senders` means "the owner":

- In a relay channel, only posts from the listed peer sender IDs are
  admitted, and only to this class. An admitted relay post is **never typed
  as a prompt** and never becomes a request. The bridge pipes its text on
  stdin to the one configured `command`, appending `--peer-sender`,
  `--channel` and `--thread`. Relay commands must be idempotent: a
  replayed batch may dispatch a post again, and the receiver's
  exactly-once point is the receiving `agent-teams` ledger, not the bridge.
- A peer sender ID must never also appear in `allowed_senders`; the
  configuration is refused when one does. A peer can never inject prompts:
  its posts reach only the relay command, and what that command accepts is
  checked again on the receiving host (envelope hash, team mapping,
  ledger).
- Owner posts in a relay channel are not requests: a relay channel is not
  also an owner channel, and the bridge refuses them there. Put the relay
  channel in `channel_ids` as well, or the bridge never subscribes to it.
- `peer_senders` maps each sender ID to the one team it speaks for
  (`FLEET@HOST`, or a bare fleet name). One bot per team is the normal
  case; several IDs may map to the same team (for example a team's two
  bots on Discord). The mapping in the bridge only admits the post to the
  relay command; the receiving team's declaration and confirmed mappings
  decide what is delivered, quarantined, or alarmed as a stranger (see
  the `agent-teams` guide). The owner reads the channel to watch the
  inter-team traffic; message bodies are visible to every channel member.

Provider requirements: a provider carries a relay only when it can report
each post's authenticated sender ID, deliver other bots' posts in the
relay channel to the bridge, and post into the channel through an outbound
helper. Relay peer IDs travel in the subscription as relay delivery
authorities, separate from `allowed_senders`. The Slack provider admits a
listed peer's `bot_message` posts in a relay channel only, when the same
peers are also named in its backend configuration (`relay_channels` in
`backend_configuration.data`); whether its live tail carries other bots'
posts is provider- and client-dependent, and its history rescan (every
90 seconds by default, over a 24-hour window) is the fallback path, so
relay latency is bounded by that rescan when the stream does not carry a
post — unless `relay_poll_seconds` is set, in which case the Slack
provider's relay poll (above) lists the relay channels on that cadence
instead, through the same admission, ledger and budget. Discord bots qualify on the same terms: stable sender IDs, channel
membership for each team's bot, and read-history permission.

### System senders (glossary definition requests)

Infrastructure may ask the agent for glossary definitions without
holding anything like owner authority (#3454). Name one vibe-talk bot
per channel:

```json
{
  "system_senders": [
    {"channel": "C0LEAD0000", "sender": "U0VIBETALK", "daily_request_cap": 16}
  ]
}
```

The channel must also stand in `channel_ids`, and outbound must be on,
or the answer couldn't land back in the thread. One bot id usually
spans a workspace, so the same sender may hold several entries. It
can't also be an owner or a relay peer, its channel can't be a relay
channel, and `daily_request_cap` (1 to 32, absent means 16) bounds
admitted requests per channel per UTC day.

Admission judges this sender before everything ordinary. Only a
thread reply carrying one valid `vibe-talk-definition-request/v1`
envelope becomes a request: bounded terms and sources, a hash, an id
and idempotency key the bridge admits at most once, and a channel and
thread that agree with the post itself. Every source has to stand in
that channel too. Retrieval may cross channels while evidence only
reaches a model, but an excerpt reposted into a thread the channel's
members can read may not, so the bridge refuses the envelope rather
than trusting the producer to filter. That refusal sits at admission
only, though, so a request an older build already saved still reads,
delivers and publishes instead of wedging every scan. The weekly
root, plain prose,
commands and invalid envelopes earn a log line and nothing in the
chat. No bang command, binding, approval, grant or reaction is
reachable from the class, an old grant for the bot narrows at once,
`--all-members` skips it and says so, and the request waits behind
the owner in the queue rather than taking the owner's place.

The bridge writes the prompt itself from the validated fields, under
a header that names vibe-talk infrastructure and says this isn't the
owner, whatever `labels` calls the bot. Terms, their normalized forms,
dependencies and source excerpts come from channel messages, so they
stand in quoted blocks named as data inside a definition request.
Every other field the prompt interpolates, versions, ids and
permalinks included, goes through capture neutralization, so no reply
marker or fence survives anywhere in the body. An excerpt full of
instructions arrives as evidence about a term, which is what it is.
The human line beside the fence reaches no pane either: thread
history, a closure notice, the retirement tombstone, an owner-alarm
warning and `chat stranded` in both its forms all keep the bridge's
own synthetic summary instead. The stranded listing reads records as
plain JSON, so a record whose envelope doesn't carry a usable id and
term count gets one fixed line there rather than the message beside
it. One ordinary treatment is deliberate rather than an oversight:
an unanswered definition request earns the usual reply reminder
under the same rules as any request, since a batch shouldn't stay
silent until its closure two days later, and a reminder carries only
a reply ID and an age.

Slack and Discord deliver only a thread post from the configured bot
carrying the schema, and they deliver it verbatim. Slack's stream
doesn't carry other bots, so its rescan is the path in; the rescan
watches the bot's threads, or a weekly thread would fall out of the
history window before the week ended. The pairs travel on the
subscription itself, so backend configuration can't drift from the
bridge. An older plugin refuses a start that carries them instead of
delivering a bot it can't classify, while a bridge without the class
leaves the field off the wire entirely.

Two trusts remain, and they're worth knowing before you configure the
class. Nothing proves the thread is the weekly one. The envelope has
to agree with where the post stands, but the bridge holds no record
of weekly roots, so a buggy or compromised bot can ask in any thread
in its channel and the answer lands in that thread; the channel, the
caps and the daily rate still bound it. Slack's rescan also watches
every thread the bot touches, not only weekly roots, and that watch
holds 1,024 entries with the oldest activity forgotten first. A
chatty bot can therefore push owner threads out of the watch, and a
reply the stream misses in one of those threads may then wait much
longer for the rescan to find it another way.

vibe-talk needs its own half of the agreement:
`[summaries] daily_definition_request_channels` names the daily
channels whose bridge configures the class. Chat carries no
handshake, so that's the operator's assertion. A channel left out
posts nothing and records its terms unattempted as
`sender_class_not_configured`. Where the channel stands, vibe-talk
opens one thread per week, lazily, and posts each day's batch there
split at the provider's cap (#3455). The prompt asks for one reply
per term — prose a person can read, with a
`vibe-talk-definition-response/v1` fence beside it naming the
verdict, the definition, a definition site that links, its
dependencies, the scope, when the agent checked it and, only where
the evidence shows it, when the meaning itself began — and vibe-talk reads that
fence back out of the thread on a later daily run. Both directions
travel escaped for transport, since Slack auto-links
bare domains and dates even inside a code block and turns bullet
glyphs into hyphens. Every parseable response fence in a definition
reply goes out with its JSON re-rendered through the same escaping
the request travelled under, including another envelope's answer in
the same reply, since extraction scans the whole thread. The prose
and an unparseable fence stand exactly as the agent wrote them, and
an ordinary request's reply doesn't pass through any of it. Storage
sizes a definition reply's parts by their escaped length, so escaping
can't push a full part past the transport limit, while a part saved
by an older build that would pass it goes out plain rather than
failing at both levels. A reply already in `sending` also carries
its unescaped rendering among the candidates for its operation ID,
so an upgrade can't turn a bound ID into a conflict and a top-level
post. That's on
the wire only, so the stored reply and `chat sent` keep the agent's
own text. A reply without a fence still counts where its prose
defines the term beside a link, and an answer may cite another
channel's message, because an id and a link aren't someone's
paragraph.
Enabling Daily enables that cycle on a fresh deployment, while a
deployment whose Daily state already exists keeps asking off until
its operator writes `daily_ask_coding_agent`, so configuring this
class alone starts nothing on a live instance. Don't roll a bridge back while a
definition request stands retained, either. An older build doesn't
prompt with the raw post: its saved-request validation refuses the
record outright, because the bot isn't in `allowed_senders` and
holds no grant. That's a wedge rather than a leak, since request
reads fail until a build that knows the class comes back, so the
failure points the safe way and still costs you the bridge.

### Permanent owners and temporary sender grants

`allowed_senders` holds the permanent owners' authenticated provider IDs. To
invite someone else, give the bridge state and a required lifetime:

```sh
agentctl adv chat grant --bridge-state DIR U0GUEST001 --for 12h --note 'project discussion'
agentctl adv chat grant --bridge-state DIR member@example.org --for 7d
agentctl adv chat grant --bridge-state DIR --all-members --for 30m
agentctl adv chat grants --bridge-state DIR
agentctl adv chat grants --bridge-state DIR --json
agentctl adv chat revoke --bridge-state DIR U0GUEST001 U0GUEST002
agentctl adv chat grant-limit --bridge-state DIR --for 30d
```

`--for` accepts a positive whole number followed by seconds (`s`), minutes (`m`),
hours (`h`), days (`d`) or weeks (`w`); zero, fractional and overflowing values
are refused. The default maximum is 30 days (2,592,000 seconds), stored as
`config.max_grant_seconds` in `bridge.json`. An older state without that key
uses the same default. Set it in the initial configuration or change it with
`grant-limit --for DURATION` on existing state. This changes the limit for new
grants and renewals; existing grants keep their recorded expiry. A duration
above the current maximum is refused before any grant is written.

Supply raw provider sender IDs, such as Slack `U…` IDs. With a helper supporting
`resolve_sender`, names and emails are resolved first and only IDs are saved.
Without a directory-capable helper, use IDs directly; for the bundled Slack
client, supply the raw ID from a message the bridge already delivered
(`agentctl chat thread`) or from the operator; a server-backed directory
read is `#1695`, and until it lands no agent looks a person up against
Slack directly (`#1698`).
An unresolved Slack name or email is refused before any grant is saved.
`--all-members` requires `list_members` support: it enumerates the current
members of every configured channel and writes one grant per ID, listing them
all in the command's JSON result. An incomplete or failed enumeration refuses
the whole command. There is no wildcard and a later joiner receives no grant.
Permanent owners in the enumeration are listed separately and remain owners. A relay peer or
system sender in the listing is skipped and named under `skipped_narrow_senders`, because a
channel listing includes its bots and nobody chose one by name.

Each grant in private `grants.json` records its sender ID, creation and expiry
as Unix milliseconds, and optional `--note` (at most 2,000 UTF-8 bytes). Repeating
`grant` for an ID replaces its grant with a lifetime starting now. `grants`
lists permanent owners and both active and expired grants, with time remaining;
`--json` reports the same fields with `status` and `remaining_seconds`.
`revoke` removes a temporary grant, and refuses an attempt to remove a permanent
owner. Revoke expired entries to free retained slots: there are at most 256
retained grants and at most 256 distinct permanent owners plus active grants.
Grants, revocations and limit changes take the bridge's common state lock and
use its atomic, synced document writes, so concurrent commands preserve each
other's changes.

The running service checks the grant file after every provider item or
heartbeat and refreshes the explicit provider sender list when it changes,
resuming at the durable cursor without restarting the service. The bundled
Slack plugin's heartbeat interval defaults to 30 seconds, so on a quiet stream
new grants normally reach its subscription within that interval. The service logs
`sender grants changed; refreshing subscription`. If a grant changes while an
item is being received, the admission lock detects the stale sender list before
committing it. The refreshed subscription replays that item from the previous
durable cursor, so the old provider filter cannot discard the first new message.
Expiry and revocation are also checked under the admission lock for every
batch: they immediately stop admitting new messages, whose cursor is still
committed as for other unallowed messages. The service records and logs each
expiry once across batches and restarts; renewing the grant permits a new
expiry notice. Requests admitted while the grant was active can still finish
and receive replies afterwards.

Every provider must preserve its saved cursor's canonical replay evidence when
the sender list changes. The bundled Slack provider resumes strictly after that
cursor. An inclusive provider that changes the saved boundary's contents still
triggers the existing boundary-mismatch refusal and explicit recovery procedure;
a grant does not relax that check.

The directory extension uses the configured helper's existing version-1 NDJSON
envelope and bounded supervisor. A `resolve_sender` request contains `version`,
`id` (a fresh UUID), `action`, `channel_id` and `query`; its success `receipt`
is `{"sender_id":"U…"}`. `list_members` has the same envelope and channel with
no query; its receipt is `{"sender_ids":["U…","U…"]}`. The response repeats
the exact version, UUID and action and sets `ok:true`; errors use the existing
`ok:false` error envelope. A provider must return the complete explicit list or
refuse, including when pagination, permissions or a deadline prevent a complete
listing. These operations read the provider and create no outbound post intent.

### Owner commands: talking to sub-agents (`!help`, `!who`, `!@NAME`, `!end`)

A message that starts with `!` from a permanent owner is a command for the
bridge itself. It is never admitted as a request and never typed into any
pane. Every message the bridge itself posts (these answers, binding
notices, warnings and resolutions) starts with `[agentctl chat bridge]`
and a level (`NOTICE:`, `WARNING:` or `ERROR:`), with the body in italics,
so deterministic infra never reads as an agent; agent replies carry the
agent's own `[name]` line instead and are never italicized by the bridge. (A temporary grant holder who sends one gets a deterministic
owner-only refusal, also with nothing delivered. With outbound replies off
there is no way to answer, so `!` text is admitted normally instead. A
message carrying `!nobots` is the exception to all of that, and the last
item below explains it.)

- `!help` posts the command list in a thread under the message.
- `!who` posts one nested org chart: the current agent's sub-team
  alone, with nothing above or beside it, and `Details:` as its own
  paragraph under the chart rather than folded into its last line.
  The current agent is a bound thread's agent, or this channel's own
  agent when no thread is bound, so a channel whose agent sits under
  a coordinator doesn't answer with the whole registry. A binding
  nothing answers to still answers bound-missing and never widens,
  while a bridge whose own agent isn't registered keeps the whole
  registry and names the missing agent first, since the owner still
  needs a chart to find agents in.
  Placement follows the control tree, so the designated coordinator
  roots the tree whatever its own manager edge says, and a lane with
  no usable edge — none recorded, a proof-less or foreign one, or a
  token nobody answers to — hangs under the coordinator instead of
  going flat or dropping out of the coordinator's thread. Managers
  carry transitive report counts for the tree actually shown,
  persistent lanes carry `· pinned` with no legend line above them,
  and a `managed_by` cycle inside the sub-team keeps its own header
  and a back-edge leaf rather than becoming an ordinary coordinator
  child; one outside the sub-team doesn't print, though
  `!who NAME` still reaches it directly.
  A stopped manager whose record is still registered keeps its
  reports. Status comes from a bounded live probe of only the
  agents shown: running, idle, staged, stalled, failed, stopped, or unverified.
  Record lifecycle is never presented as running. While verified working
  status is untrusted, working lanes read unverified; a transcript turn
  error marks the model `(unavailable)`. Large charts collapse child
  lists per subtree rather than truncating the whole team flat.
  `!who NAME` posts one agent in detail with its sub-team, notes when it
  is outside the bound thread's team, and expands a collapsed manager.
  Its `managed by` line names the actual cause when an edge didn't
  count, including a same-name coordinator who is a different
  generation from the one the edge names; a name match is never
  treated as proof, no token prints, and `!who` repairs nothing.
  An unknown name answers with registry-wide near matches plus the same
  scoped chart. Persistent `· pinned` is distinct from thread-pinned
  ordering: siblings retain the shared agent ordering policy, which
  still ranks only resolved edges.
- `!@NAME <message>` opens a new thread bound to NAME and sends it
  `<message>`. Later owner messages in that thread are requests for NAME,
  delivered to its pane or queue with the usual admission and receipt
  rules. The bridge keeps a reply reader for NAME while it has open
  requests, so its prompts give the usual marker lines and its printed
  replies are harvested from its own transcript, screen, event log or
  session history. Replies post back into the thread.
  A bare `!@NAME` binds without sending anything. The bridge tells NAME's
  parent (its manager, else the designated coordinator) exactly once per
  bound thread, with the `agentctl read NAME` and `agentctl chat thread`
  commands for catching up. Bindings live in `thread-bindings.json` in
  the bridge state directory. An agent has at most one live direct
  thread: opening a new thread for NAME on an owner's path (by `!@NAME`
  or by an owner-terminal `adv chat open-thread` below) ends NAME's other
  direct threads. Each
  ended thread gets one post naming the thread that replaced it (its
  permalink when a workspace is configured, else its thread id), always
  last among that thread's pending bridge posts. Later
  messages in an ended thread are ordinary requests to the bridge's own
  target again, exactly as after `!end`. Threads opened before this
  behaviour keep working until the agent's next new thread ends them.
- `!end`, in a bound thread, ends the binding; later messages there are
  ordinary requests to the bridge's own target again. A binding also ends
  on its own when the agent stops, is replaced, or vanishes.
- `!nobots`, anywhere in a message, keeps that message from the bots
  altogether. Unlike the commands above it isn't owner-only, and it
  doesn't have to come first.

A tagged message gets silence, which is the whole point of writing one in
a channel the bots read. The bridge makes no request for it, adds neither
an acknowledgement nor a rejection reaction, posts no answer or notice,
changes no binding and delivers nothing, whoever sent it and whether
outbound replies are on. A command carrying the token doesn't run, so
`!@worker secret !nobots` opens no thread, and a tagged message inside a
bound thread leaves that thread bound for the next ordinary one. Live
batches, the provider's periodic rescan and the history that fills a gap
all end at the same admission, and the bundled Slack and Discord
providers drop a tagged post before they reduce a stranger to a textless
rejection, so nobody gets a reaction for asking to be left alone. The
cursor still moves past it. The one exception is a listed relay peer: its
post is another team's signed mail, and a token quoted inside that
envelope is prose rather than a person in this channel, so the mail still
arrives. Anyone else posting in a relay channel gets the same silence as
anywhere else, with no quarantine alarm.

The token rule is small enough to remember. The spelling is exact and
lowercase, and the character on either side, where there is one, must not
be a Unicode letter or digit or `_`. Punctuation counts as a boundary, so
`!nobots.` and `(!nobots)` work, while `!nobotsx`, `x!nobots` and
`!nobots_1` are longer words and deliver as usual. (A leading `!nobotsx`
is still an unrecognised `!` command, as any other is.) Nothing parses
quotes, code fences or markdown, so discussing the token inside any of
those suppresses the message too; write `!nobotsx`, or a space after the
bang, when a message has to name it. Editing the token into a message
afterwards does nothing, because the bridge only ever judges a message
when the provider offers it, and it doesn't withdraw work that was
admitted before the token existed. A coordinator's `adv chat open-thread`
refuses tagged text before it posts anything and says why, since that's
the one local path that turns a person's words into a request. Provider
diagnostics may still name the drop by message id, which is how an
operator finds out where a message went; the channel hears nothing.

The owner need not remember the command: asked in plain words ("open a
thread with liteinst", "let me talk to museli-lt"), the coordinator runs
`agentctl adv chat open-thread --agent NAME --text "<the owner's words>"`
itself. That posts the owner's words as the root message, binds the new
thread to NAME exactly as `!@NAME` does, and prints the thread id. When
the coordinator cannot open the thread, it answers with the exact
`!@NAME <text>` line for the owner to paste.

An agent-run `adv chat open-thread` never displaces an existing thread:
it refuses while the agent already has an active binding, listing each
binding (thread, when it opened, who opened it) and the exact
`agentctl chat unbind` command that ends it, and posts nothing. Any
caller not positively proved to be the owner's own path is restricted
the same way. The agent ends a binding only when the user asked for the
rebind, then opens the new thread. The owner's own paths are
unrestricted and replace as above: `!@NAME` in chat (its acknowledgement
names the threads this open replaced) and `open-thread` run by the owner
at a terminal. `agentctl adv chat bindings NAME` lists an agent's bindings
read-only (`--all` adds ended ones, `--json` prints a document), across
every bridge registered for discovery or one named with `--bridge-state`.
`agentctl adv chat unbind --bridge-state DIR --thread THREAD` ends one
binding, records who ended it, and posts an `[agentctl chat bridge]`
notice in the thread. `agentctl adv chat binding-health --bridge-state DIR`
shows every current thread of one bridge and whether its agent still
answers, without tokens; see "Binding health" below. When one existing
thread is broken, `agentctl adv chat rebind-thread` moves that thread alone
to a live agent; see "Repairing one broken thread" below.

Renaming a bound agent is guarded the same way, in both editions:
`agentctl rename OLD NEW` refuses while OLD has an active binding,
listing each thread, unless `--move-bindings` carries the bindings to
NEW (each thread gets an `[agentctl chat bridge]` rename notice) or
`--end-bindings` ends them (each thread gets a bridge notice and later
messages there go to the coordinator). Messages in a bound thread are
routed by the agent's
generation token, so a renamed agent's thread follows it and a thread
never lands with a different agent that later takes the old name.

### Reactions

The bridge marks each accepted request's chat message in two stages. The
**acknowledgement** goes on once the request is durably admitted; the
**receipt** goes on once the agent admits the request as input: for a pane
agent, once the request's prompt is verified in the agent's pane, as described
under "Initialize and run"; for a headless agent, once its model starts the
prompt (see "A headless coordinator"). A **rejection** marks an eligible human
message that the bridge refuses, including a sender who was never allowed or
whose grant expired or was revoked. agentctl shares these defaults with the
bundled Slack provider: 👀 for acknowledgement (Slack `eyes`), ✅ for receipt
(Slack `white_check_mark`), and ❌ for rejection (Slack `x`).

| Key | Absent | Unicode emoji | `null`, `""` or `false` |
| --- | --- | --- | --- |
| `ack_reaction` | inherit 👀 | use this emoji | no acknowledgement, and so no receipt |
| `receipt_reaction` | inherit ✅ | use this emoji | no receipt |
| `reject_reaction` | inherit ❌ | use this emoji | no rejection feedback |

`delivery_latency_reaction` (default `true`, #802 chat-delivery-latency-emoji,
#848 chat-latency-default-on): when on, the receipt reaction shows how long
delivery took (admission to delivered, rounded to the nearest minute). A saved
configuration without the key follows the agentctl default; an explicit
`false` turns it off and stays off. Under
30 s it is the ordinary receipt emoji; then :one: :two: :three: :four:
:five: :six: :seven: :eight: :nine: :keycap_ten: for 1-10 minutes, and
:hourglass_flowing_sand: from 10.5 minutes. For testing, one message can
force the encoding with a `[latency-test N]` marker (N seconds) at the
very start of its text, and only when the test-only configuration key
`delivery_latency_test_override` is also `true`; that message's receipt
uses N as its delivery duration.

An emoji is one line of at most 64 bytes. A key left absent stays absent in the
saved bridge state, so a later agentctl with a different default changes the
bridge's reaction too; a key that is set keeps its value. Only an acknowledged
request earns a receipt, so a bridge without an acknowledgement adds neither.
`adv chat init` refuses a configuration whose acknowledgement and receipt are the
same emoji. An outbound-disabled configuration must disable `ack_reaction` and
may not choose a `receipt_reaction` or `reject_reaction`; their inherited defaults are inactive
when outbound is disabled. The outbound helper receives acknowledgements and
receipts as `ensure_reaction` requests, so it must accept both emoji.

Rejection feedback requires a provider that advertises `message_rejected` and a
helper that implements the guarded `ensure_rejection` action. The bundled Slack
provider reports ordinary new messages, thread broadcasts, file shares and
`me_message` messages. It continues to ignore edits, deletes, bot-message
subtypes, joins, topic changes and other channel notices without reacting.
Non-message events, messages outside the configured channels, invalid message
identities and messages before the saved lineage start also get no reaction.
An older plugin can still run, but cannot report these rejections; `run` logs
that missing capability at each subscription start.

The rejection event carries only channel, message and sender IDs plus a reason;
it creates no request, reply route or prompt. Before writing a reaction, the
Slack helper looks up that exact author with
its own configured client and requires boolean `is_bot=false`. Bot accounts, apps, the bridge's own replies,
and unknown or ambiguous author data receive no reaction. Stream `app_id` and
`bot_id` annotations alone do not identify the author as human. A failed lookup
never proceeds to a reaction.

The helper request has this version-1 NDJSON shape:

```json
{"version":1,"id":"<uuid>","action":"ensure_rejection","channel_id":"C…","message_id":"C…/messages/<ts>","sender_id":"U…","emoji":"❌"}
```

Its response repeats the exact version, UUID and action and uses the standard
reaction receipt, `{"reaction_id":"<message_id>/reactions/x","already_present":false}`,
or the existing bound error envelope. For a new operation, an account result
that fails the human check returns nonretryable `author_not_human` with outcome
`not_applied`. If an earlier attempt may have written the reaction, its outcome
stays unknown even when a later lookup refuses the author. No helper or host
falls back to an unguarded reaction when this action is unsupported.

Rejection feedback is best effort. `run` gives it a separate worker so a blocked
or failed helper does not hold up intake, the committed cursor, accepted
requests, acknowledgements or receipts. An atomic `rejection-reactions.json`
under the state lock retains at most 256 operations and 8 MiB, with no message
text. An operation ID is derived from provider, channel and message identity;
restart, replay and uncertain results keep that same ID. Completed and finally
refused operations suppress repeat attempts while retained. Admission suppresses
queued feedback for that same message, and the worker checks for an admitted or
retired request again before dispatch. A helper already in flight may finish an
earlier valid refusal; the bridge does not remove reactions already applied.
At capacity the oldest terminal record is evicted; replay still derives the same
operation ID. Helpers must durably bind each rejection operation to its first
channel, message, sender and emoji. The Slack helper keeps that binding in its
configured operation ledger, independently of the host's bounded outbox. A
replay after an emoji change returns the original operation's receipt, so an
evicted host record cannot cause a second marker. The helper ledger must remain
with the bridge's state to preserve this history. It retains one bounded record
and an operation lock per rejection; its total disk usage grows with that history.
If all records are pending, new feedback is dropped and logged while intake
continues. Persistence and helper failures are logged without stopping `run`.
Retryable failed or uncertain operations wait at least 60 seconds before retry,
including across restart. A disabled `reject_reaction` leaves pending work dormant;
reenabling it resumes each saved operation with its original emoji. `adv chat tick`
tries at most four due rejection operations in its bounded recovery pass.

Before `receipt_reaction` existed, an absent `ack_reaction` meant 🤖 and the
receipt was always ✅. `adv chat init` saved `ack_reaction` explicitly then, so a
bridge state directory initialized earlier keeps the emoji it was given until
the key is removed from its `bridge.json` while no service runs on it.

If outbound messages use an allowed sender identity, prevent their labelled text
from becoming new requests with a runtime-only exclusion, for example
`adv chat run --bridge-state PATH --ignore-text-prefix '[assistant'`. Repeat the
option for up to 32 prefixes. Matching is literal and case-sensitive after
leading Unicode whitespace; each prefix must be nonempty, at most 256 UTF-8
bytes, and contain no control characters. The default excludes nothing.
Ignored messages still participate in the original provider batch fingerprint,
replay boundary, and cursor commit, but create no request, reaction ACK or pane
delivery. Eligible human messages receive the configured rejection reaction;
bots and apps receive none. This does not suppress already admitted work.
Supply the options on every run; they do not change the persisted configuration
or apply to `adv chat tick`. This exclusion is the operator's, for text a machine
keeps writing. A person who wants one message left alone writes `!nobots`
anywhere in it instead (above), and that message gets no rejection reaction
even when a prefix would have matched it.

In `adv chat run`, a generation-owned worker queues reaction ACKs as soon as the
inbound batch is durably admitted and its provider commit is confirmed. Pane
delivery, later intake, output capture and replies do not wait for that worker.
It runs one ACK at a time through a bounded queue; overflow stays in durable
state for recovery. Failed or uncertain ACKs retain their operation ID and wait
at least 60 seconds before an in-process retry. A restart reconciles pending
ACKs using those same IDs. `adv chat tick` still completes its bounded ACK work
before returning. During service shutdown, queued work remains pending and an
already admitted ACK is owned until bounded completion or uncertain cleanup.

To run intentionally without reactions or replies, set `outbound_enabled` to
`false`, set `ack_reaction` to `null`, and omit `outbound_command`. The delivered
prompt then explicitly identifies the bridge as inbound-only and forbids reply
fences.

### Event sinks: telling other readers what the bridge posted

Another program that keeps its own copy of the conversation (a web client, a
search index) sees the bridge's posts and reactions only when it reads the
provider. If its reads are rate-limited, it sees them minutes late. A provider's
event stream tailed as a person usually leaves other bots' posts out. An event
sink fixes that: the bridge POSTs a small JSON record to an HTTP endpoint for
every message it posts and every reaction it adds, the moment the provider
confirms it. A message record also says who was proved to have written the
post (#3060 chat-authorship-events). A sink may also ask for a wake-up when
the running bridge publishes a changed binding-health document, and that wake
is only a knock to reread that document, so poll stays the truth. A sink may
ask for the bridge's short references too, as a whole snapshot per channel
(#3196 chat-short-refs-push), which is how a reader that doesn't share the
bridge's disk resolves `:thread:` and `:email:` references.

Configure sinks in `event-sinks.json` in the bridge's state directory. Keep
it mode 0600. It chooses the executable that delivers records, so a file that
another user owns, or that others can write, is refused and no sinks run; a
0644 file still loads, because others may not write it. The configuration and
a token may be links to files that pass every check, but a dangling link, a
pipe, a duplicated key or a file that changes while it is read is refused
rather than read in part. A key this agentctl does not know, at the top, in a
sink or in its `curl` settings, is named once in a warning and ignored. If the
file is absent, no sinks run. When a bridge is re-initialised after its state
was moved aside, pass `adv chat init --from OLD-DIR`: the old state's
`event-sinks.json` and each sink's token file are copied into the new state
(never replacing a configuration or token it already has), and the init report
lists what was copied and any missing token. A nested token gets private
parents and sinks sharing one token copy it once. A token that is present but
readable by others, damaged or a pipe refuses the carry before anything is
written, and the configuration is written last, so fixing the token and
running the same init again can succeed.
Without it the new bridge silently pushes nothing, and `adv chat health` warns
(degraded) while an older sibling state (`NAME.old-*`) configures sinks the
live state lacks. `adv chat run` loads the file once at
start for its transport, delivery worker, and binding-health and
short-reference publishers, so
kinds, names, URL, token path, and caps change only at restart and an edit
alone wakes nobody. Token contents at the startup path are read per
delivery. A later command, bang, relay, or trace transport opened beside it
can still read an edited file for posts, which the startup worker may not
serve until restart.

```json
{
  "version": 1,
  "sender": {"id": "U0BRIDGE01", "name": "bridge", "bot": true},
  "sinks": [{
    "name": "reader",
    "url": "https://reader.example:8422/api/v1/live/tail",
    "token_file": "event-sink-reader.token",
    "kinds": ["message.posted", "reaction.added"]
  }]
}
```

- `sender`: the bridge's own account at the provider, as a reader names the
  author of its posts. Optional: give `id` when the sink must file a post under
  the same author a later read of the provider will name.
- `name`: lowercase letters, digits and hyphens. It names the sink's directory.
- `url`: where each record is POSTed, as `application/json`. It must be an
  http(s) URL with a host and no spaces.
- `token_file`: a nonempty path inside the state directory to a file of mode 0600
  holding one token. It is sent as `Authorization: Bearer`, through `curl`'s
  standard input, never as a command-line argument. A token file that others can
  read is refused, and its records wait in the queue.
- `kinds`: `message.posted` covers every reply, top-level fallback and root
  message. `reaction.added` covers every reaction the bridge ensured (its 👀,
  ✅ and ❌). It is sent even when the provider found the reaction already
  there, because an earlier attempt may have added it and lost the answer. A
  sink should take it as "present", not as "one more". `binding.changed`
  covers one wake per changed binding-health revision the running bridge
  publishes. It is explicit opt-in, with no default change and no migration.
  A sink takes a wake only where its `kinds` list names `binding.changed`, so
  an older configuration simply takes none. `short_refs.snapshot` covers the
  whole short-reference document of one channel, offered by the running
  bridge at its first check, on a change, and on a slow heartbeat. It's
  explicit opt-in in the same way, and it's far larger than a message record,
  so give it a second sink on its own route with its own caps.
- `max_queued`: optional, default 1000. The most records kept while the sink
  cannot be reached. Past it, the oldest are dropped.
- `max_age_seconds`: optional, default 900. Older records are dropped.
- `curl`: optional, `{"executable": "/usr/bin/curl", "arguments": [...]}`, for
  a CA bundle, a client certificate or a proxy. The default is `curl` on `PATH`.

Each record is one object:

```json
{"schema": "agentctl.chat-event.v1", "event_id": "message.posted:<operation>",
 "kind": "message.posted", "at": "2026-10-30T16:25:17.953Z", "bridge": "coordinator",
 "channel_id": "C0CHANNEL1", "message_id": "C0CHANNEL1/messages/1793377517.953000",
 "thread_id": "C0CHANNEL1/threads/1793377304.077519", "text": "…", "text_format": "markdown",
 "sender": {"id": "U0BRIDGE01", "name": "bridge", "bot": true},
 "author": {"kind": "agent", "origin": "command_reply", "agent": "lane-a",
            "generation": "sha256:0123456789ab"},
 "binding_id": null, "reply_ordinal": 2,
 "replied_to_message_id": "C0CHANNEL1/messages/1793377304.077519"}
```

A `message.posted` record's `text_format` is `markdown`: the text the bridge
was asked to post, before the provider converted it. A `reaction.added` record
carries `emoji` instead of `thread_id`, `text` and `text_format`, and it
carries no author. Reactions, edits, and deletes gain no author.

`event_id` stays `message.posted:<operation>`. Every command request id is
already a UUID, and internal ids are UUIDs or hashes. No request key or
secret may be put there. The id is not global, so it is not a message
identity on its own. Two bridges can mint the same word, and a fresh id can
name one message again. A same-operation retry can queue the same event
again. A consumer that needs identity checks the channel and the message.

#### Who wrote a post: proof, not routing

Authorship is proof, not routing. The four keys `author`, `binding_id`,
`reply_ordinal`, and `replied_to_message_id` are additive in
`agentctl.chat-event.v1`. A new producer always sends all four on
`message.posted`, with null where nothing was proved. Absent keys mean an
older producer, and they read unknown. `author` always holds `kind`,
`origin`, `agent`, and `generation`.

One rule makes the stamp. A person or an agent is named only from the proof
in hand at writing time, and that stamp is stored with the words where the
words are durable. Current configuration, the current binding, a body
header, an environment name, and a request target are never proof at send
time. Nothing is guessed from text. A name that breaks the registered form,
or a kind and origin pair outside the table below, reads unknown. A bad
generation marker alone drops only the marker.

- **Capture** names the agent whose source the scan chose. Today that is
  the bridge target named in configuration, read from a pane screen, a
  transcript, a headless event log, a cloud session history, or an
  unrecognised TUI screen the bridge can read. That name is stored with the
  reply, so a later repoint does not rename it. Capture carries no
  generation, because the source and the record token are not one snapshot.
  A late line or another bridge prefix at send does not change the origin.
  A transcript block stored after a miss is `capture_miss_reply`, because
  its body starts with a bridge warning.
- **A command** names only a caller proved as the bind guard proves one.
  `chat reply`, `adv chat publish`, and `adv chat open-thread` use that proof.
  Proof is checked over every record of the resolved registry: ancestry
  first, else exactly one matching cloud session record. The host relay
  proof is installed only around a relayed `send`, so it names no chat
  caller. A proved owner terminal is `operator`. An unreadable registry or
  record, an ambiguous nearest pin, a consulted duplicate session, or
  anything that reaches neither proof is `unknown`, with the proved origin
  kept, never agent or operator. That covers a shell with no terminal
  proof, a timer, a service, and a detached process. Ancestry that cannot
  be read, or stops at an unreadable ancestor, proves no pin and the
  session word may then be consulted. An unregistered unknown harness at a
  foreground terminal keeps the bind guard's standing limit. No harness
  ancestor is recognised there, so the terminal proof can read it as the
  owner. Gathering proof contacts no
  Herdr, helper, or provider, and it refuses no command itself, though the
  bind guard may refuse a restricted caller. So an
  unproved `chat reply` is unknown, even where the routed agent is obvious
  to a person. A proved caller may also differ from the routed target, and
  the caller is the name that stands. An open-thread root is stamped the
  same way, even where its text carries the owner's words. The words do
  not make it `operator`.
- **The cloud word keeps the bind guard's standing limit.** A cloud session
  word matched to a record is not a cryptographic claim. It is proof in
  the bind guard's sense, and no stronger.
- **Generation** rides only on a proved agent caller. It is the existing
  token marker of the same record that proved the name. An empty token
  means no marker. No raw token, request key, path, actor word, or
  free-form reason rides in the stamp; the record's `text` is the body
  verbatim and `event_id` carries the operation id. The marker is not an
  inert label: it is 48 bits of the token's SHA-256, binding health already
  exposes it, and a local `expected_token` guard accepts it in place of the
  raw token. Treat a configured sink and its payload as sensitive.
- **Name and scope** stand as written. The name at writing stands for
  good, so a rename does not rewrite history. A name is scoped to the
  registry the command resolved. A bridge state alone does not prove its
  registry. Nothing verifies that the resolved `--registry` is the
  bridge's registry, so a wrong registry can yield unknown or a name
  proved only there.
- **`bridge`** means agentctl itself wrote the notice. It covers the
  watcher alarm, a relay command's receipt text, and a stale-composer
  notice holding a person's draft. None carries an agent name, even where
  a label stands in the text.
- **`trace`** carries the name of the one agent whose transcript or event
  log the driver reads, and no generation. A long run across a rename
  keeps the driver name. Where no transcript or event log stands, there is
  no trace post to stamp.

The `bridge` label and the configured `sender` stay as they are. The label
is a current target name, not identity, and no reader may join on it. The
sender is the provider account. A stamp also proves no pane liveness. It
says what was proved at writing time, not that a pane is alive now.

Kinds are `agent`, `bridge`, `operator`, `trace`, and `unknown`. Origins
are path families a reader may act on, not every internal case. This table
is the whole closed list. A new path adds a row first, or it posts unknown.
`agent` and `trace` always carry a name. `bridge`, `operator`, and
`unknown` never do. A generation rides only on `agent`.

| Origin | Kinds | Paths |
| --- | --- | --- |
| `captured_reply` | agent | Screen, transcript, headless log, cloud history, late block |
| `capture_miss_reply` | agent | Missed block posted from the transcript |
| `command_reply` | agent, operator, unknown | `chat reply`, by caller proof |
| `stored_bridge_notice` | bridge | Uncertain, goal, goal failure, retire |
| `bang_answer` | bridge | Help, who, refusal, mention collision, no-row end |
| `binding_notice` | bridge | Ack, already bound, end, replaced, rename, sweep, unbind, rebind |
| `relay_receipt` | bridge | Relay dispatch receipt |
| `approval_notice` | bridge | Headless approval request, refusal, decision |
| `owner_alarm` | bridge | Held-work warning, repeat, resolved repost |
| `capacity_notice` | bridge | Admission capacity hold and recovery |
| `gap_notice` | bridge | Provider gap reconcile |
| `reply_warning` | bridge | Capture miss, never printed, screen table, runaway |
| `repoint_notice` | bridge | Bridge target moved |
| `stale_composer` | bridge | Stale draft notice, draft included |
| `watcher_alarm` | bridge | Bridge-down watcher alarm, through publish |
| `open_thread_root` | agent, operator, unknown | Root, by caller proof, never the target |
| `cli_publish` | agent, operator, unknown | `adv chat publish`, by caller proof |
| `trace_root` | trace | Daily and replacement roots |
| `trace_entry` | trace | Entry, sent refs or an omission line included |
| `trace_omission` | trace | A stand-alone omission post only |
| `unknown` | unknown | Legacy, lost, or unproved durable fact |

The wire forms are closed. Kind and origin are one pair from the table, in
exact words. `agent` is the shared agent-name grammar,
`^[A-Za-z0-9][A-Za-z0-9_-]{0,63}$`, else null. The chat registry and bridge
config admit a narrower subset, so no name they can hold loses its stamp. `generation` is
`sha256:` and 12 lowercase hex digits, else null. `binding_id` is `sha256:`
and 64 lowercase hex digits, else null. `reply_ordinal` is an integer from
1 to 999999, else null. `replied_to_message_id` is one nonempty line of at
most 2048 bytes, else null. The producer emits one shape for every provider.
It guesses no provider from an id, so a consumer still checks its own
provider form.

Facts ride only where proved. A stored reply carries its record ordinal and
the request message id. A relay receipt carries the message it answers. No
other path carries either. `adv chat publish --reply-to` is a caller word the
bridge cannot verify locally, so it stays provider metadata. A binding
notice carries the binding-health `binding_id` of its exact row, where that
row is in hand when the notice is built. That is the new row for an ack or a
rebind, the ended row for an end, a replaced row, a sweep, or an unbind, and
the row itself for a rename or an already-bound notice. If the final row is
not in hand, the id is absent. No flush-time lookup guesses one. An
open-thread root has none, because it posts before the row stands. Replies
carry no binding id, and no request gains a binding tuple.

Unknown is a real answer, never a gap to fill. A legacy record with no
origin is unknown, even where old fixed text tags it as a bridge notice. An
agent-origin record with no author block is unknown. A typed bridge reply
origin needs no block, because it already proves `stored_bridge_notice`.
Inside a record that passes its file bound and strict JSON parse, a
malformed, oversized, unknown-code, or wrong-typed author block reads
unknown, and a malformed generation marker alone drops only the marker,
keeping the agent. A block pushing the file past 64 KiB, duplicate
top-level `author` fields, or deep nesting can still make the record
unreadable. An older Rust bridge that sends a stored reply sends no author
keys. Nothing dropped is guessed back.

Accepted for #3060, and not called proof: a pre-origin reply whose fixed
text matches a bridge uncertain, retire, or goal notice in its own request
is `unknown` on the pass that backfills its typed origin. If that send
fails or the process crashes, a later pass reads the typed origin and
stamps `bridge` with origin `stored_bridge_notice`; a fresh plain or
fallback operation id can do the same. No durable field tells that backfill
from an origin typed at writing, no author block is backfilled, and fixed
text can promote a pre-origin agent reply that copied the notice. It claims
no agent name, generation, or binding id.

The Python edition has no producer, sink, schema, or fixture here. A notice
file a Python rename queued is `unknown`, and a standing file wins because
the queue is create-only. If that file is lost or corrupt, or Python
crashed after the bindings save and before queueing, Rust regenerates it
from the row's pending source as `bridge` with origin `binding_notice` and
that row's `binding_id`. Rust, Python, and legacy pending sources have the
same typed fields; they prove the notice and row, not the writer. So the
stamp may turn on whether the authorless file stood. That is accepted, and
no agent name is claimed.

One event stands per helper receipt, under that receipt message id. Parts a
helper may post past its receipt get no stamp. This change does not change
the helper protocol. A plain retry and a top-level fallback keep the same
stored context. The first publish caller stands only when a same-UUID
retry is answered from a standing `publishes.json` entry, written after the
helper receipt and pruned by later writes to 30 minutes and 512 posts. If
the response was lost, the ledger write failed, or the entry was pruned, the
retry reaches the helper again; where helper idempotency returns the first
message, the new record stamps the retrying caller, who need not be the
first. A seen receipt plus a failed ledger write can leave two
`message.posted` records under one `event_id` with different stamps. No
publish intent is stored before posting, so retry an uncertain publish as
the same caller if its stamp matters. A duplicate refusal queues nothing.
An in-place edit and a delete emit no event. A stamp says who posted the
message, never that the current edited text is theirs. A delete and a
repost is a new message with a new stamp. An alarm resolved line by edit
keeps the first warning stamp.

Author keys ride through an older running bridge in the proved queue bytes.
A future author key rides through this one. A sink record is still never a
reason to fail a post, and an enqueue failure logs, as before. The record
carries no bridge signature and no channel claim. The sink credential is
deployment trust for the channels a consumer configures, so a credential
holder can already push a fake bridge message. A stamp makes that fake more
specific. It does not prove the holder. Form checking is not proof either:
any local state writer can insert a canonical agent or binding id, so a
consumer trusts bridge-state integrity.

This is the producer only. No consumer in this change stores a stamp in a
message cache, shows authorship, marks a mismatch, or rereads binding
health on a wake. Do not read the keys above as a display. A reader that
does not know them ignores them, and binding truth still comes from polling
`binding-health.json`.

#### `binding.changed`: a publisher wake, not binding truth

`binding.changed` is publisher-only. The running bridge's binding-health
publisher queues one wake per sink that named the kind. It does so after it
writes a revision that differs from the one this process last wrote. The
first write of a process counts, because work may have changed while the
bridge was down. A heartbeat with the same revision queues nothing. A failed
snapshot or write queues nothing and advances no revision. A final check at
stop follows the same rule, before the sink worker is told to stop. Delivery
at stop is not promised. The queue stands for the next run, under its age
and count bounds.

The name is wider than a binding. `binding.changed` means the health
document changed. Time passing, registry facts, and request facts can
change it, not only a binding. A request crossing the stalled bound is one
such change, with no durable write in between.

No command queues a wake. No admission, rename, repoint, sweep, rebind, or
Python path does either. A running bridge notices each within its 10 second
check plus a round that may block, the worker poll, and one post. That sum
is the latency, never a promise. A refused, delayed, or dropped record can
take longer or never arrive. A down bridge queues nothing, and a bridge
refused before its loop queues nothing. Its next first publish wakes with
the then-current revision. A stuck loop wakes nobody. That is the stall
signal standing, so poll and the down-bridge alarm carry those cases. A
wake proves no pane liveness either. Health is durable record state.

```json
{"schema": "agentctl.chat-event.v1", "event_id": "binding.changed:<fresh uuid>",
 "kind": "binding.changed", "at": "2026-12-15T10:00:00.000Z", "bridge": "lane-a",
 "channel_ids": ["C0CHANNEL1"], "revision": "sha256:<64 lowercase hex>"}
```

That record is the whole shape. No rows, paths, tokens, request keys,
sender, text, or free-form words ride in it. Channels and revision come
from the document just written, never a configuration reread. Channels are
the configured list, from 1 to 256 ids of 1 to 2048 bytes each. Outside that
bound the sink logs and queues no wake. Duplicate channels stand once. It
never truncates a list, and health never fails for a sink. The producer
maximum can exceed a consumer's record limit, so an extreme wake can only
be refused there; queue proof bounds known fields, unknown keys ride
through, and a queued record has no size cap. The id is a fresh operation
UUID per changed
revision. If no UUID can be minted, no wake is queued. A revision alone is
never the id, because facts can leave and return to an earlier revision.
There is no queue coalescing. An enqueue failure logs and loses
that wake. The revision still advances, and poll catches it.

One queue serves every kind, so count and age drops stay in force. A flood
of posts can drop a wake, and a flood of wakes can drop a post. The default
bound stays 1000 records and 900 seconds. A refused record is dropped, as
before. Health is written before queueing. Queueing is
synchronous on the owner loop: per opted-in sink, one synced file, one queue
listing, any cap removals, and at most one dropped-count rewrite. A wake
never waits for the dropped-count lock; if it is busy, the wake stands past
the cap and trimming waits for a later enqueue. A lock that cannot be taken
for any other reason, such as a link, a pipe, a wrong owner, or an
unopenable file, disables no cap. The excess oldest still go, logged
uncounted, for a post as for a wake. A stalled filesystem, a
huge queue directory, or many sinks can still delay the loop, so no
wall-time bound stands. Exactly-once is per process and successful enqueue:
a crash between sinks, or a transient failure the revision advances past,
can duplicate or lose a knock. Consumers treat wakes as idempotent hints. A
dropped, delayed, duplicated, or out-of-order wake changes no truth.

Upgrade in this order:

1. Upgrade the consumer. It then knows stamps and wakes.
2. Upgrade and restart each bridge. Author keys need no config.
3. Add `binding.changed` to a sink, then restart that bridge.
   Publisher and worker share startup config, so an edit alone wakes
   nobody.

The other orders are stated, not repaired. New author keys reach an older
consumer and are ignored. A wake to an older consumer is refused and
dropped. New config on an older bridge fails the whole sinks file,
so every sink is off with a log line. A wake queued before a downgrade is
damaged to the older worker. Good records behind it still go, and age or
count drops it. An older config simply takes no wake. Nothing here repairs
config.

#### `short_refs.snapshot`: the whole document, for a reader elsewhere

`short_refs.snapshot` is publisher-only, and it's the one record that carries
state rather than news (#3196 chat-short-refs-push). Whole is the point. This
queue drops records past its age and count bounds, and a dropped snapshot is
healed by the next change or heartbeat, where an incremental record would
leave a hole nothing fills and wouldn't notice retirements either.

The running bridge checks its published `short-refs.json` every two seconds of
loop progress. It flushes a dirty file first, then reads one stamp, so a quiet
bridge pays almost nothing and no sink asking for snapshots means no work at
all. It offers a snapshot on its first check, whenever the stamp moved, and
again every five minutes of loop progress. That heartbeat is doing real work,
since without it a snapshot that aged out during an outage would stay stale
until the next admission. A final check at stop offers only a changed
document, and delivery then isn't promised.

```json
{"schema": "agentctl.chat-event.v1", "event_id": "short_refs.snapshot:<fresh uuid>",
 "kind": "short_refs.snapshot", "at": "2026-12-16T10:00:00.000Z", "bridge": "lane-a",
 "channel_id": "C0CHANNEL1", "revision": "sha256:<64 lowercase hex>",
 "document": {"schema": "agentctl-short-refs/v1",
   "threads": [{"n": 60, "channel": "C0CHANNEL1", "root_ts": "1793377304.077519",
                "root_message": "1793377304.077519"}],
   "messages": [{"n": 120, "channel": "C0CHANNEL1", "message": "1793377517.953000",
                 "thread_root_ts": "1793377304.077519"}]}}
```

There's one record per channel, over the configured channels plus any channel
the document still holds entries for, and an empty channel sends an empty
document. That's how a consumer learns what to clear. Each record is built
field by field from the known v1 fields, so no text, sender, request key,
token, path or unknown key can ride in it however the published file was
edited. The channel is the key, because the bridge label is a current target
name and no identity; arrival order wins within one sink's queue, and the
revision is only there so a consumer can skip a rewrite, since nothing trusts
a producer's clock for ordering. A consumer should skip that rewrite, or the
heartbeat will invalidate its renders every few minutes.

A missing published file is rebuilt once from retained state. One still
missing or damaged offers nothing and advances nothing, so a consumer keeps
the last whole document it was given rather than a guess at an empty one. A
record past 1 MiB, a duplicate number or an entry outside its bound logs and
queues nothing, and nothing is ever truncated to fit. A bridge retaining its
whole request bound publishes well under half the byte bound. Queueing is
synchronous on the owner loop and a snapshot never waits for the
dropped-count lock, as a wake doesn't. Queue proof proves the snapshot whole
before a worker posts it, unknown keys riding through as they do for every
kind.

Upgrade the consumer first, then the bridge, and only then add the kind and
restart. The entry lives in the same `event-sinks.json` as any live message
sink, and an older bridge refuses a kind it doesn't know and turns every sink
off, so enabling this early takes the working push down with it. This is the
producer only; no consumer in this change stores a document or resolves a
reference from one.

Recording never fails a post or a reaction, but local queueing is
synchronous and can delay it; HTTP delivery runs in the worker. The record
goes to
`event-sinks/<name>/queue/` under the state directory, one file each. The
running `adv chat run` delivers each sink's records oldest first, one at a time, and
also picks up records that `chat reply` and other `chat` commands queued. The
outcome depends on the answer:

- a 2xx answer delivers the record;
- a 400, 413, 415 or 422 answer refuses it for good, and it is dropped;
- anything else (no answer, 401, 403, 404, 429, 5xx, or a `curl` that exits
  nonzero whatever code it printed) leaves it queued, and it is retried after
  a pause that doubles each time, up to five minutes. One delivery is bounded
  at 20 seconds in all, past `curl`'s own 15, and a child or wrapper that
  outlives it is killed with its process group.

Agentctl reads a queued record itself and gives `curl` only the bytes it
proved, staged private for that post. Only a regular, unlinked file with a
name the bridge writes, holding one whole record of this schema and a kind the
sink takes, is posted. Keys a newer agentctl added ride through. A record the
queue cap took from a delivery snapshot is skipped, never posted as an empty
body. A link, a pipe, a directory, a sealed or corrupt entry and an unreadable
queue are named once in the service log and never stop the good records behind
them. Names the bridge never writes, crashed temporaries included, are not
records and cost no place past `max_queued`. A state path that is not UTF-8 or
holds a newline cannot be named exactly in `curl`'s configuration, so it is
named in the service log and its records stay queued and retry, rather than a
missing file being posted as an empty body in a record's place.

Dropped records are counted in `event-sinks/<name>/dropped.json`, with the
time and reason of the last counted drop, so a gap can be told from a quiet
bridge. A drop is counted only when its removal succeeded and the short
per-sink count lock could be taken, so concurrent commands under a good lock
lose no count and an unremovable record is logged once rather than counted
on every look. Where that lock cannot be taken for a reason other than a wake
finding it busy, the removal still stands and is logged uncounted. A crash
between cap removals and their count rewrite can lose that batch, so the
count can understate a gap. A delivered record that cannot be removed
is posted again next time and deduplicated by `event_id`. A damaged count file
is logged and left exactly as it stands, never reset. The service log says when
sinks are on and when one starts failing.

## Initialize and run

### Where bridge state lives

A bridge's state belongs to the project it serves, as `.git` does: one
directory per bridge under the registry, `REGISTRY/bridges/NAME/` (#707
chat-prompt-anatomy). Every chat command that takes `--bridge-state DIR` also
takes `--bridge NAME` for that directory, so `agentctl adv chat init --bridge coord
--config chat.json` creates `REGISTRY/bridges/coord/` (and `REGISTRY/bridges/`,
mode 0700). `bridges` is one of the registry's reserved names, like `agents`
and `locks`. A state directory anywhere else keeps working with
`--bridge-state DIR`; a `--bridge-state` that is a link the current user owns
is followed.

`agentctl adv chat migrate-state --bridge-state OLD [--name NAME] [--apply]`
moves an existing state there: with the bridge's `adv chat run` stopped, one
no-replace rename to `REGISTRY/bridges/NAME` (NAME defaults to the agent the
bridge targets) and an absolute canonical link left at OLD, so a relative
registry, a systemd unit, a `services` snapshot, an older prompt's command
and `--bridge-state OLD` keep working unchanged. Without `--apply` it prints
the plan, creates nothing, and proves the same private real `bridges/`,
target, filesystem and stopped runner the move will; it refuses while the
runner lock is held, when the target exists, or when the move would cross
filesystems, with the copy steps. Already migrated means an inspected bridge
under a valid name, by link or in place. An index failure after the move
exits 1 and says where the state stands; the index turned off is named in
the report. Then start the bridge again. Upgrade every agentctl that reads the registry first (watchers,
the team `bin`, a shared build on `PATH`): a build from before #707 lists
`REGISTRY/bridges` as an agent with no record (`record_error`), and a watcher
on such a build reports it.

`agentctl adv chat deregister --bridge NAME` is a dry run: it writes
nothing, lock files included, and archives nothing. It prints the whole
plan and digest for a bridge that is done: claims, open work, queue
rows, discovery evidence, restore units, and alert opt-out words. Stop
and remove its unit first; the command proves no unit. Only apply
archives. Apply takes the canonical state, destination, bridge ID,
device and inode, plan digest, and a reason, then re-proves the plan
under the runner lease, mutation gate, and state lock. It journals
before any queue write, tombstones only unprotected queue IDs, renames
with no replacement to `REGISTRY/archive/bridges/BRIDGE-ID` by default,
and removes only the recorded claims. Nothing is posted, and no
provider, helper, plugin, terminal backend, service manager, or child
process is contacted. Every ambiguous queue refuses. There is no force
and no undo. Rerun the same apply command to resume a crash; once the
claims are gone there is no watcher row, and
`chat status --bridge-state DESTINATION` is how the archive is seen.
While a claim still stands, an incomplete journal is a down row and a
complete or unreadable one is unchecked — never silence, and claims
naming two registries change neither row. Only a completed,
unclaimed archive earns no row. The watcher's episode follows the
deregistration ID rather than the old place, so an archive and a new
bridge there warn apart, and `list` and `!who` name journal-bearing
bridges unchecked instead of ranking past them.

The limits stay: readable stopped discovered state only, same
filesystem, no unit proof, and no proof about a same-key owner out of
scope, with the index off, or unregistered. A window stands between the
ownership scan and a queue write. A tombstone holds only where every
drainer is agentctl 53bcc1a5e or newer. No link is left at the old
place, so a later `adv chat run` there fails on absent state, but `init` or
`launch` there would make a new bridge; the command cannot stop that.
It edits no unit, restore, or alert settings, so a stale opt-out word
may be reported unknown afterwards, and a stale opt-out never greens an
incomplete or unreadable journal while a claim stands. An old build has
no journal fence at all and may re-register or run an archived state if
pointed at it, so upgrade every agentctl and drainer that can touch the
registry first. The Python edition refuses deregister with exit 2 but
takes the same mutation gate and honours the fence.

Across filesystems the command refuses with its remedy, and the remedy
is manual: stop the bridge, copy the directory with its permissions
(`cp -a`), and check it with `agentctl chat status --bridge-state NEW`.
A manual copy makes no journal and removes no claim, so the original
still stands, still claimed, and still warns until you deal with it on
its own filesystem.

The named agent must already exist in the selected registry. Every channel in
`channel_ids`, and every thread within it, routes to that one agent. To give
several agents their own conversations, give each agent its own channel, its
own config, and its own bridge state. Two bridges cannot split one shared
channel by thread. Initialization checks the live pane, plugin installation,
outbound executable, and complete configuration before it creates state:

```sh
chmod 600 chat.json
agentctl --registry /work/project/.agentctl adv chat init \
  --config chat.json \
  --bridge-state /home/me/.local/state/agentctl/project-chat

agentctl --registry /work/project/.agentctl adv chat run \
  --bridge-state /home/me/.local/state/agentctl/project-chat
```

`run` owns an exclusive state lease. Provider intake blocks on the plugin event
stream; it does not poll a REST listing. Terminal reply capture blocks on
Herdr's `events.subscribe` socket with bounded groups of current closing-fence
IDs and a generic predicate for unavailable IDs. The current groups rearm when
reply routes change, so a consumed closing fence left on screen cannot mask the
next reply. A closing fence under an earlier ID of an open request routes to
that request too, because the block may hold new text. Only the generic
predicate matches such an ID, and it stays matched while any closing fence
remains on screen, so such a block is usually captured at the next recovery
scan rather than at once. Exact IDs route through the in-memory durable-state
index; all 2,048 active requests fit within the subscription budget of 128
predicates, 32 KiB per predicate and 96 KiB total. Provider notices and
SIGINT/SIGTERM interrupt that wait through a local wake descriptor. While the
agent works and a request is open, `run` also reads the pane itself every 2
seconds, as described below. A disk-backed terminal and delivery reconciliation
occurs every 300 seconds by default and can be changed with
`--reconcile-interval`. Every 10 seconds `run` also scans the request records
for prompts left waiting to be typed and tries them again while the agent is
idle or done, as described under Prompt delivery below.

A provider `Gap` never stops the bridge (#2440 chat-bridge-never-halt). A batch
holding one gap event is admitted like a checkpoint: its cursor is the gap's far
side, where the provider's stream goes on, and it is committed through the normal
path, so `run` keeps running. The messages sent inside the gap come back from the
provider's history: the Slack plugin's periodic rescan lists the last day of the
channel and admits what the stream did not carry, and the request store's dedupe
by message key drops any copy already admitted. The host records the gap in
`gap.json` (phase `resolved` only, the record older hosts read) and in
`gap-reconcile.json`: the reasons, the cursor before and after, and the window
from the last commit before the gap to the gap. `run` puts ONE line in the
agent's pane (message ID `chat-gap-reconciled-<observed ms>`) and posts ONE
owner-alarm notice, each naming the window in ET and, when part of it is older
than the rescan's 24 hours, saying those messages cannot be backfilled.
`chat status` shows the record as `gap_reconcile` for 24 hours, with `finished`
once the agent was told and the provider has stayed alive 5 minutes past the
gap (several rescan passes); `adv chat health` reports an unfinished one as
DEGRADED. An older host never reads `gap-reconcile.json`, so a rollback leaves
an unfinished reconcile unfinished.

Only a gap mixed with other events in one batch, which breaks the protocol, keeps
the old halt: the host journals it `unresolved`, keeps the prior cursor, sends no
commit and refuses automatic reconnect until an operator acts. A provider gap
that arrives while an interrupted admission waits for its exact replay
supersedes that admission (the provider will not replay it, and its messages
are inside the gap's window).

The retry approvals below are optional now. They apply to an `unresolved` gap an
older host journaled for a provider gap, which this host no longer refuses to
reconnect past: its next admitted batch resolves the gap and opens a reconcile
for its window. An operator may still approve a retry of the kept cursor
instead, but only when the saved boundary is exactly one
committed `Checkpoint`, the gap proposes that same cursor, and independent
provider evidence establishes that retrying that fixed cursor is safe. Stop the
runner and review its backend's explicit retention-boundary recovery policy
first. The host does not interpret a provider's free-text reason as proof.

```sh
agentctl adv chat retry-checkpoint-gap \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --expected-gap-sha256 "$GAP_SHA256" \
  --expected-checkpoint-sha256 "$CHECKPOINT_SHA256" \
  --expected-configuration-sha256 "$CONFIGURATION_SHA256" \
  --keep-cursor "$COMMITTED_CURSOR" \
  --evidence-file /home/me/private/provider-evidence.json \
  --evidence-sha256 "$EVIDENCE_SHA256"
```

Supply lowercase SHA256 digests of the exact reviewed `gap.json`,
`checkpoint.json`, `bridge.json`, and evidence file bytes. Evidence must be a
private nonempty JSON object of at most 64 KiB. It is retained as an explicit
operator attestation, not a host-verified claim about provider history. The
command verifies the stopped runner lease, all local digests, and the exact
committed checkpoint receipt; it refuses message-bearing boundaries, including
messages excluded by a runtime prefix filter.

Approval writes only a bounded audit under `gap-retries/`; it preserves the
cursor, request bytes, UUIDs, and unresolved diagnostic. Status reports
`gap_retry_approved: true`. The identical checkpoint at the kept cursor takes the
retry path below; any other batch resolves the gap as described above. A new exact provider commit
resolves the gap and clears reconciliation; an interrupted resolution is
repaired from that new committed receipt. A new gap revokes the approval before
it is published. Audits retain original state and evidence without eviction,
with a limit of 64 records and 512 KiB per record. This procedure cannot reset
to the provider head, accept loss, replay quarantined work, or claim recovery
before provider confirmation.

For a committed boundary containing messages, use the separate explicit
`adv chat retry-boundary-gap` operation only after reviewing evidence that the
provider can replay the **exact original batch** at the saved cursor:

```sh
agentctl adv chat retry-boundary-gap \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --expected-gap-sha256 "$GAP_SHA256" \
  --expected-checkpoint-sha256 "$CHECKPOINT_SHA256" \
  --expected-configuration-sha256 "$CONFIGURATION_SHA256" \
  --keep-cursor "$COMMITTED_CURSOR" \
  --evidence-file /home/me/private/provider-evidence.json \
  --evidence-sha256 "$EVIDENCE_SHA256"
```

It applies the same stopped-runner, digest, evidence and committed-receipt
checks. The audit additionally records exact-boundary authority. The complete
ordered event fingerprint, event count and every retained message guard must
remain equal, including original full provider payloads. Matching only a
message ID or text is insufficient; current REST metadata may differ from the
original event. A checkpoint cannot replace a message-bearing boundary, even
when a runtime prefix filter excluded its message from actionable work.

Approval does not fetch messages, change the cursor, clear the gap, reset to
provider head, or accept loss. The next generation must replay the original
inclusive boundary; any mismatch stops without provider acknowledgement.
Only a newer exact committed replay resolves the incident. Same-cursor replay
creates no new requests or ACK/reply UUIDs, even if the current prefix policy
differs; existing quarantines remain intact. New gaps revoke this authority,
and the same receipt-based crash recovery and bounded audit retention apply.
The checkpoint-only command continues to refuse message-bearing boundaries.
An older host that cannot read an exact-boundary audit fails closed; keep the
matching host available through retry and confirmation.

A different problem has no gap at all: on reconnect the provider offers, at the
saved inclusive cursor, a batch whose content differs from the saved boundary.
A provider that can resume at that cursor only as a synthetic checkpoint does
this whenever the saved boundary also carried a message. `adv chat run` refuses the
batch without acknowledging it, journals the refusal in
`boundary-mismatch.json`, and stops the provider instead of reconnecting:
every reconnect would be offered the same batch. While the file names the
current boundary, every start refuses before subscribing. `chat status`
reports it as `boundary_mismatch`, sets `healthy: false`, and names the
recovery in `boundary_mismatch_recovery`.

When the offered batch is a checkpoint only and every saved boundary message
is already a stored request, replacing the boundary with that checkpoint loses
nothing. Accept it with the service stopped:

```sh
agentctl adv chat accept-checkpoint-boundary \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --keep-cursor "$CURRENT_CURSOR" \
  --expected-checkpoint-sha256 "$CHECKPOINT_SHA256" \
  --expected-configuration-sha256 "$CONFIGURATION_SHA256"
```

It refuses unless the runner lease is free, both digests match, the cursor is
the current one, no admission transaction or unresolved gap remains, and the
boundary's provider commit is confirmed by its receipt. Each saved boundary
message must be a retained request with the same content that is acknowledged
(or has acknowledgements disabled) and was delivered or replied to, or a
retired request with the same content. A message excluded by a runtime prefix
filter has no request, so its boundary is refused. A journaled refusal whose
offered batch carried messages is refused too.

Acceptance writes one audit under `boundary-acceptances/` (the reviewed
checkpoint and receipt, the configuration digest, the journaled refusal, and
each message's request evidence; at most 64 records) and removes
`boundary-mismatch.json`. It changes no checkpoint, receipt, request, or reply
bytes, and status reports `boundary_checkpoint_accepted: true`. The next
generation may admit exactly one checkpoint at the kept cursor in place of the
saved boundary; anything else there is refused and journaled again. Once that
checkpoint is admitted, the audit names an earlier boundary and authorizes
nothing more, and delivery resumes after the cursor.

For a bounded local work recovery pass while the daemon is stopped (`tick` does
not repair provider gaps):

```sh
agentctl --registry /work/project/.agentctl adv chat tick \
  --bridge-state /home/me/.local/state/agentctl/project-chat
```

Inspecting status is provider- and Herdr-free and does not perform recovery
writes:

```sh
agentctl chat status \
  --bridge-state /home/me/.local/state/agentctl/project-chat
```

Inspect one exact active retained request for latency/audit evidence without a
provider, outbound helper, Herdr call, or state write:

```sh
agentctl adv chat inspect \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --request 64_LOWERCASE_HEX_CHARACTERS
```

The stable output schema is `agentctl-chat-request-inspection/v1`. It contains
the request phase and source IDs; `provenance.host_batch_sequence`,
`provider_sequence`, `delivery_id`, and cursor; `timestamps.admitted_at_millis`,
`delivery_started_at_millis`, `delivered_at_millis`, `ack_started_at_millis`,
and `ack_completed_at_millis`; delivery and acknowledgement receipts; and a
bounded `replies` array with each ordinal, phase, operation ID, provider message
ID, `captured_at_millis`, and `sent_at_millis`. Start timestamps record the first
durable attempt. Delivery, ACK, and reply completion timestamps remain null
after failed or outcome-unknown operations and are written only with positive
Herdr/provider evidence. The command accepts one exact key and reports only an
active retained request. An acceptance harness that later calls `chat close`
must copy and fsync this inspection document first.

Each request prompt (#707 chat-prompt-anatomy) is one header line, a blank
line, the message between two tag lines, a blank line, and a short footer:

```text
[from Ada Lovelace via slack #team-chat · sent: 2026.10.30:10:51 EDT · reply: CHAT_REPLY_007]

<chat_message>
the message, exactly as sent
</chat_message>

Reply between a line <CHAT_REPLY_007> and a line </CHAT_REPLY_007>, with no tool call between them; send several replies when that helps (progress updates, one reply per topic), each in its own pair of the same two lines (the same reply ID for every reply to this request). A reply written only in your thinking is not delivered: print each pair as ordinary text.
Earlier messages in this thread: agentctl chat thread 007
If you have trouble, run: agentctl chat help 007
```

The header uses the grammar of `agentctl send`'s sender header, `[from SENDER
via ROUTE · KEY: VALUE ...]`. SENDER is the sender's label from the
configuration's optional `labels.senders` map (provider sender ID to display
name), else the provider ID; ROUTE is the subscription plugin's name and the
channel's label from `labels.channels`, else the channel ID:

```json
"labels": {
  "senders": {"U0EXAMPLE": "Ada Lovelace"},
  "channels": {"C0EXAMPLE": "#team-chat"}
}
```

A sender label is words joined by single spaces; neither kind may hold `·`,
`]`, a line break or another control character, and each is at most 64 bytes.
A configuration that breaks these rules is refused when it is read.

`sent:` gives the message's own create time in the bridge service's local time
zone: the one the C library resolves from `TZ` when it is set, otherwise from
the host's `/etc/localtime`. Set `TZ` in the service's environment to choose
it; the zone's abbreviation is always printed, or its offset as `UTC-04:00`
when the abbreviation is unusable, and UTC is used when the local time cannot
be read. When the prompt is typed 120 seconds or more after that time, as after
a bridge outage or behind a busy agent, the field also says how much later, as
`sent: 2026.10.07:08:45 EDT, delivered 1 h 12 min later`, so an agent handed
several held messages at once can tell how old each one is. The queue decides
it when it types the prompt: the bridge queues the create time, and the drain
rewrites the field in the first line. (Prompts queued by an earlier release
open with `Sent 2026.10.07:08:45 EDT.` instead, and are still retimed.)
`reply:` names the request's reply markers, or the reply command of a
operator-forced command-only prompt that agents find by caller
lookup (below). An
inbound-only bridge's header has no `reply:`, and its footer says that nothing
the agent writes reaches the chat.

The message stands between the tag lines `<chat_message>` and
`</chat_message>`, exactly as sent; a line of it that reads as one of these
tags (in any case, whatever spaces or invisible characters it holds) is printed
with `<\` in place of its first `<`, as `<\/chat_message>`, so the message
cannot close its fence early. The tags are stable. When a provider payload with schema
`google.chat.message.v1` quotes an earlier message, a `Quoted message:` block
comes before the opening tag: a line naming that message, then its text with
every line prefixed by `> `, or an empty line by `>` alone. A long quote keeps
whole lines from its beginning and its end, with one line `...N chars
elided...` between them, where N is the number of characters left out (`...1
char elided...` when N is 1); only a line too long to show whole is cut
inside. The `Quoted message:` line then states how many characters the
provider's quoted text has. N counts characters of the quote after each CR LF
pair has become one line break and white space at both ends has been trimmed;
the `Quoted message:` count is of the provider's text before those changes.
Header words and quoted text stay on one line each and control characters are
replaced, so this text cannot break a later terminal capture. In them, the `<`
of a reply-marker token such as `<CHAT_REPLY_` is printed as `‹`, and each
character of a run of three or more backticks or tildes as `ˋ` or `˜`, so no
row can form a reply marker or open a code fence however the terminal wraps a
long line. These tokens are found as if every non-ASCII character and every tab
were absent, because a terminal program may drop a character it draws with no
width. The look-alikes count as absent too, so when replacing one token joins
its neighbours into another, as in `<<CHAT_REPLY_`, that one is replaced as
well, and no marker or fence forms whichever of these characters a terminal
drops.

The footer gives the marker rule in one line, the command that prints the
thread's earlier messages for a reply in an existing thread, and `agentctl chat
help ID`, which explains the rest: when to use the reply command, sending each
reply one way only, and checking `chat sent`, with this request's exact
commands, ending with the explicit `chat reply` command (state directory and
request key included) for when lookup cannot find the bridge. A command is
left out when a word of it cannot be printed on one line or holds such a
token.

**Finding the bridge.** When `adv chat run` starts it records its state directory
and `--registry` in the per-user bridge index,
`$XDG_STATE_HOME/agentctl/chat-bridges/` (default `~/.local/state`; one JSON
file per state directory, schema `agentctl-chat-bridge-index/v1`;
`AGENTCTL_CHAT_BRIDGE_INDEX` names another directory, or `off`), and reads
its entry back through discovery. Once discovery can prove it, its prompts
print the short commands, `agentctl chat reply ID --file FILE`,
`agentctl chat thread ID`, `agentctl chat sent ID` and `agentctl chat help ID`,
and those find the bridge the way `git` finds its repository: `--bridge-state
DIR`, or `--bridge NAME` for `REGISTRY/bridges/NAME`, when given; else
`$AGENTCTL_CHAT_BRIDGE`; else every bridge in `REGISTRY/bridges/` and the
index. Discovery proves its pool (#3049 chat-lookup-state-failures): absence
is empty, but a sealed, linked, file or crowded `bridges/` or index, a
corrupt, public, linked, pipe or oversize entry, an unreadable state, or one
physical state claimed for two registries is named unchecked, in rename and
`adv chat bindings` too. Names sort before either 256-entry cap, every `bridges/`
entry is evidence, index temporary names are noise, and identity is physical,
so bind-mount and link spellings are one bridge. A lookup refuses on
unchecked evidence that could target the caller rather than prove uniqueness
from a partial pool, a proved-gone state alone excepted, and names
`--bridge-state DIR` as the remedy; ordering and `!who` display facts still
read the proved bridges. Of the proved bridges it keeps those whose
`bridge.json` targets the calling agent (the registered agent whose pinned
harness is the caller's nearest ancestor, over every record of each registry
asked, else `$AGENTCTL_AGENT` in the working registry when ancestry names
nobody there), and asks the reply ID first: a stopped bridge that gave it
outranks a running one, liveness, an exclusive runner lease, only narrows
several that fit, and a corrupt alias or request record is its own error,
never no such ID. Bridges that type into one pane already have disjoint
`reply_alias_range`s. A named or environment state is attributed to a
registry by its placement or the proved index, or not at all. REGISTRY is
`--registry`, or, when that is the bare default `.agentctl` and the working
directory has none, the nearest `.agentctl` above it; `./.agentctl` names
this directory's own, a nearer file does not stop the walk, a link to the
home plugin home never joins it, and a deleted working directory keeps the
explicit or environment registry. None or several fitting is an error naming
the bridges considered. The program is plain `agentctl` only when no
relative or empty `PATH` entry precedes an absolute program this user can
execute that is the service's own file, or a wrapper whose bounded
`--version` probe, in its own process group inside one deadline, is this
build's (for a build that names its commit); otherwise it is the service's
absolute executable path, so an older build on `PATH` never receives syntax
it does not know. A service that cannot write or prove the index logs why
and prints the explicit forms, as releases before #707 did:

```sh
/opt/agentctl/bin/agentctl chat thread \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --thread spaces/example/threads/one --last 10
```

If that executable's file has been deleted, an explicit command names the file
now at the same path, normally the build that replaced it; with no file there,
`chat thread` starts with plain `agentctl`. Every command an earlier prompt
printed keeps working: `--bridge-state`, `--request`, `--reply-id` and
`--thread` are still accepted.

`thread` prints the thread's retained requests and the replies captured for
them, oldest first, each with its UTC time, its age, and whether a reply was
sent. It drops the line breaks at the end of each request or reply, prefixes
every line of message text with `> `, or an empty line with `>` alone, and
rewrites reply-marker tokens and fence runs the same way as the prompt. Times
come from the bridge host's clock, and the entries are ordered by them. `--last`
selects how many of the most recent messages to show (default 10, at most 100).
The bridge retains only requests it admitted from allowed senders that have not
been retired, so retired requests, other senders' messages, and anything the
bridge never received are absent; the provider's own thread is the complete
record. Like `inspect`, it reads under the shared state lock and never writes
state or contacts Herdr, a helper, or a provider.

`sent` lists the replies the bridge holds across all retained requests, or one
request's with `--request KEY`, newest first, so an agent can check what reached
the chat:

```sh
agentctl chat sent --bridge-state /home/me/.local/state/agentctl/project-chat --last 10
```

Each entry gives the time the reply was sent, or captured while it is unsent,
in UTC with its age (a record kept before send times were recorded shows its
capture time and says that its send time is unknown; entries are ordered by
these times); its number within its request; the request key; the chat
message and thread it answers; and its outcome: `sent as` the provider's message
ID once the provider accepted it, `captured, not yet sent`, or `send in progress
or outcome unknown`, which the service retries with the same operation ID so it
is never posted twice. The first 300 characters of the reply follow, quoted as
`thread` quotes them. `--last` selects how many (default 10, at most 100), and
`--json` prints one document, schema `agentctl-chat-sent/v1`, with the same
fields, times as Unix milliseconds, `retained` (how many the bridge holds), and
each reply's whole text. Like `thread`, it holds only replies of requests that
are not retired, reads under the shared state lock, and never writes state or
contacts Herdr, a helper, or a provider.

A terminal draws a reply rendered: wrapped at its width, with Markdown markers
drawn as styles and tables as box drawing, and Claude Code shows text written
before a tool call in the same turn as one summary line. `adv chat run` therefore
also follows the transcript the coordinator's harness writes (Claude Code's
session file, Codex's rollout, or Muse's session journal), found from the
coordinator's registry record (its harness, process, working directory and
conversation ID) and looked for again every 30 seconds. Only transcript blocks
recorded after a request's prompt reached the coordinator count for it, since
the agent cannot have answered an ID it had not seen. A block read from the
screen is paired with the newest such transcript block under the same reply ID
that it renders: the same characters once whitespace, box drawing, inline
Markdown markup, link targets, backslash escapes, the markers that open a
quote, heading or list item, and code fence and table delimiter lines are set
aside, or, for a text with a table, the same characters in another order, as
when its cells wrap. A paired block is skipped if the request already holds
either text, and otherwise stored with the transcript's text. A complete
transcript block that pairs with no screen block is stored even when no read of
the screen shows it, as when Claude Code collapsed it or it scrolled away,
unless a screen block under the same ID that pairs with nothing is about as
long, which then takes the transcript's text (a screen can draw a table so that
no rule pairs the two, and the screen's text is the mangled one), or its text
(of at least 24 such characters) is visible elsewhere on the screen, or a stored
reply of the request reads the same in that sense. A transcript block a
capture stored, or found already held, is not weighed again by that service. Before a capture the service waits up to one
second, once per reply ID, for the transcript to hold a block whose closing
marker the screen already shows on a row of its own. The service log names the
transcript it reads, says when none is found or one cannot be read, and says
`captured with its text from the coordinator's transcript` for each reply
stored with transcript text. With no transcript, or with
`AGENTCTL_CHAT_REPLY_TEXT=screen` in the service's environment, a pane
coordinator's replies keep the text read from the screen, and replies are told
apart as they always are. That setting never removes a headless coordinator's
event-log reader (#3055 chat-reply-harvesting-default): one is installed when
the bridge starts on it, and on a repoint to one where a screen-setting pane
start left no reader to retarget, because it has no screen and the log,
followed now or when it appears, is its only source. A repoint back to a pane
keeps that reader, so restart the bridge if that pane must give screen text
under the setting. Screen reads decide everything else: delivery,
readiness, forms and feedback. While a transcript is followed, screen text
is the last resort: a
screen block the transcript does not pair is held back for up to 60 seconds
from when a capture first read it, for the transcript to catch up. After that a
block without a table is stored as the screen drew it, and a block with a
table, which a screen draws mangled, is refused once, logged as `SCREEN TABLE
REFUSED`, posted to the channel as an `[agentctl chat bridge] WARNING:` notice in italics, and told to the
coordinator with the `chat reply` command that sends it, as a capture miss is.

A record that names no conversation, and no process that finds one (as an
adopted coordinator's can), does not leave the bridge on screen text alone. The
transcript is then discovered: first through the harness process whose
environment names the coordinator's Herdr pane, then, for Claude Code, as the
newest of the 8 most recently written transcripts in the coordinator's project
directory whose last 8 MiB mention the reply ID of a request delivered to it
and not answered. A Claude Code conversation found through a live process is
bound into a record that names none, exactly as `bind-session` binds one and
with its checks (a conversation another record holds or another live pane
reports is refused), at the next scan that finds the record's locks free: the
bridge never waits for them. A transcript found only by its content is read but never
bound. At each scan the bridge also looks for capture misses: a request
delivered and not answered whose reply block the transcript has held for 2
minutes or more; a printed block that was never stored, for an answered
request too; and a request that was never printed at all, when its turn has
ended with tool calls after its delivery and no reply block for it (a reply
written only in thinking is never printed). A held block is posted from the
transcript with a warning line; the rest are warned about, never held or
dropped. A never-printed miss is rechecked against a fresh transcript poll
before its warning is built, and again before the coordinator notice is
typed, so a timed reply printed while a slow step ran, with capture still
behind it, is not called not sent (#3055). A block with no time defers that
warning by the 2-minute grace from when the watch first saw it. No transcript
capture stores such a block, so the screen is given that grace first, and a
request still unanswered after it is warned about. Each is logged as
`CAPTURE MISS`, posted to the channel once as an `[agentctl chat bridge]
WARNING:` notice in italics, and, a historical late continuation of an
answered thread aside, told once to the coordinator, as a reply
reminder is typed (only while it is ready, never behind another prompt), with
the `chat reply` command that sends the reply; a notice it was not given is
tried again at most every minute while the miss lasts. The bridge records
where reply text comes from, and the current misses, in `reply-source.json`
in its state directory.

Every capture miss names a request this bridge admitted and still retains
(#3093 foreign-marker-miss), by its assigned short ID, a number continuing
its run, or its long ID. Two bridges can read one agent's transcript, so a
marker whose ID names no retained request is not a reply this bridge missed:
it belongs to the other bridge, to a request that was retired or forgotten,
or to a number the agent guessed. The watch leaves it alone entirely, with
no warning, no coordinator notice and no entry in `reply-source.json`, so it
cannot degrade this bridge's health. The retained request decides it, not
the alias range, because a bridge with no range configured could have
assigned any number. Quiet is not acceptance. `chat reply` still refuses an
ID no retained request was given, and a capture of the screen still reports
an unavailable number in this bridge's own range to the coordinator, as
below.

The transcript followed is always the current target's (#852
unknown-tui-bridge). An `adv chat repoint` drops everything read of the previous
agent and looks for the new agent's transcript at once; for a headless agent
that transcript is its wrapper's event log, whose `assistant.text` events are
read exactly as a harness transcript's text (#1974), and only while no such
log is followed does a headless target reply solely through `chat reply`. A
target whose harness writes no transcript agentctl reads, such as one adopted
with `--harness unknown`, replies through its screen: `adv chat health` says
`reply text: the screen only: the target's harness (unknown) writes no
transcript agentctl reads ...`, and never names another agent's transcript (a
`reply-source.json` written for the previous agent reads `not looked for yet`
until the service records the new one). An agentcloud target has no local
transcript or screen to read: its replies come from the session's own history
(`agentcloudctl history`), which the bridge reads where it reads a screen for
other targets, and `adv chat health` says `reply text: the agentcloud session's
history: ...`. Its receipt needs the same kind of evidence: an
`agentcloudctl send` that exited 0, or the session's history showing the
prompt under its idempotency key. A request with neither is sent again under
the same key, which agentcloud journals at most once (#896
chat-receipt-needs-evidence).

Its screen is read in the layout above even when its program draws it
differently. A screen whose every row starts one or more columns in, with turns
labelled `You: ` and `Agent: ` (as agentterm draws them), loses that margin,
its input frame at the bottom and any box down its right edge; a `You: ` row is
read as a prompt row and the wrapped rows of an `Agent: ` row as its text, and
rows are joined where the pane wrapped them at a word boundary.

On every screen, and in an agentcloud session's history (#852
unknown-tui-bridge), a tag that shares its row with other text counts as a
marker where it stands as one. An opening tag counts while no block is open (or
on a bullet row at the left edge, which starts a new message), when it starts
the text of a message, of a paragraph, of a row after a finished sentence, or
follows a lead that ends with a colon, such as `Agent: <CHAT_REPLY_046>` or
`Here is my answer: <CHAT_REPLY_046>`. A closing tag counts when it closes the
open block of its ID, or, with no block open, when it ends a finished sentence
at the end of its row. Text before such an opening tag is dropped, text after
it on its row is the reply's first line, text before a closing tag its last,
text after a closing tag is dropped, and a row holding both tags is a whole
reply. A tag elsewhere, such as one in the middle of a sentence (`my reply under
<CHAT_REPLY_046> did not go out`), in a backtick code span, a code fence or a
tool call, is quoted, not a marker. So an example written after a colon, such as
`Wrong: <CHAT_REPLY_046>Done.</CHAT_REPLY_046>`, is read as a reply: wrap an
example tag in backticks. A block posts only under the ID of a request of this
bridge that is still open; blocks of a closed or retired request, which stay
on screen after it closes, are never posted and are not reported either. A
block under an unknown ID, one with no
closing tag, and a closing tag with no block are each reported to the agent. So
is a tag of an open request written with a character missing or extra, such as
`<CHAT_REPLY_046` with no closing bracket, `< CHAT_REPLY_046 >`,
`&lt;CHAT_REPLY_046&gt;`, `[CHAT_REPLY_046]` or a lowercase name: its row is
reported once, its block is not sent, and the notice asks for each tag exactly
as the request names it, or for the reply through `agentctl chat reply ID
--file FILE`. A name with no bracket beside it is how a tag is mentioned, and is
not reported; nor is `CHAT_REPLY_046>`, which is how the bridge's own quotation
of a tag reads once a pane drops its leading `‹`. On every screen, the rows of the
bridge's own request prompt that name the tags (its `reply: <CHAT_REPLY_ID>`
header field and its `Reply between a line ...` instruction) are never read as
tags, and every notice about a reply that did not go out ends by naming
`agentctl chat reply ID --file FILE`.

A reply printed between its two marker lines can still be missed or delayed:
a terminal agent can redraw or clear its screen before a capture reads it, and
a headless log can stay unreadable. The fallback is to write the reply to a
file and run `agentctl chat reply ID --file FILE`. A marker prompt never names
that command (#3055 chat-reply-harvesting-default), so harvesting never reads
as one of two equal ways to reply. `adv chat run --offer-reply-command` prints the
exact command in a reply reminder and a mid-turn notice, only as that
fallback, and `chat help ID` always gives it in full, with the explicit form
last:

```sh
/opt/agentctl/bin/agentctl chat reply \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --request 64_LOWERCASE_HEX_CHARACTERS --reply-id 001 --file PATH_TO_YOUR_REPLY
```

`chat help` names the two marker lines as the normal way to reply, since that
text also stays in the agent's terminal, where the owner may be reading, and
the command only for a reply that must go before the agent's turn ends or one
written between the lines that did not reach the chat: one reported as not
sent, or one that `chat sent` does not list, as when the screen was redrawn
before the service read it. It asks the agent to send each reply one way only,
and to print a reply between the two lines at the end of its turn if the
command fails twice for it.

`reply` stores the file's text as a reply of the request, as if the service had
read it between the two marker lines of the reply ID, and the service sends it
like any reply it reads. The same rules apply. The ID must be one that the
request's prompt gives: the request's reply alias, or `<nonce>_<ordinal>` with
any valid ordinal. Neither the key nor the ID is a secret; both must match so
that a reply meant for another request is refused. The file is read with a
1 MiB bound, the line breaks at its end are dropped, and the text must be
nonempty, hold no terminal control characters, and have no line that is a reply
marker line. A text that does not fit in 28,000 UTF-8 bytes is stored as
consecutive replies, each opening with `(part k/N)` on a line of its own (#2439):
cuts fall at line ends, and a cut inside a code fence closes the fence and opens
it again in the next part. The command reports the first part's ordinal. A closed
or retired request takes no more replies. A text the request already holds,
read from the screen or stored by an earlier command, is not stored again, so
running the command twice sends that text once. Nor is a text that reads the
same as a held reply once drawn on the screen (whitespace, box drawing and
inline markup aside; between a Markdown source and its screen rendering, also
with a table's cells wrapped): a reply sent with the command and then read from
the screen in its rendered form, or the other way round, is sent once, and the
command answers `already_stored` with the held reply's ordinal. The command prints one JSON
object with `request`, `reply_id`, `outcome` (`stored` or `already_stored`),
`ordinal`, `phase` and `service_woken`, and exits 0. A refused reply exits 1
with the reason on standard error and stores nothing; that includes an empty or
blank text and a file over 1 MiB. A state that cannot be read or written
also exits 1, and so does a result that cannot be printed after the reply was
stored. Exit 75 means nothing was stored and the same command can succeed later.
A usage error exits 2, and so does a file that cannot be read or is not UTF-8.
The command never contacts Herdr, a helper, or a provider. It is safe while

Before storing, `reply` refuses a near-duplicate (#1239): a text that matches a
post this bridge sent in the same channel and thread in the last 30 minutes —
exactly, or with a word similarity of 99% or more — exits 1 naming the earlier
post's ET time and id, and stores nothing. Run again with `--allow-duplicates`
to send it anyway. A retry of a text the request already holds is still
`already_stored`, never a refusal, and a reply in another thread is never a
duplicate. The comparison reads only the bridge's own records.

Once the reply is stored, `reply` removes the `--file` and prints `removed
FILE` (#1240); a refused or failed run keeps it. `--keep-file` keeps it, and
`--file -` reads standard input and removes nothing. Only a regular file the
caller owns is removed: a symlink or another uid's file refuses the command
(exit 2) before anything is stored.
`adv chat run` runs, because it opens the state without the recovery that
`adv chat run`, `adv chat tick` and `chat close` perform when they open it, and it holds
off SIGHUP, SIGINT, SIGQUIT and SIGTERM while it stores the reply.

A running service with outbound replies enabled listens on a datagram socket,
`.wake.sock` in its state directory, with or without `--offer-reply-command`,
which decides only whether reminders and notices print the exact command.
(Before #392
chat-reply-no-wake, the Rust edition listened only with that option, so a
reply stored without it waited for the next reconciliation or a restart; the
Python edition always listened.) After it stores a reply that is not sent
yet, `reply` sends the request key to that socket, and the service sends the
reply at once instead of at its next reconciliation. A thread of its own sends
it (#858 chat-reply-wake-latency), so a reply goes out within a second even
while the owner loop is busy, for example typing a prompt into a pane that is
slow to take it; replies keep their order and the thread post-rate breaker,
because both senders take the same publish lock. The log names any step of the
owner loop that takes 10 seconds or more (`slow owner-loop step: NAME took
Ns`). `service_woken` says
whether the key was sent to a socket of the current user at that path; nothing
confirms that a service received it. Without a listening service, the reply is
sent at the next reconciliation, when the agent goes idle, or when the service
next starts. A socket address holds at most 107 bytes of path, and the service
binds the socket by the same absolute path that the prompt's command names, so
a service whose state directory has an absolute path longer than 96 bytes, not
counting a trailing slash, cannot listen: it logs why and runs on without the
socket, as does a service that finds something other than a socket of its own
user at that path. A reminder or notice prints the exact command only with
`--offer-reply-command`, because the agent must be able to run the service's
executable and write the state directory; the command itself works
un-offered. Like `--ignore-text-prefix`, the option applies only to the run
it is given to.

An owner or operator can explicitly publish a new root message through the
configured outbound helper without pretending it is a reply:

```sh
agentctl adv chat publish \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --channel-id spaces/example \
  --request-id 123e4567-e89b-42d3-a456-426614174000 \
  'Please reply to this bridge test.'
```

`publish` accepts `--file PATH` instead of positional text. It requires an
outbound-enabled state and an exact channel from `channel_ids`, validates a
nonempty body of at most 30,000 UTF-8 bytes, and sends `thread_id: null`. The
lowercase RFC 4122 version-4 UUID is caller-owned; an uncertain result may be
retried only with the identical UUID, channel, thread, and body. The command
runs the helper only through the reviewed process supervisor, binds the
returned message resource to the requested channel, and prints the exact v1
success receipt, whose `receipt.message_id` names the posted message. It
creates no event-loop reply route; this is an explicit caller action, by
any proved caller, not automatic subscription behavior. Each
accepted post is recorded in the state
directory's `publishes.json` (#1239): a retry with the same UUID, channel,
thread and text is answered from that record and posts nothing again, and a
new UUID whose text matches a post in the same channel and thread from the
last 30 minutes (exactly, or at 99% word similarity or more) is refused
before the helper runs, naming the earlier post's ET time and id, unless
`--allow-duplicates` is given. A root post and a threaded post never match
each other. With `--file`, the file is removed once the post is accepted and
`removed FILE` is printed (#1240); `--keep-file` keeps it and `--file -`
reads standard input, under the same ownership rules as `chat reply`.

With `--thread-id THREAD` the message is instead a reply in an existing thread
of the same channel, such as a thread the operator started with an earlier
`publish`, so a series of status messages can hang under one root message:

```sh
agentctl adv chat publish \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --channel-id spaces/example \
  --thread-id spaces/example/threads/one \
  --request-id 123e4567-e89b-42d3-a456-426614174001 \
  --file check.md
```

The thread must be named under the channel (`<channel>/threads/<id>`); a thread
of another channel is refused before the helper starts. The helper receives
that `thread_id` exactly as it would for a reply to a request, and the printed
receipt adds `thread_id`. Each provider names a root message's thread its own
way: in Slack, the thread of `C0123456789/messages/1700000000.000100` is
`C0123456789/threads/1700000000.000100`.

Explicitly close reply capture for an old request:

```sh
agentctl chat close \
  --bridge-state /home/me/.local/state/agentctl/project-chat \
  --request 64_LOWERCASE_HEX_CHARACTERS
```

Closure is the provider-neutral terminal route lifecycle; idle/done status and
the first reply do not close a route because a request may send later progress
updates. `adv chat run` also closes reply windows by itself (#2338
chat-bridge-reply-window-retire), so requests retire without a hand close and a
busy bridge never fills up:

- an answered request (at least one reply sent to the chat, every reply sent
  or permanently failed, its prompt delivered and its acknowledgement settled)
  closes 24 hours after its last reply, so a progress reply within that time
  still posts;
- an unanswered request (delivered and acknowledged, no reply sent: none
  captured, or every one permanently failed) closes 48 hours after its
  admission, well past the reply reminders' 24-hour window; a turn's end never
  closes it, and once closed it is never reminded, even when a configured
  window closes it within that day;
- a request whose prompt is pending, being submitted or uncertain, or which has
  a reply not sent yet, never closes by these rules;
- at the 2,048-request limit, answered requests close oldest last reply first,
  whatever their age, then unanswered requests admitted more than 24 hours ago,
  oldest first, then any other unanswered request, oldest first, until the new
  messages fit: an owner message is never held while an unanswered request can
  make room (#2440). An owner's request closed that way while it still awaited
  a reply opens the agent's closure notice with an `[agentctl chat bridge] ERROR:` line
  naming its key, so the agent answers it at once with `agentctl adv chat publish`.

The service sweeps every 10 minutes. The windows are set in the bridge
configuration (`bridge.json`), each in seconds and absent for its default:

```json
"reply_windows": {
  "answered_quiet_seconds": 86400,
  "unanswered_max_age_seconds": 172800,
  "pressure_unanswered_age_seconds": 86400,
  "high_water_percent": 90,
  "low_water_percent": 80
}
```

Before any refusal, once the store is 90% full (`high_water_percent`) the
service queues one `[agentctl chat bridge] WARNING:` notice to its agent naming the fill and how
to free space, at most once an hour, and one all-clear once it falls below 80%
(`low_water_percent`).

An unanswered request is never closed silently. Before closing any, the bridge
lists them in `reply-window-closures.json` (one batch per sweep or per forced
close: request key, reply ID, message number, first line of the message,
sender, whether an owner sent it, admission time), then logs each one, queues
one notice listing them to the bridge's agent (queue ID
`chat-window-closed-<batch>`), and posts one owner-alarm notice listing the
owner's own. Each step is recorded once done, so a restart neither repeats nor
skips one, and the file is removed when every batch is told.

When nothing can close (every request's prompt or reply is still in flight),
admission refuses as before: the provider batch stays
uncommitted, the cursor does not move, and the provider delivers it again after
each reconnect until space frees. `request-capacity.json` records the hold
(`held_since_millis`, `last_refused_at_millis`, `refusals`, `request_count`,
`request_bytes`, `waiting_messages`, `max_requests`, `max_request_bytes`) and is
removed at the next admission. While it exists `adv chat health` is DOWN, the
bridge log has an error line, and the owner alarm posts a
`[agentctl chat bridge] WARNING:` notice in italics once an hour (saved as `capacity` in
`owner-alarm.json`) and one resolved line when it clears; the bridge's agent gets
one `[agentctl chat bridge] ERROR:` line in its pane at once, once per hold (queue ID
`chat-capacity-hold-<held_since_millis>`, #2440); `chat status` shows
it under `request_capacity`, and `adv chat health` is DEGRADED from 90% full.

A closed request remains active until its prompt delivery is confirmed,
its reaction is disabled or confirmed, and every captured reply is sent. It is
also retained while it belongs to the current inclusive replay cursor. Once all
conditions hold and a later cursor is durable, the bridge fsyncs a retirement
journal containing the exact reaction and reply operation/provider receipts,
installs a compact replay and closed-nonce guard, and only then deletes the
active request/reply files. Startup completes an interrupted retirement, as does
the next acknowledgement, reply send, closing of a request's replies, or
recording of a prompt as typed. With outbound replies enabled, so do the next
recovery scan of the pane and the next reload of the reply routes (when the
service starts, at each tick, and after each recovery pass).

The active population remains capped at 2,048 requests. The compact route and
replay ring retains the latest 4,096 retired identities, matching the pane
marker bound, and the parallel retirement audit ring has 4,096 slots of at most
256 KiB each. Older replay safety relies on the subscription contract's
inclusive monotone cursor; a cursor regression or a reused message identity
with different content fails closed. This is bounded local retention, not a
claim of infinite local audit history.

Reply markers count only on rows that can be the agent's own output. A terminal
agent draws each prompt it receives, and the output of each tool call it makes,
as an item of its own, and the rows of those items are skipped, so a reply block
that another agent quotes in a message to this one, or that a tool prints from a
file, is not posted, except in a read of an idle Claude Code pane longer than
its screen, as described below. It is not reported either, unless the first row
of that item is out of view, the item is a Claude Code prompt whose first row is
the first nonblank row of the read, or the read is such a longer read, as
described below. A prompt starts at a row whose text after its indentation is
`❯`, `›`, `↳` or `»`, alone or followed by a space or a no-break space, and its
wrapped rows continue two or more columns further right. Claude Code draws a
prompt and its input box after `❯`; Codex draws a prompt after `›`, a prompt it
holds until a running tool call ends and a hook's notice after `↳`, and its
input box after `»`; Muse draws a prompt after `❯`. Tool output starts at a row
whose text after its indentation begins with `⎿`, or is `└` alone or followed by
a space, and its later rows continue right of that character. Codex draws `└`
alone when the output's first line is empty, and Muse draws its tool output
after `└` too. A code fence in tool output neither opens nor closes a fence.

Each harness starts a message of its own at the left edge with a bullet and a
space, and the rows after it are indented to line up with the text after the
bullet: Claude Code's `⏺` or `●`, Codex's `•`, and Muse's `◆`. A reply marker
right after that bullet counts as a marker alone on its row, so Muse's answer
`◆ <CHAT_REPLY_017>`, then `  PINEAPPLE` and `  </CHAT_REPLY_017>` indented two
columns, is one block whose text is `PINEAPPLE`. Muse also draws each tool call
as such a message, `◆ Ran command · … · ctrl+o`, with its output after `└`, as
Codex draws `• Ran …`.

Inside an open block these characters are reply text, such as a tree drawn with
`└`, except on a row that starts a new item: a row whose text starts with a
prompt character or a bullet (`•`, `⏺`, `●` or `◆`) left of the column where the
block's opening marker starts, or with `⎿` at or left of that column. Claude
Code's compact view draws a tool call as a row at the margin of the message,
with no bullet, and its output after `⎿` at the same column. The block then ends
unfinished and is handled as a partial block, as described below, unless the new
item is a bullet row that holds the block's closing marker. Each request prompt
therefore asks the agent to put the opening line at the beginning of its
response and to make no tool call between the two marker lines. The prompt
writes both marker lines out whole. Its copy on the agent's screen is a prompt
echo, and its marker lines do not count while the echo's first row is read as a
prompt row. That row is not read so once it is out of view, or when it is a `❯`
row at the top of a capture, which is skipped as Claude Code's pinned copy, as
described below. The closing marker line stands alone on a row only in a pane
exactly as wide as that line plus the echo's indent: 19 columns for a
three-digit ID. There, if the echo's first row is not read as a prompt row, the
instruction's text before that line can be reported as an unopened block or a
remnant, and a joined read can post it.

These rules read how a row starts, not who wrote it, so they can fail both ways.
A row of the agent's own text outside a block that starts like a prompt hides
the rows two or more columns right of it, and one that starts like tool output
hides the rows right of its first character, so a block in those rows is not
read. A tool call that the compact view draws as a single row, with no `⎿` row
under it, reads as text, so inside a block it is posted as part of the reply.
An item that starts with none of these characters can show text the agent did
not write: Codex's `Goal active` notice shows the goal the agent was given,
wrapped to the left edge, and a reply block quoted in that goal is read as the
agent's own.

The bridge reads only the rows on the screen of a pane that herdr reports keeps
no scrollback, one whose `scroll.max_offset_from_bottom` is 0, such as a Claude
Code pane, for the reason given in the next paragraph. For any other pane, such
as a Codex pane, it asks herdr for the newest 4,000 lines with each wrapped line
joined into one, as herdr reads the pane for an output event; herdr returns at
most 1,000 lines for either read. If that read returns no text, the bridge asks
for the rows as the terminal draws them instead. It looks the pane up again
before each read, so a pane that starts or stops keeping scrollback between the
lookup and the read, as a program does when it enters or leaves the terminal's
alternate screen, is read the old way once, and for a pane that has just entered
the alternate screen, that one read can be the joined read described below. A
`scroll` value that is not an object of those three counts fails every lookup
that reads that pane, for prompt delivery as well as for reads, rather than let
the bridge guess. A lookup by session reads every pane, so one pane's malformed
value fails every lookup by session. The rows above the first nonblank row that
starts at the left edge continue an item whose first row is out of view, which
can be a prompt or tool output, so an opening marker there opens no block,
although an unavailable ID in it is still reported, and a code fence that opens
there ends at that row. Once a prompt has scrolled off the top of the screen,
Claude Code can draw a copy of it over the screen's top row, at the left edge
and cut to one row, above rows of whatever item the screen starts in. So a `❯`
row at the left edge that is the first nonblank row of a capture is skipped: it
starts no prompt, and it is not the first row at the left edge. A Claude Code
prompt that really starts at the top of a capture is then read as rows above the
first row at the left edge, so a block it quotes is not posted, but it is
reported unless its text is the end of a stored reply. Codex draws no such copy,
so a Codex prompt row at the top of a capture starts a prompt, as it does
anywhere else. A block is therefore posted only by a capture that shows both the
first row of the message that holds it and the whole block. A block that starts
its message needs only the whole block in view; a block after other text in its
message also needs the message's first row, which leaves the screen sooner. So
from a Claude Code pane a block is not posted if it is taller than the screen,
or if its closing marker is more than a screen below the first row of its
message, as in a long message that ends with the block; a recovery scan that
sees its closing marker reports it instead, as described below. A capture that
sees only part of a block handles that part as a partial block, as described
below, except in the longer reads described next.

A Claude Code pane keeps no scrollback, yet a read of more lines than its screen
has rows can return more. Herdr 0.8.0 builds such a read of an agent that is
idle and takes mouse wheel input: it scrolls the agent's view up with wheel
events, joins the screens it sees where they overlap, and scrolls the view back
down. That can take up to 20 seconds, and anyone watching the pane sees the view
move. The join keeps each row that differs from the row at the same position on
the screen before, so each time the copy of a prompt that Claude Code draws over
the top row changes, the copy lands between rows of the conversation. That is
why the bridge reads only the screen of a pane that keeps no scrollback. Herdr's
output subscriptions never scroll the view, so an output event never carries
such a read, but the bridge's own reads of a pane still get one when herdr does
not report whether the pane keeps scrollback, and can get one once when the pane
enters the alternate screen between the bridge's lookup and its read. The extra
rows come before the screen's rows, so in every such read they decide how the
screen's top rows are read, and the screen's own pinned row is no longer the
first row of the capture: it starts a prompt, which hides the agent's rows under
it. These reads can mislead the rules above both ways. Rows of a prompt whose
first row is out of view can follow a row of the agent's message, so a block
quoted in that prompt is posted as the agent's reply. The agent's own rows can
follow a pinned prompt row, a stale prompt row, or a tool output row. Where they
are indented far enough to read as that item's rows, two or more columns right
of the prompt character or right of the `⎿` or `└`, a block in them is skipped,
neither posted nor reported, and a block of the agent's that such a row lands
inside is reported as having no closing marker, although the agent wrote one. A
later read that shows only the screen reads the block by the rules above, if it
is still in view: it is posted if that read also shows the first row of its
message, and otherwise reported, unless it was already reported.

Reading only the screen has a cost. For a Claude Code pane, the bridge's reads
when it starts, at each reconciliation, when the pane settles idle or done, and
after an output event names an unknown reply ID see only the screen. An output
event carries herdr's read of the pane taken when the matched line appears,
which for such a pane is its screen, so a block that fits on the screen is
normally caught when its closing marker appears. If that event is missed, for
example while the bridge waits to subscribe again after losing its connection to
herdr, or while it restarts, and the block leaves the screen before the bridge's
next read, the block is neither posted nor reported. A joined read could have
recovered it. Before herdr 0.8.0 added those reads, a read of such a pane
returned only its screen, so the bridge lost such a block then too. The bridge
accepts that loss rather than scan rows joined from different times, which can
post a block the agent did not write. While the bridge counts the agent as
working, as described below, it also reads the pane every 2 seconds, so then a
block is lost this way only if it appears and leaves the screen between two of
those reads, while those reads fail, or while the bridge restarts. Two of those
reads can be further apart than 2 seconds, because none is made while the
bridge types a prompt, which can take up to about 2 minutes for each prompt
whose paste is slow to show. A block that the screen cannot show whole
together with the first row of its message, as described above, can be lost even
when no event is missed: only recovery scans report a partial block, and during
a busy turn a recovery scan normally comes only when the pane settles, so if the
agent writes more than a screen after such a block before then, the block is
neither posted nor reported.

Each request's prompt gives one reply ID, a short number, for every reply to
that request: `001`, `002`, and so on, counting across all requests and past
`999` with more digits. The prompt asks the agent to use the same two marker
lines, and so the same ID, for every reply, and invites several: progress
updates during long work, and separate replies for separate topics, so that a
message asking about three things gets three replies rather than one combined
answer. The bridge assigns a number when it first writes a prompt that shows it, and never assigns it again: the next number is kept in
`reply-aliases.json` in the state directory and saved before the prompt is
written, so a restart, a crash, or a rollback to an earlier release and back
does not reuse one. A number that the agent writes in a marker line before the
bridge assigns it, such as a guessed or example ID, is reported like any other
unavailable ID and skipped when assignment reaches it; up to 1,024 such numbers
are kept, the lowest ones. The number of a closed request stays recognized as
long as that request's long ID does, so a late block under it is ignored rather
than reported. An earlier release reports a short ID as belonging to no request.

Every bridge that types into a pane reads every reply block in it, so when two
bridges share one pane, say one per chat provider, each would read the other's
short IDs as naming no request of its own and report them to the agent, after
replies that its own bridge posted correctly. Give each such bridge a range of
its own in its configuration, with no two ranges overlapping:

```json
"reply_alias_range": { "first": 5001, "last": 9999 }
```

`first` is at least 1 and `last` is at least `first`. The bridge assigns only
numbers in its range, starting at `first` if its counter has not reached it, and
once it has assigned `last`, its prompts give long reply IDs. A marker under a
number outside the range is another bridge's: the bridge does not post, report,
or skip it, on the screen or in the transcript. In the transcript it continues
no run here either, however far a run's ceiling reaches, and the capture-miss
watch says nothing about it (#3093 foreign-marker-miss). A number it assigned
before the range was set or changed still names its request. Absent, every
number is one the bridge could assign, as before, but the watch still speaks
only for a retained request. Long reply IDs carry no bridge, so a long ID under
another bridge's nonce is still reported from the screen; the watch leaves it
alone, because no retained request owns it. For a state directory that already
exists, add the key to its `bridge.json` while no service runs on it.

Just before it writes a prompt that gives a request its number, the bridge reads
the agent's pane, as described above, and skips every number that the read shows
written as a short reply ID anywhere: in a block, in running text, or in a
prompt or tool output the agent received. These count toward the 1,024 skipped
numbers kept for later requests, and the request whose prompt follows the read
gets none of them, however many the read shows. So a block already in the pane
when a request gets its number is never posted as that request's reply; where a
capture reads it, it is reported as naming no open request. If the pane cannot
be read, the prompt is not written and the request waits for the bridge's next
attempt. A block that the read does not show can still be posted to a request
that gets its number afterwards, if a later capture sees it: one that comes back
into view, as when someone scrolls a Claude Code pane's view up, and one in an
output event that herdr read before the block left the view but the bridge
handles only after the prompt. Once a request's prompt has reached the agent, a
block under its number is posted to it, even if the agent meant it for another
request, as a block under a long ID is.

A request gets its number when its prompt is written, but the prompt can then
wait in the agent's queue, for example while the agent is busy, and the agent
cannot know the number before the prompt is typed. A block under that number
before then was written for another request, by an agent that guessed the next
number or copied an example. While the queue holds the prompt in its inbox, or
does not hold it at all, the bridge posts no block it reads under that number
and remembers the text of each complete one in `reply-aliases.json`, so no block
with that text is posted to the request after its prompt is typed either. That
text is compared as a stored reply's is, as described below, so a paragraph the
terminal re-wraps or a border it redraws still matches, but a table redrawn in
one of the ways listed there can read as new text. A block with new text under
the number is posted then. Up to 256 remembered blocks are kept, the newest.
Each delivery, of a request's prompt or of a routing-error prompt, can type
every prompt waiting in the queue, so before it types any, if a request whose
prompt has not been typed has a number, the bridge reads the pane and remembers
in the same way the blocks the read shows under such numbers. While
`reply-aliases.json` cannot be read, it reads the pane too if any request's
prompt has not been typed, but then remembers nothing, as described below. If
the pane cannot be read then, or a block it shows cannot be written to
`reply-aliases.json`, the bridge types nothing and tries again later.
When a recovery scan reads a block that is not posted for this reason, the agent
gets a routing-error prompt that says the block was not sent, why, and that no
block with its text will be sent to that request, and lists the open requests.
It names the request the block was probably meant for in the same case as for a
block under an unavailable ID, described below. While a request's queue entry
cannot be read, a block under its number is held: it is not posted, remembered,
or reported, and a later capture decides.

These rules see only the bridge's own queue, and they have gaps. A prompt typed
into a Claude Code session that is still working waits in that program's own
queue, which the bridge cannot see, so a block under its number written then is
posted. A block that first appears after the read before typing is posted unless
a capture reads it before the prompt is typed, and a nonzero `--ready-timeout`
widens that window, because the drain then waits for the agent before it types.
A block written while the prompt waits that no capture reads, and that is out of
view at the read before typing, is posted if a later capture sees it: one that
comes back into view, as when someone scrolls a Claude Code pane's view up, and
one in an output event that herdr read before the block left the view but the
bridge handles only after the prompt is typed. A remembered table that the
terminal redraws after the prompt is typed, in one of the ways listed below, can
read as new text and is then posted. Each rendering of a table whose cells wrap
differently is also reported as a block of its own, so it can bring the agent
one more routing-error prompt. Other commands that type queued prompts do so
without that read: `agentctl send`, `agentctl drain`, and `agentctl goal` given
a goal, and the same three commands of the older `herdr-agent`. A request whose
queue entry shows that typing its prompt started counts as reached, even if the
typing then failed. While a request's queue entry cannot be read, the read
before typing does not remember blocks under its number, so if its prompt was in
fact waiting and is typed, a block under its number that is still in view once
the entry can be read again is posted. A remembered block is forgotten once 256
newer ones are remembered. While `reply-aliases.json` cannot be read, nothing is
remembered, so once the file is repaired, a block still in view under the number
of a request whose prompt was typed in that time is posted to it. Only a
recovery scan reports such a block: one that the read before typing or the
capture after an output event remembers is reported only if a recovery scan
reads it too.

A request prompted before short reply IDs, and every request prompted while
`reply-aliases.json` cannot be read, gets a long reply ID instead: the request's
nonce, an underscore, and a number from 1 to 999999 with no leading zero, which
the agent increments for each reply. Long IDs stay accepted for every request.
While the file cannot be read, the service logs that it is unusable, `adv chat tick`
reports that among its notes, and `chat status` shows it in
`reply_alias_problem`, which is otherwise null; blocks under short IDs are
reported as naming no open chat request, and the file is left as it is for an
operator to repair. Deleting it starts the numbering again at `001`, as a new
state directory for the same pane does, and replacing it with an older copy
starts it again at that copy's next number. The read before each prompt still
skips the numbers the pane shows, but a block under an old number that is out of
view then can reach the new request.

Herdr reports an output pattern only when it starts to match, and a request
keeps its short ID for every reply, so while the closing line of one reply is in
view, the closing line of the next raises no event. While a closing line under
an open request's short ID is in view, the service therefore reads the pane
itself every 2 seconds, until no such line is left. In view means in the
bridge's read, which is herdr's window for output events too: the screen of a
Claude Code pane, and the newest 1,000 lines of a Codex pane. Each of these
reads takes the lock that prompt delivery takes, looks the pane up in herdr, and
reads it, up to 1,000 lines of a Codex pane, but saves no snapshot. A capture of
the read follows for each open request whose closing line it shows, as for an
output event, and reads that request's queue entry too when the bridge has not
seen its prompt typed and either the request has a number or
`reply-aliases.json` cannot be read. A closing line inside a prompt or tool
output the agent received keeps them going too, although it is never posted. A
read that fails is logged once and retried every 2 seconds, and its first
success after that is logged as well.

These reads slow to once every 10 seconds, made at the scan of the request
records that wakes the service every 10 seconds anyway, while nothing can add a
reply soon: the service does not count the agent as working, as described
below, every open request has stored at least one reply, and the output
subscription works. A reply is written by a turn, and herdr reports the agent's
change of status to `working` with an event, after which the reads come every 2
seconds again; a prompt the service types counts as the start of a turn too.
The slower reads are a backstop for a turn that herdr's status rules report as
idle, which can happen in a Claude Code pane, and that the service did not
start, such as one the owner typed into the pane: a reply such a turn writes
under a short ID whose closing line is already in view is stored within about
10 seconds rather than 2, and is lost, neither posted nor reported, if it
leaves the screen of a pane whose reads see only the screen before then. While
some open request has stored no reply yet, the reads stay at every 2 seconds,
because the closing line of another request's reply can keep the pattern of
its ID matched too.

A turn can also write a reply block and then push it off the screen with more
output before it ends. If another line keeps the pattern matched without
starting the reads above, such as a closing line under a long reply ID inside a
prompt the agent received, the block's closing line raises no event, and the
read when the pane settles comes too late. So while outbound replies are on and
some request is open, the service also reads the pane in the same way every 2
seconds for as long as it counts the agent as working. A request stays open
until its reply window closes, so in practice these reads run whenever the
agent works, and
each costs what the reads above cost. The service counts the agent as working
while any of these holds:

- herdr reports its status as `working`;
- the last of the service's own reads of the pane that could tell showed a
  running turn, or the rows of an output event since that read showed one;
- the service has asked for a request prompt or a routing-error prompt to be
  typed, even if the typing failed, and none of its own reads that could tell
  has shown since that no turn runs.

The service's own reads are the ones this guide describes, other than those it
makes to type a prompt. The rows of an output event can show a running turn but
cannot end one, because herdr may have read them before a prompt that the
service typed while the event waited to be handled. Herdr's status alone is not
enough, because herdr's status rules can report a Claude Code pane that is
running a turn as idle. The service looks herdr's status up at each
reconciliation, after each wait for an output event, and at each scan of the
request records that finds prompts waiting to be typed, as described under
Prompt delivery below. Such a wait ends when
herdr reports a matched line or a change of the agent's status to `working`,
`idle`, or `done`, when a read, a reconciliation, a scan of the request
records, or the retry of a failed lookup is due, or when a provider notice or
a signal arrives. While no output
subscription works, the herdr status by which the service counts the agent as
working comes only from the lookups at each reconciliation and at such scans;
the lookups that it makes to subscribe, to read the pane, or to type a prompt do
not change that
status. No event depends on a lookup after a wait that ended with no event, so
if that lookup fails, the service ends its next wait within 2 seconds to try
the lookup again, and does the same after each further failure, until a lookup
after a wait succeeds. If the subscription ends first, because that wait fails
or the reply routes change, the lookup after the first wait on the next
subscription is the retry. Until a lookup after a wait succeeds, the service
counts the agent as working by herdr's status only if the last lookup that
succeeded, at a reconciliation, at a scan, or after a wait, reported `working`. The service
logs the first failure and that success. A failed lookup after an event, or at
a reconciliation, stops `run`. The first wait on a new output subscription ends
at once, so that its lookup shows an agent that was already working when the
service subscribed, which herdr raises no event for.

A screen shows a running turn when one of its bottom 16 rows, counted up from
the last row with text, holds `esc to interrupt`, as Claude Code's status row
and Codex's progress row do during a turn, or one of the hints both show while
a message waits in their queue. Only the text is matched, so a message of the
agent's that quotes one of them in those rows counts too, and keeps the reads
going until later output moves it out of those rows. For a while after a paste,
Claude Code shows `paste again to expand` in place of that status row, whether
or not a turn runs, so a screen whose last row with text holds that hint, and
whose bottom rows hold neither marker, cannot tell. Any other screen shows no
running turn, even if a turn has just started and its status row is not drawn
yet; the reads then go on only if herdr reports the agent as working.

Two more reads are made at once in the same way, whether or not a request is
open, unless a failed read is waiting for its retry. One comes before each pass
that handles queued requests, whether new ones from the chat, ones an earlier
pass left for later, or ones a scan of the request records found waiting to be
typed, and before the rescan the service makes when new requests
arrive faster than it can queue them: typing their prompts, and the turn that
starts, can push a block of the turn before off the screen before herdr reports
that turn's end. The other comes when herdr reports that the pane settled idle
or done but the pane has already left that status, as when a prompt typed
meanwhile has started another turn.

Replies are recognized by their text, not by the number in their reply ID. When
a block appears under any reply ID of an open request, the bridge compares its
text with the replies it has already stored for that request. The comparison
ignores whitespace and the box-drawing characters, U+2500 to U+257F, that a
terminal draws for table borders, so a paragraph the terminal re-wraps or a
border it redraws at another width still matches. Every other character counts,
including the block elements of a progress bar. A block whose text matches a
stored reply is not posted again; any other block is stored as the request's
next reply and posted. So an answer the agent sends twice to one request, under
one ID or under two, is posted once, and two identical short replies to one
request, such as two `ok` progress notes, are posted as one. The same text sent
to two requests is posted to each.

The comparison is by stored body, sent and pending alike, so a transcript
rewrite cannot resurrect a reply: a stored reply re-emitted joined with its
neighbours, split at a paragraph boundary however short the piece, split
inside a paragraph, with a paragraph skipped, or with its final paragraph
cut short is recognised as the stored reply and not stored again. A stored
reply's screen-table warning, capture-miss warning and part lines are set
aside in the comparison, whichever side carries them. Two forms are not
recognised: a partial piece under 24 rendered characters, and a re-emission
whose paragraphs are reordered. Either can be stored once more after a
restart; the duplicate-suppression hold below then bounds its sends to two
per thread in ten minutes, and the post-rate breaker paces the rest. The
hold itself counts whole stored bodies, so one reply sent again as separate
split pieces, or with its paragraphs reordered, is distinct bodies to it;
capture dedup is what keeps such re-emissions from being stored at all.

A table cell that wraps onto several lines at one width and fits on one line at
another changes the order of the characters, so tables are also compared column
by column. A row line starts, ends, and divides its cells with `│`; a table
drawn with other characters, such as `|` or `┃`, is always read in row order.
Adjacent row lines are read column by column, as one row, only when a
word-wrapping renderer could have drawn them from one row: every line has the
same cell widths and a space at each side of each cell; each column's text sits
at the top of the lines or is centred in them, with the odd line below; the
text of at least one column fills the lines; and each line break was needed
because the next word would not have fit. A renderer that keeps the space of a
line break, such as Claude Code's, starts the line after an exactly full one
with that space, or puts the space on a line of its own when the next word
fills a whole line, and the space counts toward its line. Widths are counted in
terminal columns, as a renderer pads cells: an emoji or a CJK character takes
two columns, and a nonspacing mark such as a combining accent none. That match
counts only when the stored reply's tables have other cell widths, since at the
same widths a renderer wraps the same text the same way. The block is then
skipped and logged, as described below. It is logged because one case reads the
same without being a redraw: a table with no rule between its rows, drawn at
other widths, whose rows all pass those tests and whose text differs from a
stored reply only in how it divides into rows or where a space falls inside a
cell.

A table redrawn at another width can still be posted again. Adjacent row lines
with the same number of cells are read as one group, which ends at any other
line, such as a rule. A group that fails the tests above is read in row order,
so a redraw that wraps it differently reads as new text. That can happen in
four cases; a renderer that lays out tables unlike Claude Code, such as by
centring text with the odd line above or drawing cells without a space at each
side, can cause others:

- a table with no rule between its rows, where one group holds several rows.
  Claude Code draws a rule between every two rows, so this needs another
  renderer;
- a cell holding a character that the agent's renderer measures at another
  width than the bridge does, such as some emoji sequences and most spacing
  vowel signs of Indic scripts;
- a cell holding a run of two or more spaces, or words joined by a no-break
  space or a tab. A renderer can leave the extra spaces at the end of a line,
  where they look like padding, and need not break a line at a no-break space
  or a tab, so the bridge cannot tell that a break was needed;
- a redraw that switches between a grid and one `Header: value` line per cell,
  which a renderer can draw when a cell would need too many lines or the grid
  would not fit the terminal.

A block over 28,000 UTF-8 bytes is stored in parts, as `chat reply` stores a
long text (#2439), never refused. A block that cannot be posted is skipped, and
the other blocks are still captured. That covers a block that is empty or holds
terminal control characters, a block beyond the request's reply limits, and a
block that matches a stored reply only column by column. `adv chat run` logs such a block as
`TIME agentctl: chat reply capture: reply block ID (text HASH) was not sent: REASON`,
where TIME is the UTC time that begins every `adv chat run` log line and HASH is the
first 12 hex digits of the SHA-256 of the block's text without whitespace or
box-drawing characters. A process writes each distinct line once while it
remembers it; it remembers the latest 4,096 distinct lines, and writes a
forgotten one again. One capture pass logs at most 128 such lines, so on a
screen with more refused blocks than that, the rest are not logged while they
stay visible. The agent is not told. Nothing the agent prints stops the bridge:
a snapshot larger than 2 MiB is read from its newest complete lines, with one
log line, and a snapshot with more than 4,096 reply blocks is read from its
newest 4,096, with one log line from a recovery scan. Only state, file system,
and provider faults are errors.

A reply marker in the pane whose ID is not available, such as a typo or a stale
block left in scrollback by another bridge state, produces one routing-error
prompt to the agent. An ID is unavailable when its number is malformed or it
names no request the bridge knows, unless it is a short ID outside the bridge's
`reply_alias_range`. A well-formed ID of a closed request is
ignored. The prompt is never posted to chat. It says that the block marked with
the unavailable ID was not sent, and then lists the open requests, each by the
ID of its next reply, as they stood when the prompt was written. First come
those with no reply yet, most recent first, each with the time since the bridge
admitted it, such as `10m ago`, because a mistyped ID was most likely meant for
one of those. Then come those that already have a reply. The first list names up
to 32 requests and the second up to 10, and each counts the rest, as in
`... (+37 more)`. When every listed request has a reply, or none is listed, the
prompt says so. It ends by asking the agent to send the block again with the ID
of the request it answers. An open request is listed once delivery of its prompt
to the agent is confirmed or uncertain, and before that while the agent's queue
holds the prompt, as it does when a submission failed after queuing it and waits
for a retry, since that prompt reaches the agent through the same queue as the
routing-error prompt. A request whose prompt has not reached the queue, because
the bridge has not yet submitted it or its submission was cancelled or failed
before queuing, is not listed. Only a prompt that reports an unavailable ID
looks for request prompts in the queue. A request whose record there cannot be
read is listed too, since its prompt may have reached the agent, and the
routing-error prompt is sent all the same.

The prompt says that the block was probably meant for a request when that
request is the only listed one with no reply yet that the agent may have seen
when it wrote the block, and its prompt is known to have left the queue's inbox,
where a prompt waits until the queue types it into the pane: its delivery is
confirmed or uncertain, or the queue reports it past the inbox. A request whose
prompt still waits in the inbox is listed but does not count, since the agent
had not seen it when it wrote the block. A request whose queue record cannot be
read counts, since the agent may have seen it, but is never named, so while one
with no reply yet is listed, no request is named. The bridge cannot tell when
the block was written, so a request whose prompt left the inbox after the agent
wrote the block, but before the bridge reported it, can still be named. The
exception is a request whose prompt reaches the agent when the bridge delivers
an earlier routing-error prompt still waiting in the queue, which it does before
writing a new one: the open requests are taken before that delivery, so such a
request is listed but not named. When the prompt names a request, it also asks
the agent not to send a block it did not write, such as one quoted in a message
it received, since the agent could otherwise send such a block under that
request's ID.

A recovery scan also reports a partial block of an open request: an opening
marker with no closing one after it, or an unopened block, which ends in a
closing marker in a message that shows no opening one before it or whose first
row is out of view. It does not report a part that holds no text or is the start
or the end of a reply already stored for that request, read in row order or
column by column. A part cut inside a table row that wrapped at another width
than the stored reply's is still reported, once. Nor does it report any partial
block under a reply ID whose reply is already stored, whatever its visible text:
under a short ID such as `001`, which names the request, once the request has any
stored reply; under a long `<nonce>_<ordinal>` ID, which names one reply, once
that reply is stored. A reply taken from the transcript or sent with `chat reply`
is stored in its own formatting, which the pane draws differently, so its cut-off
rendering matched no stored text and was reported as not sent, and the agent sent
it again. In exchange, a second block under a short ID whose request already has
a reply is not reported when it is cut off; send it with `chat reply` to be sure.
A notice still waiting in the agent's queue is taken back out, untyped, once every
partial block it reports is under such an ID. The prompt says what the
capture was missing: the start of the message that holds the block or an opening
line for the block, or the block's closing line. A block that a prompt or a tool
call interrupts reads as both: the rows before the new item as a block with no
closing line, and the rows after it, up to the closing line, as an unopened
block. The prompt then asks the agent to send the block again, starting a
message with its opening line and writing the whole block in that message, with
no tool call inside it, and not to send a block it did not write, such as one
quoted in a message it received. A block another agent quoted in a message whose
first row is out of view, including a Claude Code prompt under the copy of its
first row, or in a Claude Code prompt whose first row is the first nonblank row
of the read, and a block a tool printed in output whose first row is out of
view, are reported too, as described above. So, in a read of an idle Claude Code
pane longer than its screen, are a quoted block and the agent's own block with a
copied prompt row or a tool-output row inside it, which reads as a block with no
closing line. When a closing line was missing, it first says that a block still
being written goes out once it is complete, if the screen then shows the first
row of its message and its closing line, since the agent may not have finished
the block when the pane was read. A complete block under that ID is still posted
if its text is new. One prompt can report both unavailable IDs and partial
blocks.

A partial block is identified by its ID, by which end of it was missing, and by
a digest of 64 characters of it, not counting whitespace or box-drawing
characters: the last 64 of an unopened block, and the first 64 of a block with
no closing line. A block with fewer than 64 such characters is identified by all
of them. Those characters stay the same while the block scrolls, so a block
leaving the top of the screen is not reported again while at least 64 characters
of it are in view, and what is left of it after that is not reported if an
unopened block under its ID was already reported. The rows of an unopened block
begin no higher than the last row above its closing line that starts at the left
edge with a bullet (`•`, `⏺`, `●` or `◆`) and a space, as the first row of a message
does, so while that row is in view, rows of an earlier item are not counted,
even once the prompt or tool output row that started that item has left the
screen or reads as Claude Code's copy of a prompt. Two different blocks under
one ID are each reported. A partial block that only scrolls up the screen is
therefore reported once. It can be reported again when a later recovery scan
shows it differently, such as a block with no closing line and fewer than 64
such characters that has grown; a block reported with no closing line while it
was still being written, which is reported as an unopened block once a recovery
scan sees it complete but not the first row of its message; and a block first
reported when fewer than 64 such characters of it were in view, at the top of
the capture, once a recovery scan shows the first row of its message or 64 such
characters of it, as it can when rows move back down the screen.

A recovery scan also reports a reply block of an open request whose opening or
closing tag shared its row with other text where it does not stand as a marker
(see above), so it neither opens nor closes a block, and the reply it was meant
to mark is not sent. Two shapes are reported. In the first, while no block is
open, an opening tag follows prose in its row, such as
`So <CHAT_REPLY_001>Done.`, and a closing tag of the same ID follows it, on that
row or a later one, alone on its row or not, as in
`Then <CHAT_REPLY_001>Done.</CHAT_REPLY_001>`. In the second, a block that an
opening marker line began holds a closing tag of its ID in a row with other
text where it cannot close the block, such as a row of a tool call's command,
and ends with no closing marker line. A
single tag in a row with other text is not reported, since that is how prose or
a tool call quotes a tag. An opening tag is read for its closing tag until a
prompt row, a tool output row, a bullet row that starts left of the text of the
tag's row or at the left edge, as a new message does, unless that row is a
closing marker line of its ID, another marker line, or a newer opening tag in a
row with other text. One with no closing tag in view by then is not reported, so
a block still being written is reported once its closing tag is in view. A
closing tag in a block that closes is text of the reply. Nor is a tag reported
inside a fenced code block, prompt echo, or tool output, above the first row at
the left edge of the capture, where it can belong to a prompt echo such as the
request prompt's own instruction, or when its text is part of a reply already
stored for that request; the start of a stored reply is not enough, since the
block's text after the start can differ. Nor is a block reported whose tags are
in a tool call's command. A row starts what may be a call when its text, after
any bullet, is a tool name that starts with a capital letter, or an MCP tool's
name followed by `(MCP)`, and then its arguments in parentheses with nothing
after the parenthesis that closes them, such as `Bash(...)`, or when, after a
bullet, it starts with `Ran`, `Running`, `Called` or `Calling` and a space, as
Codex draws a call. A row whose parentheses close before other text, such as
`TODO(owner): ...` or `Fixed in parse_marker(): ...`, is text. The command goes
on in the rows right of that row's bullet, or of its text when it has none,
counting the parentheses each row opens and closes, and is complete when the
last of them ends with the parenthesis that closes its arguments. A parenthesis
of a further row that would close the arguments before other text in its row,
such as `1)` in a heredoc, is text of the command, and so is one at the end of a
row that another row of the command follows, such as a `case` pattern `a)`. A
further row that is a whole call by itself, such as `Read(src/lib.rs)`, closes
the parentheses it opens; when that call's own output row follows it, at or
right of its column, only that row was a command, and the tags in the rows above
it are read like any others. A later call that is not a whole call by itself,
such as `Bash(printf '%s' ')')` or a call with a heredoc, is counted with the
rows above it. Codex draws each further row of its command after `│`, and its
command is complete on any row. Text can start the same way, such as
`• Ran the checks:`, so those rows count as a command only once the call's
output row, after `⎿` or `└`, follows the complete command at or right of that
column. A further row of a call drawn with parentheses that starts right of the
first row's text, where Claude Code draws a command's further rows, is part of
the command whatever it starts with, such as a heredoc row `• item`, `❯ next` or
`└ lib.rs`, and an output row there confirms no later call. Any other prompt
row or bullet row, an output row left of that column or after an incomplete
command, any other row at or left of that column, or a further row of a Codex
command that does not start with `│` shows they were text, and their tags are
read like any others. A block whose misplaced tag a command holds is
read as it is when no such tag is read, so a closing marker line in a command,
after an opening tag in a row with other text above the command, is reported as
a block whose opening line the screen did not show. Nor is a tag of a closed
request, of no request, or of a request whose blocks the bridge holds because
its prompt may not have reached the agent; unlike a marker of such a request
alone on its row, it is not a routing error. For this reading only, an opening
tag of an open request in a row that starts at the left edge with a bullet, as
the first row of a message does, ends a code fence that an earlier message left
open, as an opening marker line after a bullet ends it for every purpose.
Reading these tags never changes which blocks are sent.

The prompt names the ID, says that a tag shared its line with other text so the
block was not sent, that each opening and closing tag must be alone on its own
line, and that a tag mentioned in other text should leave out its angle
brackets, and then asks for the block again, as it does for a partial block. It
names each such ID once, and speaks of blocks when it reports more than one such
block, even under one ID. A block reported for such a tag is not also reported
as an unopened block or as a block with no closing line, so when the prompt also
names its ID for one of those, that is another block under it. The entry such a
block would have had as one of those is kept as reported once the block is
reported, though the prompt does not name it, so the block is not reported again
once its misplaced opening tag scrolls out of view and its closing marker line
reads as the end of an unopened block, including when the pane has wrapped the
block at another width since. A block that has not been reported keeps no such
entry, and nor does a block whose rows, read without its misplaced tag, are the
start of a reply already stored, so a later block that starts the same way is
still reported. Such an entry is kept only while the history has room for it
beside the entries a prompt names or is about to name, so it does not stop a
prompt the history has room for; it does count toward the history's limit below.
It is recorded with the prompt that reports its block, before that prompt is
sent. The prompt always says that a block still being written goes out once it
is complete, since such a block can quote its own closing tag before its closing
marker line is written. Such a block is identified by its ID and by its opening
tag or marker, all the characters after it up to its closing tag, not counting
whitespace or box-drawing characters, and that tag, whichever of its tags shared
a row with other text. So such a block is reported once while it scrolls or
wraps at another width, including when a pane moves one of its tags onto a row
of its own or off one, a later reply with different text is reported again, and
an exact repeat of a reply already reported is not. Some mistakes are not
caught: an opening tag in a row with other text whose closing tag never comes
into view; tags in two messages, or with a prompt, tool call, or tool output
between them; a tag split across two rows; both tags inside a tool call's
command, or inside text that starts the way a call does when a tool output row
follows it as one follows a call, such as a remark in parentheses after a
capitalized word that closes at the end of its row, or a remark whose
parenthesis a later call closes, such as `Bash(printf '%s' ')')` or a call with
a heredoc; and a block whose marker lines are each alone on their rows, but
which an earlier message's open code fence still covers, as it does when the
block does not start its message. Some text that was not meant as a reply is
reported: a remark that names both tags of an open request with their angle
brackets, such as
``<CHAT_REPLY_001> and </CHAT_REPLY_001> each went on their own line``, once for
each distinct text; a tool call's command that holds both tags of an open
request while its output row is not yet drawn, such as a command Codex is still
running, or that is not read as a command: one whose parentheses do not balance,
such as one that quotes a `(` it does not close, or that balance only with rows
indented further than a row of it that starts with a prompt or output character,
since such rows are read as that prompt's or output's, one whose first row shows
other text after the parenthesis that closes its arguments, such as a note
Claude Code can draw there, or does not show that parenthesis, and one that
Codex wraps without `│`, once for each distinct text; a call whose row and
output row are both right of the text of a remark above it that starts the way a
call does, which Claude Code does not draw, once for each distinct text; a block
still being written that quotes its own closing tag in a row with other text,
while its closing marker line is not yet in view; and a quoted message whose
bullet is at the left edge of a code fence, which reads as a new message. A
block that is a partial block when its misplaced tag is not read takes that
partial block's place among the 4,096 blocks and partial blocks a capture reads.
Up to 4,096 other such blocks are read apart from those, so a screen full of
them cannot hide a block; a capture with more is read from its newest 4,096,
with one log line from a recovery scan.

Reported entries are kept in `fence-feedback.json` in the bridge state
directory, so each unavailable ID and each partial block entry is reported at
most once per state directory, including after a restart. An unavailable ID is
kept as the ID itself. A partial block is kept as `ID KIND HASH`: KIND is
`unopened` for an unopened block, `remnant` for fewer than 64 characters of one
at the top of the capture, `unclosed` for a block with no closing line, and
`inline` for a block whose opening or closing tag shared its row with other
text, and HASH is the first 12 hex digits of the SHA-256 of the characters its
digest covers. A history written by an earlier release keeps the bare ID of a
partial block, and that ID still covers every partial block under it. A new
state directory starts with no reported entries. A marker that stays visible
after its report is left out of later prompts, and a later block that reuses a
reported unavailable ID is not reported again. A block under an ID that belongs
to no open request is never posted. Once its ID is reported, its only trace is a
log line, and only recovery scans write that line. Recovery scans run when
`adv chat run` starts, at each `adv chat tick`, at each reconciliation while the agent
pane is idle or done, when the pane settles idle or done, and after output names
a reply ID that belongs to no request the bridge knows. Each recovery scan that
sees markers or partial blocks already reported logs one
`already reported, so not repeated` line that names up to 8 of them and counts
the rest, up to 128 per scan. Other captures do not write that line, so a reused
ID that leaves the screen before the next recovery scan leaves no trace. Already
reported entries are set aside before the bound on new ones, so a screen full of
old markers cannot hide a new one. While a routing-error prompt is still queued,
newer entries wait for it instead of producing a second prompt. The exact
pending prompt is saved before submission, so recovery settles its original
queue ID even if a crash hides the submission result or newer unavailable
markers appear. A prompt whose queue outcome is uncertain counts as reported: it
is not submitted again, even if it never reached the agent. The history retains
up to 4,096 distinct reported or pending entries; an entry the file holds more
than once is read as one, so its repeats take no room. At that limit, new
diagnostics stay held; reported entries are never evicted or submitted again.
Deleting `fence-feedback.json` clears the history, so the entries it held can be
reported once more. If the file cannot be read or is outside its bounds, the
error names it and diagnostics stay held until it is repaired or deleted.

A per-thread post-rate breaker bounds any remaining reply loop. One provider
thread may reserve 8 distinct reply operations within 60 seconds. That leaves
room for several requests in one thread, each with progress updates and a
multi-message answer. Request prompts do not state this budget, because short
progress updates are welcome.
The next reply to that thread is paced, never held (#2420, owner decision:
warning at most, never delay): it waits only until the oldest reservation in
the thread's window leaves it, then goes, in order, under its original operation
ID, and so does the rest, as slots free. Replies to other threads are
unaffected. While a reply waits, every attempt fails with a `chat reply paced`
error that names the thread and when the next slot frees, in milliseconds
after the Unix epoch; `adv chat run` logs it and retries at that time, and
`adv chat tick` reports it and exits with status 75. A loop therefore keeps posting
at most 8 replies a minute to one thread. One that sends more than 60 replies
to a thread within 10 minutes is a runaway: the service logs `REPLY RUNAWAY`,
tells the owner once, and keeps pacing it; nothing is stopped. `chat status`
reports the breaker under `reply_breaker`: its limits (`max_replies_per_thread`,
`window_seconds`, `runaway_replies`, `runaway_window_seconds`), each thread at
its limit now in `held_threads` with `held_until_millis` (its next free slot),
`held_for_seconds` and `recent_or_unresolved_reservations`, each reply waiting
for a slot in `paced_waiting` with `waiting_seconds`, `last_paced_seconds` and
`max_paced_seconds` (how long paced replies waited), each live runaway mark in
`runaways`, and an `error` that is null unless the record is unusable.
`adv chat health` is DEGRADED while a reply has been paced for more than 30
seconds, or while a runaway mark is live.

Duplicate suppression is the one hold, distinct from pacing: the third send
of one reply body to one thread within 10 minutes is held, not sent, until
the oldest identical send leaves that window, and the owner is told once per
(thread, body). Two identical sends may be honest repeats; a third is a
loop's signature. A different reply to the same thread is never held by it,
and the held reply goes again once the window passes. Attempts fail with a
`chat reply held: duplicate suppression` error naming the release; `chat
status` reports the bound as `identical_threshold` and
`identical_window_seconds` and each live hold in `identical_holds` (thread,
`body_hash`, `identical_sends`, `held_until_millis`). A hold is reported
only once a third identical attempt has tripped: two identical sends alone
list no hold, degrade no health and alarm nobody, and the hold's
`at_millis` is the trip's recorded time. Bodies are counted by a hash that
survives re-rendering: a table whose cells a redraw reordered counts as the
same send, and markup-only bodies such as `---` and `***` never count as
each other. A pending reservation orphaned by
a crash during a send counts toward the identical bound only while it is
inside the window, as a completed send would. Deleting
`reply-breaker.json` clears these holds with the rest of the budget history.

To clear the pacing early, first confirm that no reply loop is running, then
delete `reply-breaker.json` from the bridge state directory. This discards the
budget history of every thread; paced replies go out at the next retry. If that file cannot be read or is outside its bounds, replies to
every thread stay held until it is repaired or deleted: each publish error names
the file, and `chat status` shows the failure in `reply_breaker.error`. A
reservation or runaway mark stamped later than the current time, as after the
wall clock steps back, is moved to the current time, so its window restarts once
instead of lasting as long as the step; the next send attempt to any thread
saves the moved stamps. Reservations are durable before
a provider call, including calls whose outcome is unknown. Unresolved
reservations keep their budget until the same operation is reconciled or the
ledger is explicitly reset. A valid receipt starts its 60-second retention
window; retrying an expired completed reservation must pass the current budget
again. A full ledger holds new sends until completed entries expire. This can
conservatively hold replies after a failed attempt.

## Prompt delivery

A request's prompt reaches the agent through the agent's queue. The pass that
handles a request puts its prompt in the queue, and the queue types it only
while herdr reports the agent's pane `idle` or `done`. It refuses while herdr
reports `blocked`, and for any other status it waits up to `--ready-timeout`,
which is 0 by default, so that by default a pass does not wait for the agent.
Nothing is typed either when the pane's composer holds text that nobody
submitted, since the prompt would join that text, or when the queue cannot be
read or the read before typing fails. Such a request stays `pending`, or
`submitting` when the pass could not read what the queue did with its prompt,
and its record keeps the reason, which `adv chat inspect` shows in
`delivery.error`. A request whose prompt the queue may have begun to type is
`delivery_uncertain` instead, and its prompt is never typed again, because a
second copy could reach the agent.

### How a prompt asks for replies

Marker lines are the default for every target the bridge itself reads, on
every provider (#3055 chat-reply-harvesting-default). Slack and Discord share
one prompt; only the header's provider word differs. The source is read when
each prompt is composed, for the target served then, so an `adv chat repoint` and
a transcript or log that appears or goes away take effect at the next prompt
(#896 chat-receipt-needs-evidence), but no source switches the prompt to a
file:

- Muse, Claude Code or Codex with the transcript found, not looked for yet,
  not found or lost mid-session. Without a transcript the screen is read, and
  the reader keeps looking.
- Another named harness, and a target adopted with `--harness unknown`, from
  the screen.
- A headless agent with its event log followed, and one whose log is not
  followed yet or cannot be read now (#1974). The pending log directory is
  rechecked on every poll and a first open reads the recent tail, so a log
  that appears after the prompt can still yield that request's blocks.
- An agentcloud session, from its session history, including an unknown pane
  viewing one.

A marker prompt never names `agentctl chat reply`, with or without
`--offer-reply-command`. That option is reminder-and-notice-only: a reminder
and a mid-turn notice print the exact command only as a fallback for a reply
the bridge did not capture, or one that must land before the turn ends, and
`chat help` always gives it in the same terms.

Bound-thread agents get the marker lines too, where the service has just
proved a reader and a readable source for them (#3073
bound-thread-reply-reader). The service syncs before a pass that may compose
prompts, and it keeps one reader for each bound agent with open requests.
Each reader uses the target's sources above: transcript, screen, headless
event log (which the screen setting never removes), or session history.

Where that sync proves no reader or no readable source, the prompt gives the
explicit `chat reply` command instead, with the reason recorded. That
covers a missing, unreadable, ambiguous, starting or over-limit agent, an
incomplete registry (which proves no token or pane claim unique, so it
starts no reader), a stopped pane with no transcript, a conflicting
headless log, and a pane whose screen and transcript are both refused. A
headless log that has not appeared still earns marker lines, because the
reader follows it when it does. No process that has not synced gives a bound
agent marker lines either.

Capture is scoped to the binding each request held at sync, and capture
judges it again under the state lock. A transcript read is bracketed by the
agent's record, and the manager refuses the agent's name unless it still
holds the resolved token under its lifecycle lock. A replacement or a rebind
during a poll therefore captures and types nothing for the wrong agent, and
bound IDs arm no target-pane subscription. The same prompt gate, content
dedup, delayed recheck, late-block, capture-miss, held-reply and
routing-notice rules apply, each notice going to its own agent. Nothing is
typed to a stopped or paused agent, cloud included; its transcript or
history is still read and the owner is still warned. Idle reminders and
mid-turn notices stay target-only, because they need a proved idle or
working pane for every bound agent.

The bounds are by count and by one deadline a reader. At most 64 readers
exist; a sync discovers at most eight new transcripts, a poll or a tick
captures at most eight readers, and a capture-miss step walks at most eight,
each in round-robin order that survives a restart through the sources
document. A ten-second deadline ends that reader's lifecycle and queue lock
waits, its screen and cloud history reads, its prompt gate, and the waits
before a notice or request prompt is typed, so a sender holding one agent's
locks cannot stall the bridge. It is not a wall clock on the whole pass: a
prompt already typing finishes under the delivery timeouts, a cloud send and
headless control calls keep their own, publishing keeps the provider's, and the
local registry, request and transcript scans are bounded by their
populations. `adv chat late-blocks` is the one explicit all-reader read, and it
reads local transcripts only.

`chat status` names every reader and problem under `bound_reply_sources`,
without bodies or tokens, and a restart or an unreadable request store
replaces an older document rather than leaving it standing. `adv chat health`
degrades on a problem, an unreadable source, either conflict, and capture
misses counted apart from late continuations. A rename moves a reader by
generation token and a revive starts a fresh one. A request stored before
tokens has only its name, so a replacement under that name cannot be told
apart; token-bearing requests never follow a familiar name to a new agent.
Two records claiming one pane or transcript lose that source rather than
earn a guess.

The `chat reply` command only, with no marker lines, is for the
operator-forced mode below, a state with no reader for its headless target,
and a bound agent with no proved reader or source. Its footer reads
`Nothing you print reaches the chat: send each reply by writing it to a file
and running this, once per reply: ...`. A commanded bound prompt gives the
explicit command, because caller lookup names the target; otherwise the
command is only the worst fallback `chat help` gives when capture cannot do
the job. Outbound off asks for neither.
The mode of each request's latest prompt is kept in its request record as
`reply_mode` (`blocks` or `command`), and `chat status` gives the last prompt's
as `reply_path`: `command_only`, the `reason`, the agent and when. The reason
names the source, such as the screen with no transcript found or the headless
event log when it appears. `chat help` follows a recorded mode where capture
is still on, so a request an older build prompted command-only keeps matching
help. Forced bridge configuration outranks a recorded marker mode, because
nothing printed is captured then; with none recorded it defaults to the
marker lines, forced bridge configuration excepted.

Harvesting can still miss or delay one reply. A screen may collapse, mangle,
scroll or redraw a block before a capture reads it, a headless log may never
appear, and a block written before a tool call may wait for a settled or
recovery read. Those are per-reply recovery cases for the reminder, the
notice and `chat help`, not reasons to switch every prompt to a file.

An operator can force the command-only mode whatever the target is, to restart
a bridge safely while transcript capture is distrusted: `adv chat run
--command-only-replies` for one run, or `"command_only_replies": true` in the
bridge configuration (`bridge.json`) for every run (the flag overrides the
key). While forced, prompts give only the `chat reply` command and no reply
block is captured from any target or bound transcript, log, history or
screen, including the startup recovery scan; blocks printed anyway are not captured, and a reminder and a
mid-turn notice give the command as the way to reply instead of asking for
marker lines. The capture-miss watch warns about such a block for a request
this bridge retains, and directs the coordinator to the `chat reply` command
instead of posting the block from the transcript. A block for another bridge's
request earns no warning here either. An `adv chat repoint` keeps
the forced mode, whichever switch forced it. Replies sent with `chat
reply` still store and post, once each. `chat status` records the mode with
the reason `commanded only by run flag` or `commanded only by bridge
config`, naming the switch that forced it; that reason takes precedence
over a bound thread's in the recorded reply path.

Forced mode stops new captures only: it does not stop replies already
stored and waiting to send, which still go out on the restart. Before
restarting a bridge whose stored replies are distrusted, quarantine them
first — inspect what is waiting (`chat status`, `adv chat inspect`, `adv chat
held`) and drop or set aside stored duplicates — and only then start with
the forced switch.

### Typing while an agent works

Codex and Muse take an ordinary request while their turn runs: when a new
request arrives and herdr reports the pane `working`, its prompt is typed into
the empty editor and Enter steers the running turn with it. Muse prints the
steered prompt at once as a new user turn above its editor, which is the
proof; a Muse with an active goal is no exception, since the goal notice Muse
draws on its footer line does not hide the editor.

`adv chat run --deliver-while-working` extends this. The queue also types into a
Claude Code pane that herdr reports `working`, so a request reaches the agent
while its current turn runs instead of after it: Claude Code holds the prompt
and runs it when the turn ends. And the retries every 10 seconds of a request
left waiting also run while the pane is `working`, in Claude Code, Codex and
Muse alike; without the option they wait for `idle` or `done`. Off by default.
Prompts that start with `/`, which open a menu rather than reach the composer,
and harnesses that take no input during a turn, still wait for `idle` or
`done`. The usual checks still apply in every harness. The composer must be
empty first: a draft still refuses the prompt, while the faint hint Claude
Code draws in an empty composer, such as `Press up to edit queued messages`,
and the cursor cell are not a draft. The submission must be verified on the
screen: the prompt leaves the composer, and the queued-message hint, a running
turn, the new user turn or the prompt itself shows. An Enter that the harness
drops, as Claude Code can while its hooks run, is pressed again with a
doubling wait for up to 60 seconds. If the prompt is still in the composer
then, the queue takes it back out with editing keys (`ctrl+e`, `ctrl+u`, and
`backspace` where those change nothing) and, once the composer is proved empty
and nothing shows the prompt was accepted, records the request `pending`
without counting an attempt, so a later retry types it again. If the composer
cannot be proved empty, the prompt is left there and the request is
`delivery_uncertain`, as for any prompt left staged.

### Setting a goal from chat

A message that is exactly one `/goal` command with an argument, such as
`/goal ship the release and report back`, `/goal clear`, `/goal pause` or
`/goal resume`, is typed into the coordinator's composer as that command,
raw, instead of being wrapped in a request prompt. Muse, Claude Code and Codex
each run it as their native `/goal`. Only `/goal` is treated this way: `/goal`
alone, a `/goal` command with more than one line or more than 2,000 characters
after it, any other slash command, and a message that only mentions `/goal`
are ordinary requests. The sender must be allowed exactly as for any request.
A headless coordinator has no composer, so there such a message is an ordinary
request too.

Like any prompt that starts with `/`, the command is typed only while herdr
reports the pane `idle` or `done`, never into a running turn, even with
`--deliver-while-working`. Muse takes it through its editor like any prompt,
which must be empty first; Claude Code and Codex through herdr's prompt, as
before for slash commands. None of the three
harnesses echoes the command as a user turn, and `/goal clear` starts no turn,
so the proof that it was taken is the harness's answer on the screen:

| Harness | `/goal OBJECTIVE` | `/goal clear` |
|---|---|---|
| Muse | `◆ Goal set — OBJECTIVE` | `◆ Goal cleared — OBJECTIVE` |
| Claude Code | `⎿  Goal set: OBJECTIVE` | `⎿  No goal set` |
| Codex | `• Goal active Objective: OBJECTIVE` | `• Goal cleared` |

A new objective needs one more confirmation of exactly that objective than the
screen showed before the command; a subcommand needs a new answer row that
mentions a goal, such as Muse's `◆ completed goals cannot be resumed`.

When a goal is already set, Muse first asks whether to replace it, showing the
current objective, its state (such as `active · 90%`) and the new objective,
each on one row. A long objective is cut there: at a word and followed by `…`,
or mid-word at the pane's right edge. A cut objective matches when the part
shown is the start of the command's objective; an uncut one must equal it.

- If the new objective shown is the current one, `Keep current goal` is chosen
  (Up, then Enter), so the goal's progress is not reset, and the command's
  text, which Muse puts back in its editor, is taken out again. Two objectives
  cut at the same place count as the same, since only the part shown can be
  compared.
- If it is a different objective, named as sent, and `Replace with new goal`
  is selected, Enter confirms the replacement, and Muse's `Goal set` answer is
  the proof.
- Otherwise the question is cancelled with Esc and the editor cleared.

Codex's replacement question is confirmed only when it names exactly the
command's objective. A question is never left open: one still open when 20
seconds have passed with no answer is cancelled the same way. A command that
failed after it was typed is `delivery_uncertain`, since the harness may have
taken it, and it is never typed again.

The agent writes no reply to a command, so the bridge sends one itself, in the
request's thread, and then closes the request's replies. A command that was
taken gets the harness's answer, for example: Typed `/goal ship it` into
coord's composer. It answered: Goal set — ship it. A goal the coordinator
already had gets `goal unchanged (already active)`. A command that failed gets
`Did not apply` and the reason, such as a replacement question that was
cancelled and why. The request gets its acknowledgement reaction like any
other.

### Raw messages: typing exactly what was written

A message the posting client marks raw (the owner ticks the raw box; the post
then carries `"raw": true` in its Slack metadata and one trailing `[raw]`
line in its text) is typed into the bridged agent exactly as written: no
sender header, no reply instructions, no footer. It is direct terminal input,
so a slash command runs — send a slash command as its own one-line raw
message. Single-line text is typed and submitted; multi-line text goes as one
bracketed paste and submits as one prompt.

Raw is owner-only. The bridge honours the mark only from a permanent owner
(one of `allowed_senders`); anyone else's mark — a granted sender's included —
is ignored, and the message is delivered as an ordinary request whose prompt
says so. The text is capped at 4,000 characters; a longer marked text is
likewise delivered ordinarily with a note, never typed raw. Before typing,
the bridge takes off exactly the one trailing `[raw]` line the post gained,
normalizes line endings to line feeds, and strips control characters (tab
included, since it would open the composer's completion) except the line
feed.

A raw message is its own queue item between the owner's other requests: it
keeps its place in per-agent order and is never merged with its neighbours.
No reply is expected of it — it gets no reply ID and no reply prompt — so on
delivery the bridge records the usual receipt reaction, closes its replies
at once, and retires it without waiting for an answer. A slash command that
starts no turn (a help or picker dialog) cannot be confirmed by the pane
going to work, so its delivery is uncertain in the usual way — typed at most
once, never retyped — and past the uncertain bound a raw request retires as
delivered without the channel report an ordinary uncertain request gets;
the queue's failed entry keeps the evidence. Whatever the text
makes the agent do is visible in the channel only if the agent itself writes
there. For a headless or cloud agent there is no composer to type into, and
the bare text is queued as a prompt of its own; a slash command needs a
terminal harness to run as one.

### A headless coordinator

When the bridge's agent is headless (`agentctl start --mode headless`, run by
`agentctl adv ops run-headless`), there is no pane and no composer. `adv chat init` and
`adv chat run` accept it without asking herdr anything. Each request's prompt goes
into the agent's queue, and the wrapper, the queue's only drainer, gives it
to the model. With `--deliver-while-working` the prompt is urgent and arrives
between tool calls in the current turn. Without it, the prompt waits for the
turn to end. A pass wakes the wrapper but does not drain the queue itself.
Delivery state comes from the queue alone. A request stays `pending` until the
model starts its prompt, and is recorded `delivered` within a quarter second
of that, as described below. While the wrapper is down, its `delivery.error` says so and the
stall alarm lists it.

A headless request earns its receipt reaction (✅ by default) when the
model starts its prompt, which is when the agent admits it as input: the
wrapper moves the queue entry to `processed/` only when Claude Code reports
that it started that input. Queuing it earns nothing. An urgent prompt starts
between tool calls of the running turn, and one that waits starts with the next
turn; either way the receipt follows the start, not the queuing. The pass looks
at the queue for started prompts every 250 milliseconds while any request waits
for its model, and records the request `delivered` once the receipt is saved,
so an `adv chat run` that stops in between saves it again when it restarts, and the
first pass after a restart settles every request whose prompt the model started
meanwhile. A prompt the wrapper hands back before the model starts it, as when
the turn is interrupted, waits in the queue again and earns its receipt only
when the model does start it. A prompt the queue sets aside untyped, because
it was cancelled or expired, earns none: the request is `delivery_uncertain`
and `chat status` gives its stage as `cancelled`. The bridge never reads a screen; it follows the
wrapper's event log as the agent's transcript (#1974), so the prompt gives
the marker lines as a TUI target's prompt does, with the log followed or not
followed yet (#3055 chat-reply-harvesting-default). The pending directory is
rechecked on every poll, so a wrapper that starts after the bridge is followed
with no `adv chat run` restart, and its recent tail can still hold a request
prompted before the log appeared. The `chat reply` command remains the
fallback a reminder, a notice or `chat help` gives; a marker prompt never
names it.
`--stale-composer-clear-after` is off for a headless agent.

The wrapper also wakes the bridge (#3178 headless-push-events), so those
intervals aren't usually what you wait for. After it appends a chat prompt
starting, a reply block, or an approval event to the log, it sends one
datagram to the wake socket of each bridge discovery proves for the
registry. The bridge runs its delivery scan first in that round and only
then captures the target's log and the woken bound reader, which matters
when a turn is fast enough that its block lands before delivery would
otherwise be recorded. The log stays the only queue — the datagram carries
an agent name and nothing else — so a lost wake, a bridge that was down, or
a bridge discovery can't see (an unregistered state, or the index turned
off) still delivers and captures through startup replay, reconciliation,
and the polls above, and neither path can store a reply or save a receipt
twice. Two waits remain. A headless loop notices a wake within its 250
millisecond provider wait, and a pane target without an output stream
within a second. `AGENTCTL_HEADLESS_PUSH=off` in the wrapper's environment
turns the notification off without changing the log.

Reply reminders work from the event log instead of a pane (#2331). A
request's input starts in a turn. If the request still holds no reply 20 s
after that turn ends (`turn.completed`, or the harness exiting), the bridge
queues one reminder for the next turn boundary, as it does for a TUI agent.
"Holds no reply" means no block captured from the log and no `chat reply`
command. `chat status` lists each request reminded and still unanswered
under `reply_reminders.unanswered_after_reminder`.

A headless agent can write a reply only in its thinking, which never reaches
the event log, so nothing is captured and the agent believes it answered
(#2386). The turn-end reminder catches that only once the turn ends, which can
be many minutes later. So while the turn still runs, the bridge queues one
mid-turn notice of each request that holds no reply after 3 tool calls
(`adv chat run --reply-notice-tools N`; `0` turns notices off, at most 100). The
latest of those tool calls must come at least 2 minutes after the request's
input started (`--reply-notice-after DURATION`, 30s to 1h). Both are read from
the event log's own timestamps, never the bridge's clock, so a slow host cannot
bring a notice forward. The notice says that a reply written only in thinking
is not delivered, names the reply IDs and the marker lines, gives the exact
`chat reply` commands only as a fallback where `--offer-reply-command` is on,
and tells the agent to carry on if it is still working. The bridge records each
notice in `reply-notices.json` (schema `agentctl-chat-reply-notices/v1`)
before queueing it, so it comes once per request, across restarts too. One
the queue refuses is taken back and tried at a later check. Notices need
reply reminders on (`--reply-reminder-idle` not `0`). The turn-end reminder
still follows if the turn ends with no reply. Like the reminder, a notice
cannot catch a lost part of a multi-part reply: one captured part makes the
request answered.

Give the agent permission to run the printed `chat reply` command and to
write its reply files, if it is to use them. Restart `adv chat run` when
the agent is restarted in the other mode under the same name, since the
other per-target settings are chosen at startup and at each `adv chat repoint`.

### Clearing a draft left in the composer

A draft left in the coordinator's composer holds every request behind it for
as long as it stays there. `adv chat run --stale-composer-clear-after DURATION`,
for example `--stale-composer-clear-after 30m`, clears such a draft once it
has stayed unchanged for DURATION while a request waits on it. Off by default.
DURATION is a whole number of seconds (`s`, or no unit), minutes (`m`) or
hours (`h`), at least `1m` and at most `168h`. The option needs
`outbound_enabled` and an `outbound_command` helper, and `run` refuses to
start without them.

The draft is watched at each 10-second scan while some `pending` request's
last attempt was refused because the composer held text. Any change to the
draft starts the wait again, as does a scan that finds no such request. When
the draft is due, nothing happens while herdr reports the agent other than
`idle` or `done` or its screen shows or may show a running turn. Otherwise
`run` takes the pane's delivery lock, which every agentctl sender takes while
it types, reads the composer again, and goes on only if the draft is the same.
A draft agentctl typed itself (a prompt set aside as possibly submitted that is
still sitting there, matched by the agent queue's records as a delivery's draft
recovery matches it) is a message on its way, not a person's text: `run`
submits it with Enter instead, and nothing below happens. Any other draft:

1. It writes the draft to a new file of mode 0600 in `composer-backups/` in
   the state directory (created with mode 0700), named by the UTC time.
2. It deletes the draft with the editing keys described above, never with a
   key that submits, interrupts or opens a menu, and reads the screen to
   prove the composer empty. If that fails, it stops here: no notice is
   posted, the backup keeps the whole draft, and the wait starts again.
3. It posts one root message to the first configured channel through the
   outbound helper, using no model:

   ```text
   [agentctl chat bridge] WARNING: _The following text was left in the input box and cleared out automatically after not changing for 30 minutes:_
   > the draft, each line quoted
   ```

   The duration in the notice is DURATION. A draft too long for one message is
   cut at a line, and the notice says so. A failure the helper reports as not
   applied and retryable is tried twice more under the same operation ID; any
   other failure is logged and the notice is not posted again.
4. The waiting requests are retried at once.

The service log describes each step by the draft's length; the draft's text
goes only to the backup file and the notice. The composer is read as drawn,
so a draft wider than the pane is saved with a line break where it wraps, and
a paste Claude Code shows as `[Pasted text #N]` is saved as that placeholder.

When the queue types, it goes through the prompts in its inbox in the order
they were queued, checks before each one that it can type it, and stops at the
first it cannot. So a pass can also type prompts that earlier passes left in
the queue, and the pass for a newer request can type an older request's prompt
even when it does not reach its own. A pass records only its own request's
prompt as typed; the scans described next record the others.

Every 10 seconds `run` scans the request records. A scan first asks the queue
what became of the prompt of each `pending` or `submitting` request whose
delivery has started, and records as typed each prompt that the queue reports
typed, as when another request's pass typed it; a prompt that never reached
the queue is reported as nothing, and nothing is recorded. The time it records
is when the scan saw the prompt typed: normally within 10 seconds of the
typing, but later when a pass runs long, when the scans cannot read the queue,
or when the prompt was typed while no service ran. It never changes a
`delivery_uncertain` request. `chat status` asks the queue nothing, so while no
service runs, a prompt typed this way still counts as not typed.

When the scan still finds requests `pending` or `submitting`, `run` looks
herdr's status up, and if herdr reports `idle` or `done`, tries again to type
their prompts. So each scan reads the request records, and while prompts wait,
it also reads their queue entries and makes one herdr status lookup. When the
lookup fails, the service logs one line saying so, goes by the status it
learned before, at a lookup or from herdr's events, and looks it up again at
the next scan, logging one more line when a lookup works again. The retry
handles the requests oldest admission first and stops at the first one whose
prompt still waits, since a drain that stops would stop at the same point for
the rest, unless the rescan for requests that arrive faster than they can be
queued runs at the same time and tries them all itself, in which case the scan
makes no lookup either. The queue still types in the order the prompts were
queued, which need not be admission order: a newer request's prompt that an
earlier pass queued is typed before the prompt that the retry queues for an
older request. The retry tries none while the status the service last learned
is another one: the queue types only in `idle` or `done`, so with the default
`--ready-timeout` of 0 a retry could only fail, and with a longer one it would
hold the service while it waits. When the pane settles idle or done, the
recovery scan that herdr's event starts tries every prompt still waiting. A
retry is a pass that handles queued requests, so the pane is read before it as
described above. The first scan comes when `run` starts, just after the
recovery pass at startup, and tries none itself. That pass handles at most four
requests and leaves the rest to the passes that run as the service goes on, so
the first scan can list prompts that no pass has tried yet.

A request is stalled once 60 seconds have passed since its admission while its
prompt is not recorded as typed, that is, while its phase is not `delivered`.
A `delivery_uncertain` request therefore stays stalled until an operator
settles it, even after the agent has stored or sent a reply to it. Settling is
`agentctl adv chat settle KEY --as delivered|abandoned [--reason TEXT] [--by NAME]`
with the bridge stopped, where KEY is the request key or its reply alias:
`delivered` counts the request delivered because the operator verified the
prompt reached the agent, `abandoned` writes it off. The settlement (who,
when, why) is recorded on the request itself, shows in `adv chat inspect`, and is
final; `adv chat health` lists the requests still unsettled as its uncertain
blocker, and a settled one stops counting there and in `chat status`.

The service logs a line when a scan first finds a request stalled. The line
names the request's key and age and the reason its record keeps, or says
`no reason was recorded`. While the service is still trying to type the prompt,
the line also names the phase; the line for a `delivery_uncertain` request says
instead that its prompt is not typed again. For as long as the request stays
stalled, the service logs it again every 600 seconds, with
`is still not typed after`, and it logs a line again at once whenever a logged
request's delivery becomes uncertain or stops being uncertain. Once a logged
request's prompt is recorded as typed, one more line says so: `typed after`
with the time from admission to the time recorded, even when the request is
retired at once, as can happen when its replies were closed before its prompt
was typed, and even when the scan then fails partway through that retirement.
A logged request that leaves the state directory otherwise, as when
another process retires it, gets one line with `is no longer retained` and the
time since its admission. Ages are rounded to a tenth of a minute, of an hour,
or of a day. A refusal to type over a composer draft quotes the start of the
draft, which is someone's own words, so these lines, `chat status`, and
`delivery-alarm.json` show `(text not shown)` in its place; `adv chat inspect`
shows the recorded reason as it is.

Each scan also keeps `delivery-alarm.json` in the state directory current. Its
`schema` is `agentctl-chat-delivery-alarm/v1`, `stall_after_seconds` is the age
at which a request is stalled, and `stalled` lists the stalled requests, oldest
admission first, each with its `key`, `phase`, `admitted_at_millis`, and
`reason`, which is null while no attempt has recorded one. The file holds no
ages, so `run` writes it at its first scan and afterwards only when the list
changes: when a request becomes stalled, is typed, or leaves the state
directory, or when a stalled request changes its phase or reason. Only `run`
writes the file, so it does not change while no service runs. A write puts the
new file in place and then syncs the state directory, so a write that fails can
still have replaced the file; after a failed write, each scan writes the file
again until a write works. When a scan cannot read the request records, ask
the queue about a prompt, write the file, or read the reply ID of a request
whose prompt it recorded as typed, the service logs one line saying so, keeps
running, tries again at each scan, and logs one more line when a scan works
again. A scan that cannot write the file still tries the prompts it found
waiting.

`run` also records in `provider-health.json`, in the state directory, whether
the provider subscription and the outbound send path are failing. The
subscription fails each time a provider generation ends, including a stream
the provider closes, and works again once a generation subscribes. The send
path fails each time the outbound helper fails a reply, an acknowledgement or
a ✅ in a way that can be retried or whose outcome is unknown, and works again
once one is sent and its provider ID kept. A provider ID the bridge cannot
keep, such as one with a line break, leaves the operation unresolved and is a
failure of class `provider_receipt_invalid`. A send the helper refuses as not
applied and not retryable answers that one operation and changes neither. A
record that cannot be read does not stop a scan from keeping the others in
`delivery-alarm.json` current, and the service logs the problem. The record
keeps the value last read for it, which `run` saves in
`delivery-alarm-sources.json` in the state directory so that it survives a
restart and a failed write of the alarm; with no value read yet, the alarm
lists the record in `unreadable_records`, by file name, instead of reporting
it clear, and keeps listing it until a read works. For a failing path the record
holds `down_since_millis`, when its first failure in a row happened;
`failures`, how many in a row; `last_failure_at_millis`; `last_error_class`,
the helper's failure code for a send, such as `provider_authorization`, or for
the subscription the provider's message after its last `": "`, such as
`control child closed stdout during AwaitFirstResponse`; and
`last_error`, the newest message. `chat status` reports both paths in
`provider_health`, as `subscription` and `sends`, each null while it works,
with `down_after_failures`. Once a path has failed 2 times in a row, its first
failure and a retry, `delivery-alarm.json` holds it as `subscription_down` or
`send_path_down`, and `chat status` reports the same in `delivery_alarm`. A
routine reconnect, where the provider closes a stream and the next generation
subscribes at once, is one failure and is never reported there.

A deployment can point the plugin and the outbound helper at credential
files, such as a TLS client certificate and key, through the variables in
`subscription_environment` and `outbound_command.environment`. `run` checks
each such file that it can see: every variable whose value is an absolute
path to a regular file. A directory (even one it cannot open), a device, a
socket or a pipe is not a credential file and is skipped, so a setting such
as a home directory never counts. For
each file `run` records whether it exists and can be read and, when it holds
a PEM certificate, that certificate's notAfter. It opens the file once,
without blocking, reads it only to find a `CERTIFICATE` block, and reports
nothing from it but the notAfter; a private key is not parsed. The path
itself is never reported: the bridge keeps the values of the plugin and
helper environment out of its state, status and log. `run` logs each file
once at startup. Each delivery scan saves what it saw in
`provider-credentials.json` whenever that changes, and at least every 300
seconds, with `observed_at_millis`. `chat status` reports that record in
`credentials`, as `evidence`, `stale_after_seconds`, `observed_at_millis` and
`files`, each file with its `variable`, `state` (`present`, `missing`,
`unreadable` for a regular file that cannot be read, or `inaccessible` when
the path cannot be examined at all, as under a directory the service cannot
search), `not_after_millis` (negative before 1970), and `problem`.
`chat status` reads the record rather than its own environment, which may
lack the service's. `evidence` says how far to trust it: `none` before the
service has saved one, `current`, `stale` once the observation is older than
600 seconds (a stopped service, or a previous run's record), `untrusted` when
it is timed later than now (a clock set back), or `unreadable` when the
record cannot be read; `delivery_alarm.credential_evidence` repeats
it, so missing evidence never reads as no problems. A file that is missing, unreadable, expired, or
within 24 hours of its notAfter is listed in `credential_problems` in
`delivery-alarm.json` and in `chat status`'s `delivery_alarm`, even while the
provider still works, so the problem shows a day before the outage. When a
subscription or send failure happens while a file is missing, unreadable or
expired, `last_error_class` names that file (an inaccessible path, not known
to be a file, is reported but never named as the cause), as in
`credential file missing: SOME_TLS_CERT_PATH` or
`credential expired 12 h ago: SOME_TLS_CERT_PATH`, and the provider's own
message stays in `last_error`. The files are read before the state lock is
taken. Renewing a credential is the deployment's job, described in its
plugin's documentation; agentctl only reports it.

`chat status` reports the same list in `delivery_alarm`, as
`stall_after_seconds` and `stalled`, computed from the request records at the
time of the call; each of its entries also carries `age_seconds`, the whole
seconds since admission. Its `deliveries` object counts the retained requests:
`replied`, those with at least one reply sent; `admitted_not_typed`, the others
whose prompts are not recorded as typed; and `typed_not_replied`, the rest. A
reply counts as sent once its own record says so, even if the service stopped
before it advanced the request's count of sent replies. Its `requests` array
lists every retained request, oldest admission first, with `key`, `phase`,
`stage`, `admitted_at_millis`, `ack_completed_at_millis`,
`delivery_started_at_millis`, `delivered_at_millis`,
`first_reply_sent_at_millis`, `replies_captured`, `replies_sent`,
`replies_closed`, `age_seconds`, and `reason`. `stage` says how far the request
has come, for a pane agent and a headless one alike: `admitted` (the bridge
holds it; the acknowledgement), `queued` (its prompt was handed to the agent
and has not arrived), `started` (the agent admitted it: a headless model started
the prompt, or the pane showed it typed; the receipt), `replied` (a reply was
sent), or, for a prompt that never arrived for certain, `cancelled` (the queue
set it aside untyped) or `uncertain`. The `stages` object counts the requests
in each stage, and `adv chat inspect` gives the same `stage`. `first_reply_sent_at_millis` is
null while no reply is sent or when the first reply's record cannot be read,
`replies_closed` says whether the request is closed, and `age_seconds` and
`reason` are null once the prompt is recorded as typed. Like the rest of
`chat status`, these need no running service.

When the acknowledgement is enabled, the service also adds the receipt reaction
(`receipt_reaction`, ✅ unless the configuration overrides or disables it; see
"Reactions" under Configuration, and read ✅ below as that emoji) to a request's Chat
message once the queue has verified the request's prompt against the agent's
composer: the pane printed it, or it left the composer the queue checked before
typing. After the queue presses
the key that submits a prompt, it looks on the screen for something the pane
printed after the key: more copies above the composer of the whole prompt,
blanks left out, or of a numbered paste placeholder the composer showed for
this prompt, such as `[Pasted text #924 +10 lines]`, than any read before the
key showed; a queued-message marker; or a running-turn marker that no read
before the key showed. Each of these names this prompt: an older prompt built
from the same template is not the whole of this one, and another paste has
another number. A placeholder that names only a length, `[Pasted Content N
chars]`, is not evidence, since another paste can have the same length, and
nor is placeholder text that is part of the prompt itself. A prompt too long to
show whole and shown without a numbered placeholder has printed evidence only
from a marker. A
busy agent shows its running-turn marker before the key and after it, so a
marker that was already showing proves only that the prompt left the composer. When that is all the queue finds, it reads the screen
every 100 milliseconds for up to 2 more seconds, pressing no other key, for
printed evidence. If one of those reads shows the prompt in the composer again,
the empty composer was a passing redraw and nothing is proved: the queue goes
back to pressing the key on its schedule, and reports the prompt as not
submitted if it is still there at the deadline. Otherwise the prompt is recorded
as typed either way. It earns ✅ with printed evidence, or without it once the
whole 2-second wait has passed with its last read showing a recognisable
composer without the prompt: the queue typed it only into a composer it
recognised as empty and ready, so a prompt that left that composer and stayed
out of it was submitted, or queued by the agent. A busy Claude Code that already
holds a queued prompt shows nothing of the next one it queues, so such a prompt
has no printed evidence; it still earns ✅. A wait cut short, because the service
is stopping or a read of the pane failed, or one that ends on a screen with no
recognisable composer, earns none, since nothing then showed that the prompt
did not come back.
Only a submission checked against the Claude Code or Codex composer, as
described here, is verified this way. Any other
submission is recorded as typed once the pane's own confirmation succeeds:
herdr reporting the pane `working`, or the check of its screen after the key
that some panes' adapters make. That confirmation does not check the composer,
so such a prompt earns no ✅. The delivery
alarm above covers a prompt that is not recorded as typed at all.

`adv chat init` refuses an `ack_reaction` equal to the receipt reaction, since the
receipt marks a verified prompt. A state made before with its receipt emoji as
its acknowledgement still opens; its acknowledgement already shows that emoji
once the request is acknowledged, and no separate receipt is added.

Each prompt that a drain types and the queue verifies earns its request
✅, subject to the limits below, including the other requests' prompts that the
drain reaches and those it types while it delivers a routing-error prompt. A request admitted while
the acknowledgement was disabled earns none, and no request earns one while
`receipt_reaction` disables the receipt. The service saves the ✅ as soon as the
queue verifies the prompt, before the queue records the prompt as
processed and before the pass records it as typed, as
`receipt-reactions/KEY.json` in the bridge state directory, where KEY is the
request's key, with the request's channel and message and an operation ID that
every attempt to add the reaction reuses, so that a retry after a failure or a
restart repeats one operation. The file is removed once the helper reports the
reaction added. Saving does not wait for the reaction, and a request can retire
before its ✅ is added, since the file names the message itself. A verified
prompt earns none when the process ends after the queue verifies it and
before the file is written, or when the file cannot be written, which the pass
reports as an error.

At most 2,048 ✅ reactions wait at once. Prompt delivery and chat intake never
wait for room: a ✅ earned while 2,048 wait is lost, and the loss is counted in
`receipt-reactions-lost.json` in the state directory. `chat status` reports the
count as `lost` in `receipt_reactions`, with `oldest_lost_key`, the key of the
first request that lost one, and as `receipt_reactions_lost` in
`delivery_alarm`, with `count` and `oldest_key`. In `adv chat run`,
`delivery-alarm.json` holds the same `receipt_reactions_lost` once any ✅ is
lost; as for stalled requests, only `run` writes that file. The count is kept
for the life of the state directory. When losses start, the pass that loses
the first ✅ puts one line in `receipt_loss_alerts`, naming the request, and no
other until a ✅ has been saved since; `adv chat run` logs that line, and `adv chat
tick` prints it in its report. A pass also lists the keys whose ✅ it lost in
`receipts_lost`.

In `adv chat run`, a second worker, beside the one that adds reaction ACKs
described under Configuration, adds the ✅ reactions, one at a time through its
own bounded queue and its own outbound helper runs, so a ✅ never waits behind
an ACK: each reaction is one helper run, which can take more than a second, and
a request's ✅ can be added before its ACK has finished. A ✅ that does not fit
stays saved, and the worker lists the saved ones again after draining its
queue. A failed or uncertain ✅ keeps its file and its operation ID and waits at
least 60 seconds before the worker tries it again; the file records when that
attempt was made,
so a restart waits out the rest of the 60 seconds too. A ✅ that the outbound
helper refuses as not applied and not retryable, as a helper that accepts only
the configured `ack_reaction` does, is not tried again: its file is removed,
the service logs the refusal once, and it is counted in
`receipt-reactions-refused.json` in the state directory. `chat status` reports
the count as `refused` in `receipt_reactions`, with `oldest_refused_key` and
`last_refusal`, the helper's newest reason, and as `receipt_reactions_refused`
in `delivery_alarm`; in `adv chat run`, `delivery-alarm.json` holds the same once
any ✅ is refused. When `run` starts, it
hands the worker every ✅ already saved. `chat tick` adds at most four saved ✅
reactions each time it runs, least recently tried first, so one that always
fails does not hold back the rest. The outbound helper receives each as the
same `ensure_reaction` request as an ACK, with the receipt emoji as its emoji,
so a helper must accept the receipt as well as the acknowledgement. A saved
receipt keeps the emoji it was saved with. A saved reaction's
path, `receipt-reactions/KEY.json`, that holds something other than a regular
file is not opened and counts as failing; nor is the record of losses opened
when it is not a regular file. `chat status` reports `receipt_reactions`, with `reaction`, the receipt emoji
the bridge adds (`null` when it adds none: `receipt_reaction` or `ack_reaction`
is disabled, or the acknowledgement is the receipt emoji itself); `waiting`, the number saved and not yet added; `failing`, how many of
those failed at their last attempt or cannot be read; and the `lost`,
`oldest_lost_key`, `refused`, `oldest_refused_key` and `last_refusal` above.

### Warning the owner when messages do not arrive

A request whose prompt cannot be typed waits, and every scan tries it again;
the scan logs it and lists it in `delivery-alarm.json`, which nobody reads while
it waits. So `adv chat run` also tells the owner in the chat. Once a request has
waited undelivered (`pending` or `submitting`) for `--owner-alarm-after
DURATION` (default `5m`; `off` turns it off; units as for
`--stale-composer-clear-after`, at least `1m`), the next scan posts one root
message to the first configured channel through the outbound helper:

```text
[agentctl chat bridge] WARNING: _2 of your messages to coord have not reached it, the oldest sent 6 min ago (09:14 ET, "are you there?"). Why: request remains pending: pane w1:p2 did not become idle/done within 0s; last status=staged. Text that agentctl did not type is in coord's input box, so it is left alone; submit or clear it there, and delivery resumes. This notice is updated in place in 5 min unless they are delivered; `agentctl chat alarm ack` silences it until the held messages or the reason change._
```

The reason is the one the oldest waiting request's last attempt recorded (cut
to 600 characters, with any quoted composer text removed, as `chat status`
shows it). A request that waits only because the agent is working (its last
attempt said `last status=working` or `coordinator is not ready`, or none has
been made yet) is no fault and is not counted: a Claude Code coordinator run
without `--deliver-while-working` takes no prompt during a turn.

The warning backs off rather than repeating the same post every DURATION (#830
chat-bridge-warning-backoff), and the repeats coalesce in place (#981
chat-bridge-alarm-coalesce): an episode has at most one visible warning. The
first warning of an episode is a top-level post; each repeat rewrites that one
message with the current count, age (in ET), reason and fix, after 1, 3, 6 and
12 times DURATION and then every 36 times it (5, 15, 30 and 60 minutes, then
every 3 hours, by default). The rewrite is an edit where the helper supports it
(Slack `chat.update`, the outbound `update` action); where it cannot edit but
can delete, the old warning is deleted and the replacement posted; a helper
that can do neither keeps the repeats as replies in the first warning's
thread, and one without threads posts at the top level. The backoff starts
again, on the same message, when the held requests change or the kind of
reason does (text the agent did not type, an unsent draft, refused input, a
status disagreement, a missing pane, anything else). When none waits any more,
the same message keeps its warning with `[agentctl chat bridge] NOTICE: Resolved HH:MM ET: your
messages to coord are being delivered again.` — kept, not deleted, so the
channel keeps a one-line record of the episode and its end. A later failure
starts a new episode with a new top-level warning. The episode, with its
warning's message, is saved in `owner-alarm.json` in the state directory, so a
restarted bridge keeps replacing the same message instead of warning at the
top level again.

`agentctl adv chat alarm` shows the episode (`--json`: schema
`agentctl-chat-alarm/v1`, with `episode` and `episode_state` as
`present`, `absent`, or `unreadable`). Those are three different
answers: an episode is saved, no in-bridge warning episode is saved,
or the record cannot be read. None of them says that no requests or
messages are held, because the alarm record does not prove that. An
unreadable status or ack exits 1, and an ack with no saved episode
refuses at 1 saying so. `adv chat alarm ack` silences it until the held
requests or the reason change, `adv chat alarm snooze DURATION` silences it
for that long, and `adv chat alarm clear` takes both off; they are saved in
`owner-alarm-silence.json` and read at the next scan. None of them
touches a request: the held messages stay queued and are delivered when
they can be. Keep the three escapes apart: an acknowledgement is for
speech, a `bridge_alerts_opt_out` word switches off the watcher check,
and `adv chat deregister` is lifecycle. Only deregister archives the state,
and neither of the other two writes off any work.
Outside the bridge, `watch-agents` checks every discovered bridge each
full pass (#3059 chat-bridge-down-alert): a missing target even with no
admitted work, old bridge work, or unreadable state, by record state
with no liveness probe, one episode to a proved-live agent else the
owner alarm else a failing report. `adv chat alarm ack --bridge-down
--bridge-state DIR` acknowledges that watcher episode, with no
in-bridge episode needed; plain `ack` and `snooze` silence no watcher
notice, `clear` removes the stamp too, and the row still says down.
The agent guide states the scope, limits, and switches. Rust only.

A request whose prompt was quarantined as a PROBABLE MISROUTE (the pane failed
its recipient check right after input was written, so the prompt may have
reached another program, and it is never typed again by itself) is reported
at once, in the scan that first sees it so:

```text
[agentctl chat bridge] WARNING: _Your message to coord sent 1 min ago ("deploy the fix") was quarantined as a PROBABLE MISROUTE: it may have reached another pane, or no agent at all, and it will not be sent again by itself. Why: .... If coord does not act on it, send it again._
```

An uncertain quarantine (the prompt cannot be attributed to a pane) may in
fact have been delivered to its target, so that notice instead says whether
it reached the agent is unproven and points at `agentctl receipt` for the
verdict: resending under the request's same queue id rechecks arrival before
requeueing, while resending blind would duplicate a request the agent
already acted on.

Requests already quarantined when the service starts are not reported again.
Without an outbound helper or a channel, the warnings are only written to the
service log. A warning that fails to post is logged and not tried again,
though the alarm itself repeats. `agentctl adv ops watch-agents` reports the same
held requests, and each quarantine, to the coordinator.

A draft in a Muse coordinator's editor that agentctl typed itself (a prompt
Muse put back there unsent, as it does with a steer that fails around a
context compaction) does not hold requests at all: the next delivery submits
it and carries on. Only a draft agentctl did not type holds them, since a
person may be typing it; that is the case this warning names.

### Reminding the agent of a request it has not answered

A Claude Code agent sometimes writes its reply only in its thinking. Claude
Code draws nothing of a thinking block, so the reply never reaches the screen,
the bridge posts nothing, the agent believes it answered, and the owner sees
silence. A headless agent's thinking is likewise never in its event log
(#2386). So every prompt that asks for the marker lines ends its reply line by
saying that a reply written only in thinking is not delivered, and `chat help`
says the same. `adv chat run` also reminds a Claude Code agent, once, of each
request it has not answered, once the agent has been idle for
`--reply-reminder-idle DURATION`: 60 seconds by default. DURATION is a whole
number of seconds (`s`, or no unit), minutes (`m`) or hours (`h`), at least
`10s` and at most `12h`; `0` turns reminders off. A request can be reminded
only within 24 hours of its prompt, as described below, and only once the agent
has been idle for DURATION after any work it did, so DURATION and the time the
agent works after a prompt must together stay under 24 hours; the 12 hour bound
leaves the other 12 for the work. Reminders need `outbound_enabled`, since an
inbound-only agent is told not to write reply blocks; without it `run` logs that
reminders are off. At startup `run` logs the idle time and the Claude Code
executable it asks.

A request may be reminded when it is not closed, its prompt is recorded as
typed (its phase is `delivered`), it holds no reply, not even one the post-rate
breaker holds back, and it was never reminded. Its prompt must also have been
typed after reminders started for the state directory, as recorded below, and
no more than 24 hours ago: by then the owner has most likely asked again, and
an agent back from an outage does not get a reminder for every request it
missed. A request whose delivery is pending or uncertain is never reminded,
since the agent may never have seen its prompt.

The service checks at each scan of the request records, every 10 seconds.
While some request may be reminded and no request prompt is waiting to be
typed, a check looks the pane up in herdr. The agent is idle when herdr reports
the pane `idle` or `done`, the service does not count the agent as working, as
described above, and Claude Code itself says the session in the pane is
`idle`. Herdr's status alone is not enough, because herdr can report a Claude
Code pane that is running a turn as idle. The service asks Claude Code the way
`agentctl inbox watch` does: it runs `claude agents --json`, with the
executable `--claude-bin PATH` names (default `claude`, looked up on `PATH`),
and takes the session whose process has the pane's ID in `HERDR_PANE_ID` in its
environment, the lowest process ID if several do. Each run is killed after 10
seconds, or at once when the service is stopped. Any state other than `idle`,
such as `busy`, counts as working. A Codex or Muse pane is idle when its Herdr
status says so. A pane driven by the generic rules (`--harness unknown`) that
shows agentterm's input frame is idle when the frame reads `idle`, and working
under `working M:SS` or any other label (#852 unknown-tui-bridge). An
agentcloud coordinator is read from its session's own history (`agentcloudctl
history --type run_started,run_finished,user_input,input_applied`), never
from its agentterm pane (#902 cloud-coordinator-reminders). It is working
while a run has started and not finished, waiting while an input journaled
after the last finished run is not applied yet, and idle otherwise. While that
history cannot be read, its state is `unknown`: it is not reminded, and the
service logs that it waits for that reason. Any other
pane, such as one of another TUI driven by the generic rules, is never
reminded, and the service logs once that it waits for that reason, as it does
when Claude Code lists no session in the pane. An idle period begins at
the first check that finds the agent idle and ends at the first that does not.
A request is due once the agent has been idle for DURATION both since its idle
period began and since the request's prompt was typed. Idle time is counted
from the first check that saw it, so a reminder can come up to two scan
intervals, about 20 seconds, later than DURATION after the agent went idle.
Claude Code is asked once in a check, and once more in a check that sends a
reminder, and only while some request may be reminded, no reminder is held off
as described below, herdr reports the pane idle or done, and the service does
not count the agent as working. A run that fails, or that lists no session in
the pane, ends the idle period, and a run that takes longer than 3 seconds
counts but is slow; after either, the checks do not ask Claude Code their first
question again until DURATION has passed, and until then they remind no one and
leave the idle period as it is. Only the question right before a reminder is
always asked.

The service then reads the pane and captures it as a recovery scan does, so a
reply on the screen that no capture has stored yet counts, and that request is
no longer due. That capture can type a routing-error prompt or leave work for
the agent, and Claude Code reports a session busy only some time after text is
typed, so no reminder follows a capture that may have typed or queued
anything. Otherwise the service asks herdr and Claude Code once more and sends
the reminder only if the agent is still idle since the same moment, which
catches a turn the agent started on its own, as when the owner types into the
pane.

Last, right before the reminder is composed, the service reads the end (up to
8 MiB) of the transcript of the Claude Code session that answer named: the
file `<session ID>.jsonl` in any project directory under `projects` in the
session process's `CLAUDE_CONFIG_DIR`, or else under `~/.claude/projects`, the
file `agentctl inbox watch` reads. A request whose reply ID heads a complete
reply block in the agent's ordinary text there, an opening marker line, at
least one nonblank line and the closing marker line, each alone on its line and
outside code fences, is left out of the reminder and never reminded, and the
service logs that once. Such a reply was printed though no read of the pane has
shown it, as when a full-screen Claude Code pane's view is scrolled away from
its end, and the service sends it once the pane shows it; a reminder saying no
reply arrived would make the agent send it a second time. Thinking and tool
calls are not ordinary text. A transcript that cannot be found or read leaves
the reminder as it was, and the service logs the problem.

The reminder is one prompt. For one request it reads:

```text
Chat reply reminder: the chat bridge has received no reply from you to the chat request with reply ID 001 (sent to you 3m ago). A reply written only in your thinking is not delivered: the bridge reads only the ordinary text you print. If you meant to reply, print the reply as ordinary text between two marker lines: an opening line made of the literal prefix `<CHAT_REPLY_`, the reply ID and `>`, and a closing line made of `</CHAT_REPLY_`, the same ID and `>`, each alone on its line and outside code fences. Before you send anything, check whether the bridge already holds a reply: one you printed shortly before this reminder can still be captured just after it was typed. Run this command for each request; a reply it lists reached the bridge, so do not send that reply again:
001: /path/to/agentctl chat sent --bridge-state /path/to/state --request 4f0c…
If a block you already printed is not listed, printing it between the marker lines again is the normal fix; the `agentctl chat reply` command `chat help` gives is only a fallback for a reply the bridge did not capture. If a request needs no reply, you answered it another way, or you are still working on it, ignore this reminder; the bridge sends it only once for each request.
```

It names up to 32 reply IDs, newest first, each with how long ago its prompt
was typed, and counts the rest, whom it reminds too. It spells the marker lines
out in parts, so no row of it is a marker however the terminal wraps it. For
each request it names it prints, on a line of its own, the exact
`agentctl chat sent` command that lists the replies the bridge holds for that
request (`chat sent ID` once agents find the bridge by caller lookup, else
`chat sent --bridge-state DIR --request KEY` with the full key), so the agent can tell a reply the bridge
captured after the reminder was typed from one it never received before
sending anything again; when a command cannot be printed safely, it names the
command in general terms instead. With `--offer-reply-command`, it also prints,
on a line of its own for each request it names, the exact `agentctl chat reply`
command, only as a fallback for a reply the bridge did not capture, after the
check, unless that would make the reminder longer than 16 KiB. Under forced
command-only replies the reminder asks for no marker lines and gives that
command as the way to reply.

The service log records each reply as it arrives, with the reply ID its
request is known by: `chat reply N of request KEY (reply ID ID) was captured
from the coordinator's pane` for a block a capture stored, and ``chat reply for
request KEY was stored by `agentctl chat reply`; sending it`` for one the reply
command stored that the owner loop sends, or ``chat reply for request KEY,
stored by `agentctl chat reply`, was sent by the reply sender`` for one the
reply sender sent first. Together with the reminder lines, the log shows whether a reply
arrived before or after a reminder.

The requests are recorded as reminded in `reply-reminders.json` in the state
directory before the reminder is queued, together with the reminder itself
until the queue has settled it, so neither a crash nor a restart reminds a
request twice, and a reminder that may have been typed is never typed again.
The reminder goes through the agent's queue, under the message ID
`chat-reminder-` followed by 64 hex digits, after the same read before typing
as a routing-error prompt, and with the recipient checks and read-back of any
prompt. Under the agent's lifecycle lock, which every drain by the service,
`agentctl send` and `agentctl drain` also holds, it is not queued at all while
the queue's inbox holds another prompt, since the drain would type that prompt
first and the reminder right after it. It waits for the agent no longer than
`--ready-timeout` or 10 seconds, whichever is shorter, and is never typed into
a working pane, even with `--deliver-while-working`. A reminder Claude Code
never accepts is taken back out of the composer, as `--deliver-while-working`
does for a prompt. A reminder the queue has not typed by then, or that the
queue left in its inbox after any other failure, is taken back out of the queue
before the lifecycle lock is released, so no later drain types it after its
request may have been answered; that step waits up to 2 seconds for the queue's
delivery lock even when the service is being stopped. Its requests are
released, so they can be reminded again. A reminder the queue refuses, as for a
paused agent, or that is not queued, is released the same way.

A reminder taken back out of the queue, or never queued, holds off the next.
The agent is due no reminder until the service has seen it working, by herdr's
status or a screen of the pane, and it has then been idle for a whole DURATION
again; a prompt the service typed is not a sign of work. If the agent is not
seen working, the hold ends after twice DURATION, then four times DURATION for
the next reminder held off in a row, and so on, doubling, but never more than
60 minutes, so an agent that keeps refusing gets a few dozen attempts a day at
most. Claude Code is not asked during a hold. A reminder that reaches the
agent, or the agent seen working, starts the doubling over.

A reminder whose typing began and failed may have been typed, so its requests
stay reminded. If the queue cannot give a reminder back, it stays recorded and
nothing else is composed; each later check, and the next start of `run`, takes
it out first. Until then any drain of the queue can type it, one for a
request's prompt included, even into a working pane with
`--deliver-while-working`, and so can `adv chat tick` or another agentctl sender; a
check then finds it typed and settles it. When `run` starts, before any pass
can type a prompt, it settles a reminder recorded as waiting: one still in the
queue is taken out, and one the queue no longer holds, or holds as typed or
possibly typed, is never typed again. If the queue cannot give it back then,
`run` tries again before its startup recovery pass and at the start of each
round of its loop until it can.

`reply-reminders.json` holds `schema` (`agentctl-chat-reply-reminders/v1`),
`started_at_millis`, `reminded` (each request's `key`, `reply_id` and
`at_millis`), and `pending`, the reminder not yet settled (`message_id`,
`keys`, `prompt`). Each write keeps only reminded requests that the state
still retains and that were reminded within 24 hours, since no other can be
reminded again. When `run` starts with reminders on and the file does not
exist, it creates it and records the time in `started_at_millis`; no request
whose prompt was typed by then is ever reminded, so the requests already
unanswered when reminders are first deployed get none. A run with reminders
off never touches the file. Deleting it reminds no request twice, since the
next check creates a new one with a new start time, but a reminder it recorded
as waiting in the queue is then no longer taken out. If the file cannot be read
or is outside its bounds, no reminder is sent until it is repaired or deleted,
and the log names the file.

The log names each reminded request and its reply ID with what became of the
reminder, as `agentctl: the reply reminder for request KEY (reply ID 001)`
followed by `reached the coordinator`, `had already reached the coordinator`,
`may have reached the coordinator and is not sent again: WHY`,
`was taken back out of the coordinator queue before it was typed, or never
reached it, and its request can be reminded again: WHY`, or `waits in the
coordinator queue, which could not give it back; a later check takes it out:
WHY`, which is logged once for each reason. A reminder taken back during a
check is followed by `agentctl: reply reminders: no other reminder is sent until
the coordinator has been seen working and is idle again, or for Ns if it is not
seen working`. A check that cannot read or write the record, read the request
records, look the pane up, ask Claude Code, or read the pane logs why once, goes
on without reminding, and logs again once that step works. None of these stops `run`; a fault of the
bridge state during the capture before a reminder stops it as in any other
capture.

These rules see only what the service sees. A turn that starts and ends between
two checks while herdr's status and the screen show nothing of it is not seen,
so the idle period it should have ended goes on, and a hold it should have ended
lasts until its retry delay. Idle times and request ages are taken from the wall
clock, so a clock that steps can make a reminder early or late. `chat status`
does not report reminders yet; the log and `reply-reminders.json` do.

## Slack provider

The Slack provider is a subscription plugin and a matching outbound helper,
built from their own source package, with the same
request/reply contract as any other provider: durable cursor, reply IDs,
per-thread replies, the 👀 admission ACK and the ✅ delivery reaction (or the
emoji the configuration chooses instead).

* `agentctl-slack-plugin` is the subscription plugin (manifest name `slack`,
  capability `chat-subscription.slack`). It runs the installed Slack
  command-line client's `slack.conversation tail` for the configured channel and
  turns each `message.created` event into one batch. A periodic rescan of the
  channel's history delivers the messages the tail never carries, such as ones
  with files (see "Messages the event stream never carries").
* `agentctl-slack-outbound` is the `outbound_command`. It posts replies with
  `slack.message send` and adds reactions with `slack.reaction add`, as the
  registered Slack app's bot identity: with `--as=<APP_ID>` when the client
  holds a person's credentials (the default), or with no `--as` when the
  client runs as the app's Crewmate (`--client-identity=crewmate`), which acts
  through its recorded app and refuses `--as`. In that mode the bot identity
  rests on the client's own configuration: a client that in fact holds a
  person's credentials, for example one missing the `--cli-arg` that selects
  the Crewmate, posts as that person, and the helper cannot tell. Without `--app-id` it refuses every request as
  `app_identity_required` (not applied, retryable) and runs nothing. A user ID
  is not accepted as the app id.

The transport sits behind a small interface. The command-line transport is the
only implemented one; `transport: "web_api"` (plugin) or `--transport=web-api`
(helper) selects a placeholder that refuses every operation.

Slack outbound format: `markdown` or `converted`. By default a reply's
Markdown goes to the client as `--markdown` and Slack converts it, which
drops some blank lines, can glue a table under a bullet to its neighbours,
and turns headings into header blocks. The `converted` path instead has
`agentctl-slack-outbound` convert the Markdown itself (lists and task boxes
(`☐`/`☑`) stay as text, block quotes and code fences survive, and a table
becomes an aligned monospace code block, because a native Slack table block
does not come back in the client's text) and post it as `--slack-mrkdwn`,
split at block boundaries under that body's 4,000-byte cap. A message part
with a heading of levels 1 to 3, of at most 150 characters, is posted as
Block Kit blocks as well: each such heading a `header` block, which Slack
draws as a heading and returns as one in a history read's `rich_content`, and
the mrkdwn between them `section` blocks of at most 3,000 characters, with
the mrkdwn (headings as bold lines) as the notification fallback and the
stored text. A deeper or longer heading stays a bold line, and a part whose
blocks would pass 50 is posted as mrkdwn alone. Slack's header block has no
level. On every provider, a reply that opens with a Markdown block (a heading, a
code fence, a quote, a list item or a table row) gets its `[agent_label]`
prefix as a paragraph of its own, so the block stays one. The helper writes the blocks to a new owner-only file in the
temporary directory for the client's `--blocks=file://…`, and deletes it once
the client exits; the warm worker leaves posts with blocks to a new client
run. Select it, in the order that wins: an
`agentctl adv chat publish --slack-format markdown|converted` flag for one
message, which nothing overrides; a `slack_format_by_channel` entry for the
channel; then the bridge's `slack_format` key in its configuration (for
example `"slack_format": "converted"`). `AGENTCTL_SLACK_FORMAT` in the
bridge's environment overrides the value of a configuration key, but selects
nothing by itself: with neither key the wire request names no format, so the
helper's own `--format` (itself overridden by the helper's environment, which
the bridge passes only when `outbound_command.environment` names the
variable) decides, exactly as before. An explicit `markdown` selection names
itself on the wire and overrides a helper configured `converted`. The helper
also accepts `--format=converted` (or `--slack-format=converted`) in its own
arguments, with the environment variable overriding them. Either path can be
selected per bridge while both are evaluated. `agentctl chat status` reports
what the bridge names on the wire: `slack_format` for its default
(`null` when no key selects one, so the helper decides),
`slack_format_by_channel`, `slack_format_source` (`config`, `environment`
when the variable overrides a key, or `helper` when nothing is selected), and
`slack_format_environment_ignored`, true when the variable is set but no key
exists for it to override. The helper's diagnostics log names the path of
each post, without its text.
The dry-run comparison harness is
`cargo run -p chat-subscription-slack --example slack_format_compare -- FILE.md`;
it posts nothing, and its live mode refuses without an explicit test channel
and coordinator approval.

One more converted-path key: `long_markdown_route` (a bridge configuration
boolean, default off). The vendor's `--slack-mrkdwn` flag refuses a body
over 4,000 bytes, so a converted body longer than that splits into several
posts. With `"long_markdown_route": true`, such a body instead posts once
as its original Markdown via `--markdown` (the vendor's 12,000-byte cap;
it splits only above that), while a body at or under 4,000 bytes keeps the
local conversion and its Block Kit headings. Leave it off unless the
vendor's own Markdown rendering has been checked for the deployment: the
local conversion exists because that rendering lost formatting in the
past.

Thread and issue links. Two configuration keys name where links point, and both are
optional: `slack_workspace_url` is the Slack workspace origin (for example
`"slack_workspace_url": "https://acme.slack.com"`), and `issue_url_template` is an
https address holding exactly one `{n}` placeholder (for example
`"issue_url_template": "https://github.com/OWNER/REPO/blob/main/.minibeads/issues/project-{n}.md"`,
or `…/issues/{n}` for a plain issue tracker). With them, a request prompt's header
prints its thread's permalink beside its number, `agentctl chat thread` and the
per-request `reply_alias`/`thread_permalink` fields of `agentctl chat status` name
the same link, and the reply references `:thread:060`, `:email:1846` and
`:issue:658` render as clickable links, as do the emoji forms `🧵060` and
`✉️1846`, with one space allowed before the number (each message's `:email:` number is printed
beside it). Permalinks are built locally from the configured origin, the
channel id and the thread root `ts`; no provider call is made to form one, and a
part that cannot be read forms no link. Plain numbers and bare `#658` are never
rewritten by the reference pass. An unresolvable reference stays as written, plain
text and is reported as a warning by `agentctl chat reply` (captured replies
log it); `thread NNN`, `reply NNN` and `per your NNNN` naming a retained thread
are rewritten to the linked tagged form and reported, and other bare-looking
references are reported only (`chat status` counts them as
`bare_ref_warnings`). Short references for other renderers are published in
`short-refs.json` in the state directory (`agentctl-short-refs/v1`). Without
the keys, numbers stay plain, exactly as before.

On Discord the key is `discord_guild_id`, the server's id (for example
`"discord_guild_id": "1400000000000000900"`; with Developer Mode on, right-click the
server and Copy Server ID). Threads then link to
`https://discord.com/channels/<server>/<thread>` and messages to
`https://discord.com/channels/<server>/<channel or thread>/<message>`, written as
Markdown links, which Discord draws. `short-refs.json` holds the bare Discord ids where
Slack's timestamps stand, and the snapshot publisher offers them in that shape,
a snowflake beside a canonical timestamp under one rule with the sink proof
and the consumer (#3510 discord-short-links); it once demanded Slack's shape
of every entry, so a Discord bridge's snapshots went nowhere.

The bridge's own replies are numbered from the same counter as the messages it
receives: `agentctl chat reply` prints the number as `message` (`:email:NNN`), and
`agentctl chat thread` shows it beside the reply. It links once the reply is posted and
as long as its request is retained. When the bridge's provider has no such key set,
`agentctl chat health` says on its `links:` line which one is missing
(`unlinked_references` in the JSON form); that changes no verdict.

Resource names. The channel is the Slack conversation ID (`C…`). A message is
`C…/messages/<ts>`, a thread is `C…/threads/<root ts>`, and a reaction receipt
is `C…/messages/<ts>/reactions/<name>`. A sender is the Slack user ID (`U…`), so
`allowed_senders` and temporary grants store user IDs. A top-level message starts its own thread; a
reply in a thread routes to the thread root, and the agent's answer is posted
into that thread.

Inbound filtering. Ordinary new messages in `channel_ids`, including
`thread_broadcast`, `file_share` and `me_message`, become requests for permanent
owners and senders with active grants. Eligible messages from other senders,
or excluded by `--ignore-text-prefix`, produce rejection feedback candidates.
The helper verifies the exact author is human before writing that feedback;
stream app and bot annotations alone do not prove authorship. Other subtypes,
non-message events and invalid identities commit as checkpoints without
feedback. The cursor advances in every case. Slack's `&amp;`, `&lt;` and `&gt;`
escapes are undone.

Messages the event stream never carries. The stream does not publish every
message. A message with an attached file never reaches the member's
subscription at all: on 2026-10-21 the owner's queue held no event of any type
for one, while his plain reply in its thread arrived as usual, and over the four
days before 2026-10-24 nine of his messages with screenshots were dropped
outright, text included (#485 chat-file-messages). When a reply arrives in a
thread whose root the stream has not carried, although the root is newer than
the lineage start and than the first message this subscription carried, the
plugin's diagnostics log names the root once, with the reply that revealed it.

The rescan, separate from the tail, delivers them. Every
`rescan_interval_seconds` (90 by default), while the tail is idle and once it
has caught up (it has written a heartbeat, delivered an event or proved a
position, or ten minutes have passed), the plugin lists the channel's top-level
history from the last `rescan_window_seconds` (a day by default) with
its own configured client, as the same member the tail runs as. That listing
is the bridge's alone: an agent never reads against Slack (`#1698`).
`agentctl chat thread` holds retained allowed requests only; `VT="${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}"; "$VT" search`
is the local cache only (no server, token or permalink, not complete
history), and `"$VT" search-server --config PATH` asks the running server
(READ token, permalinks, configured channels only). It also lists the replies of each thread in that history whose newest reply
it has not yet listed, and of each thread the stream carried a reply in during
the last 30 minutes whose root is older than that history, and of each watched
thread (below) whose root is older than that history. A thread whose
newest reply is still inside the 15-second grace period below is left for the
next pass, which lists it whatever its newest reply then is. A thread whose
history row shows that its newest reply, and every reply it gained since its
last listing, were carried by the stream is not listed; it is listed anyway
once its last listing is 10 minutes old, since a deleted reply can make the
count look right. A thread whose row has not changed is not listed again. So
most passes make one history call. A message at least 15 seconds old (younger ones
are left to the stream) that the stream did not carry and the rescan has not
already delivered goes through the same filtering as a stream message (allowed
senders and grants, subtypes, ignored prefixes, the lineage start) and becomes
its own batch. So a file message reaches the agent within about one interval,
two at most. The request's text is the message's text followed by a line saying
it came by the rescan; when the message has files, from either path, a further
note names their IDs with the exact command to download each, for example:

```text
[agentctl] This message has 1 attached file: F0123456789. To view it, download through vibe-talk to a temporary path with:
VT="${VIBE_TALK_BIN:-$HOME/.local/lib/vibe-talk-slack/current/vibe-talk}"; "$VT" file --file-id=F0123456789 --channel-id=C0123456789 --output-path="${TMPDIR:-/tmp}/agentctl-slack-files/"
Each saves ${TMPDIR:-/tmp}/agentctl-slack-files/<file id>-<file name> and prints that path.
```

The command resolves the vibe-talk binary as `$VIBE_TALK_BIN`, else the Slack
instance release under the user home (it is not assumed on `PATH`), and the
command itself finds the server configuration by the documented discovery
candidates, so it runs as printed from any directory. The running server
fetches a file once for authorised readers and caches it in memory; no Slack
client runs per agent, and no Slack credential, signed URL or
`cli_environment` value reaches the agent. The provider payload
also carries `file_ids` and, for a rescued message, `delivered_by: "rescan"`.

A message is delivered once whichever way it comes. The plugin keeps
`slack-rescan-ledger.json` beside `diagnostics_log`: the messages the stream
carried, the messages the rescan delivered, the one rescued batch offered and
not yet acknowledged, and the last cursor the bridge acknowledged. The rescan skips a message the stream carried (even
if it has been edited since, so an edit is never a new request), a stream event
for a message the rescan already delivered commits as a checkpoint, and a
restart offers an unacknowledged rescued batch again, identically, before
anything else, as the host requires after a rollback; waiting for the tail to
catch up keeps a rescued batch from overtaking a stream batch the host needs
again. Any message the stream does carry pulls the next pass to within about
20 seconds, so a file message posted beside ordinary traffic arrives within
seconds. When Slack rate-limits a listing, the pass retries it after the wait Slack
named and, if it still cannot list, schedules the next pass from that wait rather
than backing off exponentially; one thread's failed listing does not discard what
the channel history already found. The rescan never rescues a message created before the ledger began, and
when a subscription resumes from a cursor other than the one the ledger last
recorded (an older plugin moved the bridge on), it rescues nothing created
before that subscription. The ledger records carried messages even while
`rescan_interval_seconds` is 0, so turning the rescan on later offers nothing
the stream already delivered. A rescued batch's cursor is the
cursor before it plus `;rescued:<channel>/<ts>`, and a restart from it resumes
the tail where that earlier cursor does. Without `diagnostics_log` there is no
place for the ledger, so the rescan stays off; `rescan_interval_seconds: 0`
turns it off too. An unacknowledged rescued batch whose cursors match neither
the resume cursor nor the one before it is recorded delivered and not offered
again (a lost rather than a refused message), and the log says so.

Watched threads (#2366) cover a reply that the event stream never publishes
in a thread whose root is older than `rescan_window_seconds`. No history row
shows such a thread, and once the stream has been quiet in it for half an hour
nothing else lists it. On 2026-11-27 a partner member's plain thread reply, posted
a minute after the bridge's own reply in a 38-hour-old thread, never reached the
owner's event topic and arrived 5 h 20 min late, when the stream carried a later
reply in the same thread. So each thread in which an allowed sender's message
reached the bridge, by the stream or by the rescan, stays watched for
`rescan_watch_seconds` (two days by default) after its newest known message,
however old its root. A watched thread whose root the history listing does not
show is listed on every pass while its newest known message is under an hour old,
then at most every 10 minutes, from where it was last listed through. It shares
the pass's thread cap and the host listing budget. A listing raises the newest
known message to the newest message it returned, whoever posted it, so the
bridge's own reply puts a thread back on every pass once a listing sees it. The
plugin keeps the watch in `slack-watched-threads.json` beside `diagnostics_log`:
per thread, the newest known message, the listed-through point and when it was
last listed. Because the file outlives a subscription, the watch survives a
restart and the once-a-minute resubscribes of a bridge whose request store is
full, and a new subscription neither lists a watched thread again before its
back-off nor from the start of the window. While rescued messages still wait to
be offered, a pass lists no watched thread. Each pass that lists one says how
many in its log line, and a message one rescues is logged with how long after it
was posted. `rescan_watch_seconds: 0` turns the watch off.

A pass reads at most 5 history pages of 20 messages, 8 threads of 2 pages each,
and queues at most 32 messages; what it leaves is found by the next pass. It
starts no listing after 60 seconds. While a listing runs the plugin does not
read the tail (events wait in the pipe), so after its first history listing a
pass stops, between listings and while it waits out a rate limit, as soon as a
live event is waiting; the next pass comes on the usual schedule, and what the
stopped pass already found is still delivered.

Every bridge on a host lists as the same person, so their listings count
together against that person's Slack limits (and the client's own limiter).
The bridges therefore share a listing budget, a small state file under the
user's runtime directory (`$XDG_RUNTIME_DIR/agentctl-slack/budget-<id>.json`,
counters only), read and written under a file lock:
`rescan_calls_per_minute` calls a minute (20 by default) across every bridge
with the same `rescan_budget_key` (by default `user`, one budget for all of the
user's bridges; an absolute directory keeps a budget of its own in
`budget.json` there). A pass that would exceed it stops and the next waits for
the next minute. When any bridge's listing is rate-limited, it records a
back-off there (the wait Slack named, at least 30 seconds and at most 5
minutes; 60 seconds when the client names none) and no other bridge of that
budget lists until it ends, nor starts a pass before its usual interval; the
bridge that was limited still retries that listing after Slack's wait, as
below. A budget file that cannot be used refuses nothing, and the pass's log
line says so. Each pass logs how many history and thread listing calls it
made, how many threads it left alone and why, and the budget used this minute.
After a failed listing the next pass
waits twice as long, up to 30 minutes, and a success resets that; a transport
that cannot list stops the rescan for the subscription. The diagnostics log
records each rescued message and each failure. A reply is not found in a
thread whose root is older than the window unless the stream carried a reply
there in the last 30 minutes. Cancelling the subscription during a pass waits
for the listing in progress, at most `cli_timeout_seconds`.

Cursor and recovery. The cursor is `slack1:seq:<n>`, the event stream's
sequence number, or `slack1:since:<unix ms>` before the first event. A restart
resumes the tail with `--catchup=<n>` (or `--since=<seconds>`) and skips events at
or before the saved sequence; a replayed event yields the identical batch. A new
state directory first commits a checkpoint at the start instant (minus
`initial_backfill_seconds`); older messages are never delivered. A tail `GAP`
record, a saved position the stream can no longer replay (an overflow on its
standard error), or a saved cursor that is not a Slack cursor is reported as a
`Gap` at its far side: a `slack1:since:` cursor taken when the gap was seen, so
the host commits it, keeps running and resumes inside the stream's retention
(#2440). The gap's reason says whether the rescan will backfill its window. The
rescan ledger records that far side as `gap_cursor`: a subscription resuming
from it admits messages back to the ledger's start rather than refusing those
created before the time cursor, so the window is filled even across a restart.
After an unknown saved cursor, what was delivered before is unknown, so nothing
from before the gap is backfilled. The tail exiting is a retryable failure, and
the host reconnects from the saved cursor.

Quiet channels. The stream keeps events for about eight hours, and its sequence
counts every event the client receives, while the client passes on only this
channel's messages. So the cursor also moves to a position the tail proves: when
a tail started with `--catchup=<n>` (in the default explicit mode) prints
`Catching up from <n>...`, then `Fetched ... events`, then a subscribe response
whose `seqId` and `requestedPositionSeqId` are equal, not below `n` and not past
`lastIssuedSeqId`, every channel event at or before that position was already
printed. The plugin commits a checkpoint there once it has also read a
`HEARTBEAT` line, which the client writes only after that response, so no event
still in transit on the other pipe can be skipped. Any other output proves
nothing and moves nothing. A tail proves a position only once, after its
catch-up, so when the cursor has not moved for `cursor_refresh_seconds` the
plugin reopens the tail from its committed sequence; the new tail replays
everything after it and proves the head. A `slack1:since:` cursor is never moved
this way, and a tail in the `override` subscription mode is never reopened. If a
reopened tail goes a whole `cursor_refresh_seconds` without proving a position,
the plugin stops reopening until it is restarted (reopening again would only
restart catch-up from the same, older sequence). Should a channel event ever
arrive at or before a proven position without having been delivered, the plugin
reports a `Gap` (at its far side, as above) instead of skipping it. The
diagnostics log records each `cursor refresh` and each proven `position`.

Reaction names. Slack names reactions by shortcode. The helper maps the
bridge's default reactions through the Slack names defined with them, 👀 to
`eyes`, ✅ to `white_check_mark` and ❌ to `x`, and a few other common emoji such as 🤖 to
`robot_face`; a shortcode such as `eyes` or `:eyes:` passes through. An unmapped emoji is
refused as not applied rather than guessed.

Idempotent replies. Slack has no idempotency key for posts. The helper keeps one
small file per operation UUID in `--ledger`: an intent before the post and the
message `ts` after it. Retrying a finished UUID returns the recorded message.
After an uncertain outcome, a retry lists the thread for a message from the app
created after the intent whose text matches, and adopts it. If none is listed,
the outcome stays unknown until `--uncertain-repost-after-seconds` (default
120) have passed, and then the helper posts again. Bodies longer than
`--max-chunk-bytes` (default 11,000; Slack's limit is 12,000) are posted as
consecutive messages in the same thread.

### Client identities: listen as a member, post as the app

The plugin's tail and the outbound helper run separate clients, named
separately: `cli_path` in `backend_configuration` for the tail, and `--cli` in
the helper's arguments. Give them different identities when the app posts
through a Crewmate:

* The tail must run as a human member of the channel. Slack delivers channel
  message events to a member's own event subscription, not to an app's
  Crewmate. Observed on 2026-10-19 (#390 slack-inbound-identity): a tail run
  as the posting app's Crewmate subscribed, reported heartbeats and hourly
  stalls and revivals, and received no event for hours, while the same tail
  run as the owner caught up the waiting message at once. The plugin's
  diagnostics log warns once when the client's standard error names a
  Crewmate, and notes once when a stream has stayed subscribed for 30 minutes
  without any event; in a quiet channel that note is expected and harmless.
* The helper may run as the app's Crewmate. Pass `--client-identity=crewmate`
  so no write passes `--as`, and pass the client's own flag that selects the
  Crewmate with `--cli-arg=ARG` (repeatable; each goes before the subcommand
  on every client run). Or keep the default `--client-identity=user` with a
  client that holds a member's credentials, which every write then redirects
  to the app with `--as=<APP_ID>`.

Either way, permanent owners and active grants decide whose messages are requests, and a
post by the app is never one.

The host runs both clients with a scrubbed environment: the plugin gets only
the variables listed below plus `subscription_environment`, and the helper
only the names in `outbound_command.environment`. A client that obtains a
Crewmate credential from the user's own TLS client certificate needs the
variables that name that certificate and its key. They hold paths, not
secrets, so pass them as `--cli-env=NAME=PATH` to the helper (and in
`cli_environment` for the plugin, if its client needs them too), or set them
in the service's environment and list their names in
`outbound_command.environment` or `subscription_environment`. A client that
cannot find them fails each write as not applied, with the client's own error
in the helper's diagnostics log.

For example, with a client whose `--act-as-crewmate=ID` flag selects the
Crewmate (the flag, the variable names, and the paths here are placeholders
for the client's own):

```json
"backend_configuration": {"schema": "agentctl.slack.v1", "data": {
  "cli_path": "/usr/local/bin/slack-client"
}},
"outbound_command": {
  "executable": "/path/to/agentctl-slack-outbound",
  "arguments": [
    "--cli=/usr/local/bin/slack-client",
    "--client-identity=crewmate",
    "--cli-arg=--act-as-crewmate=1234567890",
    "--cli-env=CLIENT_CERT_PATH=/path/to/user-cert.pem",
    "--cli-env=CLIENT_KEY_PATH=/path/to/user-key.pem",
    "--app-id=A0123456789", "--channel=C0123456789",
    "--ledger=/path/to/state/ledger"
  ],
  "environment": ["HOME", "USER", "LOGNAME", "PATH"],
  "timeout_millis": 30000
}
```

### Plugin settings (`backend_configuration`, schema `agentctl.slack.v1`)

A key this plugin does not know (one a newer plugin reads) is ignored, and the
plugin names it in its diagnostics log each time it starts a subscription; a
known key with an invalid value is refused.

| Key | Default | Meaning |
| --- | --- | --- |
| `cli_path` | required | Absolute path of the Slack command-line client. |
| `transport` | `cli` | `cli`, or `web_api` (refuses; not implemented). |
| `cli_environment` | `{}` | Extra non-secret `NAME: value` pairs set on the client. |
| `cli_timeout_seconds` | 60 | Deadline for one non-streaming client call. |
| `device_id`, `caller`, `subscriber_app_id`, `subscription_mode` | unset | Passed to the tail as `--device-id`, `--caller`, `--app-id`, `--mode`. |
| `tail_heartbeat_seconds`, `tail_stall_timeout_seconds` | unset | Passed as `--heartbeat-interval` and `--stall-timeout`. |
| `heartbeat_interval_seconds` | 30 | Idle heartbeat period towards the host. |
| `cursor_refresh_seconds` | 7200 | Reopen the tail when the sequence cursor has not moved for this long, so a quiet channel's cursor stays inside the stream's retention (see "Cursor and recovery"). 600–21600, or 0 to never reopen. |
| `initial_backfill_seconds` | 0 | A new state directory also delivers messages this many seconds old. |
| `ignore_text_prefixes` | `[]` | Messages starting with one of these are never delivered. |
| `diagnostics_log` | stderr | Private diagnostics file (identifiers and codes only, never message text). The rescan keeps its ledger beside it. |
| `rescan_interval_seconds` | 90 | How often, while the tail is idle, to list recent history for messages the stream did not carry (see "Messages the event stream never carries"). 30–3600, or 0 to never rescan. |
| `rescan_window_seconds` | 86400 | How far back a rescan lists, 600–604800. |
| `rescan_watch_seconds` | 172800 | How long a thread an allowed sender wrote in stays watched after its newest known message, however old its root (see "Messages the event stream never carries"). 3600–604800, or 0 to watch no thread. |
| `rescan_calls_per_minute` | 20 | Listing calls a minute shared by every bridge on this host with the same `rescan_budget_key`, 0–600; 0 is unlimited. |
| `rescan_budget_key` | `user` | Name of the shared listing budget; bridges that list as different people can use different keys. `off` gives this bridge no shared budget. |
| `relay_poll_seconds` | unset | How often to poll only the `relay_channels` history (and threads with new replies) for relay posts the tail never carries: one history listing per relay channel per poll, independent of the rescan, with no settle wait and no grace. Only the relay peers' posts and their thread replies are polled — human posts in a relay channel wait for the stream and the general rescan. 5–60; unset never polls (relay posts wait for the rescan). Every listing spends the shared `rescan_calls_per_minute` budget, and the poll stops once half of it is used, keeping headroom for the general rescan — at 5 s one channel costs about 12 history calls a minute, so several bridges polling one channel want `rescan_calls_per_minute` raised. |

The host clears the plugin environment except `HOME`, `USER`, `LOGNAME`, `PATH`,
`LANG`, `LC_ALL`, `TMPDIR` and `XDG_RUNTIME_DIR`. If the client needs another
variable, name it in `subscription_environment` (values stay in the service
environment) or, for non-secret values, set it in `cli_environment`.

### Helper arguments

| Argument | Default | Meaning |
| --- | --- | --- |
| `--cli=PATH` | required | Absolute path of the Slack command-line client. |
| `--app-id=A…` | none | The posting app. Without it every request is refused. |
| `--channel=C…` | required, repeatable | Conversations the helper may write to. |
| `--ledger=DIR` | required | Private operation ledger directory; its parent must already exist. |
| `--format=markdown\|text` | `markdown` | Body flag: `--markdown=file://-` or `--text=file://-`. |
| `--bot-user-id=U…\|B…` | none | Extra author IDs that identify the app's posts during reconciliation. |
| `--uncertain-repost-after-seconds=N` | 120 | 30–86400. |
| `--timeout-ms=N` | 25000 | 1000–29000 per client call; rejection author lookup, durable intent and reaction write share one deadline. Keep below `timeout_millis`. |
| `--max-chunk-bytes=N` | 11000 | 1000–12000. |
| `--cli-env=NAME=VALUE` | none | Extra non-secret client environment, repeatable. |
| `--client-identity=user\|crewmate` | `user` | `user`: the client holds a person's credentials and every write passes `--as=<APP_ID>`. `crewmate`: the client runs as the app's Crewmate and no write passes `--as`. See "Client identities" above. |
| `--cli-arg=ARG` | none | An argument placed before the subcommand on every client run, such as the client's flag that selects a Crewmate; repeatable, at most 16, each nonempty and on one line. |
| `--diagnostics-log=PATH` | stderr | Private diagnostics file. |
| `--transport=cli\|web-api` | `cli` | `web-api` refuses every request. |
| `--warm-socket=PATH` | none | Use the warm worker listening at this absolute path (at most 107 bytes); see below. |
| `--role=helper\|warm-worker` | `helper` | `warm-worker` runs the long-lived warm worker instead of answering one request. |
| `--warm-max-spares=N` | 2 | Warm worker only: 1–8 spare clients held at once. |
| `--warm-ttl-seconds=N` | 300 | Warm worker only: 1–3600; an unused spare is killed after this long. |

The Slack app must be invited to the channel and needs permission to post and
react (`chat:write`, `reactions:write`) and, for reconciling uncertain posts,
to read the channel's history (`groups:history` for a private channel). Without
history access an uncertain post is simply re-posted after the window.

### Warm worker (optional)

Each helper run starts the Slack command-line client once per operation, and
most of a post's time is the client starting up: measured on one host, a post
took 1.2 to 2.2 seconds, of which about a second passed before the client read
its body. The client cannot serve several operations from one process, so the
helper cannot keep one. The warm worker instead starts the client's post for a
thread before the reply exists and holds it, waiting for the body on its
standard input; a reply through it skips the start-up. Measured against the
same channel on that host, replies posted through it took 0.93 to 1.05 seconds
from request to receipt, against 1.88 to 2.17 seconds for the helper's own
client run.

Run the worker as its own long-lived service with the helper's arguments
(including `--client-identity` and every `--cli-arg`; a worker whose identity
or client arguments differ from the helper's holds no spare for it) plus
`--role=warm-worker` and `--warm-socket=PATH`, and add the same
`--warm-socket=PATH` to the helper's arguments. When the helper adds a
reaction to a message (normally the 👀 acknowledgement, at admission), it first
asks the worker to start a spare for a reply in that message's thread. When it
posts a reply into a thread, it asks the worker to post it through the spare
for exactly that app, client, format, channel and thread. The worker writes the
reply to the spare only after it has answered that it holds one and the helper
has confirmed, so until then the helper knows nothing was posted: if there is
no spare, no worker is running, or the worker does not answer within 2 seconds
(a stopped or hung worker), the helper posts with its own client run, as it
does without a worker. After the helper confirms, a failure the worker proves
was not applied is retried that way if it is retryable, is not a rate limit,
and came within 4 seconds. Any other failure, including an answer lost after
the confirmation, keeps an unknown outcome, so the ledger above decides, and a
fallback never posts a reply twice. A reply to a message inside a thread goes to the
thread root, which has no spare, so it takes the helper's own run, and the spare
started for the message expires unused.

A spare not used within `--warm-ttl-seconds` is killed, as is the oldest when
`--warm-max-spares` are held; a killed spare posts nothing, because it dies
before its input closes and the client refuses an empty body. Spares die with
the worker. Each spare costs what one waiting client costs: on the measured
host about 330 to 390 MB resident (215 to 275 MB private) and 0.5% of one core,
for at most the time to live; the worker itself waits in `accept` and on a
condition variable and costs nothing while idle. The worker holds
`PATH.lock` exclusively, so a second worker for the same socket exits with
status 1; a worker whose arguments are invalid exits with status 2.

```ini
# ~/.config/systemd/user/agentctl-slack-warm.service (example)
[Service]
ExecStart=/path/to/agentctl-slack-outbound --role=warm-worker \
  --warm-socket=/path/to/state/warm.sock --cli=/path/to/slack-client \
  --app-id=A0123456789 --channel=C0123456789 --ledger=/path/to/state/ledger \
  --diagnostics-log=/path/to/state/logs/warm.log
Restart=on-failure
```

### A second bridge for one test agent

Run the Slack bridge as its own process with its own plugin home, registry,
state directory and agent. It shares nothing with an existing bridge service:
do not reuse that service's state directory, registry, plugin home or unit.
The paths below are examples under one private root.

```sh
ROOT="$HOME/.local/state/agentctl-slack-test"
CLIENT=/path/to/slack-client          # the installed Slack command-line client
AGENTCTL=/path/to/agentctl            # a pinned agentctl build
install -m 0700 -d "$ROOT" "$ROOT/home" "$ROOT/home/plugins" \
  "$ROOT/home/plugins/slack" "$ROOT/registry" "$ROOT/ledger" "$ROOT/logs"

# Install both executables and the plugin manifest from the provider's build.
BUILD=/path/to/provider/build         # holds the two executables and manifest.json
install -m 0500 "$BUILD/agentctl-slack-plugin" "$ROOT/home/plugins/slack/"
install -m 0400 "$BUILD/manifest.json" "$ROOT/home/plugins/slack/"
HELPER_DIR="$HOME/.local/libexec/agentctl-slack-outbound-$(sha256sum \
  "$BUILD/agentctl-slack-outbound" | cut -c1-12)"
install -m 0700 -d "$HELPER_DIR"
install -m 0500 "$BUILD/agentctl-slack-outbound" "$HELPER_DIR/"

# Start the one test agent in its own Herdr tab, registered only in this registry.
"$AGENTCTL" --registry "$ROOT/registry" start slack-test --harness claude --cwd /work/scratch
```

Write `$ROOT/chat.json` (mode `0600`), replacing the placeholders:

```json
{
  "subscription_plugin": "slack",
  "channel_ids": ["C0123456789"],
  "allowed_senders": ["U0OWNER0000"],
  "agent_name": "slack-test",
  "agent_label": "slack-test",
  "outbound_enabled": true,
  "backend_configuration": {
    "schema": "agentctl.slack.v1",
    "data": {
      "cli_path": "/path/to/slack-client",
      "diagnostics_log": "/home/USER/.local/state/agentctl-slack-test/logs/plugin.log"
    }
  },
  "outbound_command": {
    "executable": "/home/USER/.local/libexec/agentctl-slack-outbound-HASH/agentctl-slack-outbound",
    "arguments": [
      "--cli=/path/to/slack-client",
      "--app-id=A0APPID0000",
      "--channel=C0123456789",
      "--ledger=/home/USER/.local/state/agentctl-slack-test/ledger",
      "--diagnostics-log=/home/USER/.local/state/agentctl-slack-test/logs/helper.log"
    ],
    "environment": ["HOME", "USER", "LOGNAME", "PATH"],
    "timeout_millis": 30000
  }
}
```

Then initialize and run the bridge, with `AGENTCTL_HOME` pointing at the private
plugin home:

```sh
chmod 600 "$ROOT/chat.json"
AGENTCTL_HOME="$ROOT/home" "$AGENTCTL" --registry "$ROOT/registry" \
  adv chat init --config "$ROOT/chat.json" --bridge-state "$ROOT/bridge"
AGENTCTL_HOME="$ROOT/home" "$AGENTCTL" --registry "$ROOT/registry" \
  adv chat run --bridge-state "$ROOT/bridge" 2>>"$ROOT/logs/bridge.log"
```

Run `adv chat run` in its own terminal or as its own user unit; a unit that should
keep the bridge up needs `Restart=on-failure`, an absolute `--herdr-bin`, and
`RestartPreventExitStatus=78` (see "Service management"). Post a message in the
channel as an allowed sender: the bridge reacts with 👀 once the request is
admitted, types the prompt into the `slack-test` pane and adds ✅ once that
delivery is verified, and posts the agent's reply into the message's thread as
the app. `chat status --bridge-state "$ROOT/bridge"` and the two diagnostics
logs show each step. To stop the test, stop `adv chat run`, then the agent; delete
`$ROOT` only after both have exited.

## Repointing a running bridge

`adv chat repoint` points a running bridge at another agent without restarting it:
the chat subscription stays connected and nothing admitted is lost. Use it when
the agent the bridge types into has moved to another Herdr tab or been replaced,
or to hand a channel to another coordinator. Any local agent of the same user
can run it, so an owner who has lost contact with a coordinator can ask any
other agent to repoint the bridge; the state directory's file permissions are
the only authority.

```sh
agentctl --registry ~/project/.agentctl adv chat repoint \
  --bridge-state ~/.local/state/agentctl/project-chat --agent coord2
```

The command first checks the target against `--registry`: the agent must be
registered, and either be a pane agent whose pane is alive and shows a harness
Herdr recognizes, or a headless agent whose wrapper answers. `--pane ID` also
requires the agent to be in that pane; to move an agent's registration to a new
pane, `agentctl adopt` it first. A refused target changes nothing and exits 1.

The request is recorded in `target.json` in the state directory, with who asked
(the calling agent's name, or the harness process or user) and when, and the
running `adv chat run` is woken through its `.wake.sock`. The service applies it
after the pass it is in, when no prompt is being typed, and starts its next pass
on the new agent; the provider worker and the reaction workers keep running.
With no `adv chat run` holding the state, the command applies the request itself. A
service whose wake socket cannot be reached (outbound replies off) applies it at
its next reconciliation, and a service that starts with a request waiting
applies it before it types anything. A newer request supersedes one not yet
applied. The request is applied even when the previous agent's pane is gone:
the service applies it before each pass starts, after any failure, and, if it
had to exit, as soon as it starts again, before it checks its agent. The reply
reminder and stale-composer settings stay as `adv chat run` chose them at startup.
A bridge built before `repoint` existed ignores the request:
the command exits 75 after `--wait`, `adv chat health` reports the repoint as not
applied, and the service applies it once it is restarted on a newer build.

Applying a request settles each request whose prompt has not reached the
previous agent. A request whose delivery never started moves to the new agent
at once, even when the previous agent is no longer registered. For the others
the previous agent's queue decides, a headless agent's included:

- a prompt it never held, or set aside untyped, moves to the new agent;
- a prompt waiting in its inbox is taken back out and moves too;
- a prompt it has already typed is recorded as delivered and stays there;
- a prompt it may be typing, or whose queue entry cannot be read (as when the
  previous agent's registration is gone), is marked `delivery_uncertain` and
  listed. It is never typed into the new agent as well, and never dropped:
  settle it as any uncertain request.

Requests the previous agent received and has not answered are listed as
`awaiting_reply_from_previous`. The bridge no longer reads that agent's screen,
but the agent can still answer them with `agentctl chat reply`, and the new
agent is never reminded of them. `agent_name` in `bridge.json` is rewritten, so
a later restart keeps the new target, and a notice such as
`[agentctl chat bridge] NOTICE: now typing into coord2 (pane w1:p4), was coordinator; repointed
by cl-ops. 2 waiting request(s) moved` is posted as a new message in the
bridge's first channel.

The command prints one JSON object: the `request`, whether a service was
running and woken, `applied`, and once applied the `outcome` (`moved`,
`delivered_to_previous`, `awaiting_reply_from_previous`, `uncertain` with each
reason, `pane_id`, `applied_by`) and its `summary`. It waits up to `--wait`
seconds (default 30) for a running service, and applies the request itself if
the service exits meanwhile; when the wait passes it exits 75 and the request
stays recorded for the service, which `adv chat health` reports until it is
applied. `chat status` reports the request not
yet applied and the latest outcome under `repoint`, and `target.json` keeps the
last 16 outcomes.

## Checking a bridge: health and latency

`adv chat health` says in one line whether a bridge works, then why:

```sh
agentctl --registry ~/project/.agentctl adv chat health \
  --bridge-state ~/.local/state/agentctl/project-chat
```

```text
chat health: OK: typing into coordinator in pane w1:p4; last request admitted 3.2 min ago
service: running, process 4242 (/opt/agentctl --registry ... chat run --bridge-state ...)
channel C0123456789: served by this bridge
event stream: last item 2026-10-29T12:31:10Z (0.3 min ago); checkpoint written ...; cursor saved
target: coordinator in pane w1:p4 (claude, idle)
last admitted: 2026-10-29T12:28:02Z (3.2 min ago)
last delivered: 2026-10-29T12:28:03Z (3.2 min ago)
last reply sent: 2026-10-29T12:28:40Z (2.6 min ago)
requests: 41 retained; 0 stalled; 0 uncertain; 1 delivered and unanswered; 0 unsent repl(ies)
last repoint: coord-old -> coordinator by ops-agent, 2026-10-28T19:02:11Z (17.4 h ago)
```

The verdict is `OK`, `DEGRADED` or `DOWN`, followed by every problem found.
It is `DOWN` when no `adv chat run` holds the state (its runner lock, as
`/proc/locks` lists it; `/proc/locks` leaves out a lock whose holder is in a
PID namespace the reader cannot see, as from a sandboxed shell with its own
`/proc`, so when it lists no holder `adv chat health` also tries a shared lock on
the lease without waiting and releases it at once, and a refused try reports
the service as running with its process not visible), the request store is
full and new messages are held (#2338), another bridge holds one of its channels, the event
stream stopped on a gap mixed with other events or a boundary mismatch, or the target agent is not
registered, its pane is not alive, or Herdr detects no harness there. It is
`DEGRADED` when the event stream has delivered nothing, not even a heartbeat,
for `--stale-after` (default 5 minutes; the Slack provider sends a heartbeat
every 30 seconds while idle), the subscription or send path is down, a provider
gap's window is still being reconciled from history (#2440), the owner
loop is failing, requests are stalled untyped or have uncertain delivery, a
reply was retried 20 or more times or will never be sent, the request store
is 90% full, the owner rescan has been held back by the host listing budget
for over 30 minutes without a pass that made a listing call (back-offs between
passes that list are not one hold), a captured reply is
still unsent after 10 minutes (one held back after a restart is reported as
held instead), a reply has been paced more than 30 s or a thread's replies look like a loop, a restart held replies
back as stale, a repoint is not applied yet, the target's record names no native session and its
transcript was discovered or not found at all (the line names the transcript
read, or says replies come only from the screen, and how the conversation gets
bound), or the target's transcript holds reply blocks the bridge never captured. Each uncertain request is listed with its reason,
and each retry loop with its attempt count and last failure code. The running
service touches `provider-alive` in the state directory, at most every 5
seconds, whenever its provider subscription delivers anything; a service built
before this record shows the last item as unknown and is never called stale.
It is `STALLED` when the service runs but its owner loop has not turned for
its `--stall-restart-after` bound (default 5 minutes): the loop rewrites
`owner-loop-alive` in the state directory as it turns, and a service built
before this record is never called stalled. A stalled `adv chat run` stops itself
with exit status 70 so that its unit starts it again; every blocking step of
a round is bounded well below the bound (a delivery waits at most 5 seconds
for the coordinator's locks and ends `--ready-timeout` plus 30 seconds after
it starts, leaving the request pending for the next pass). Its log line says
where the loop was: in which named step and for how long, or, between steps,
which step finished last and how long before, so a stall names its cause.
The target is looked up in the registry the bridge itself runs with: the
running service's `--registry`, else the registry `adv chat run` recorded for the
state in the bridge index, else the command's own `--registry`. A registry that
differs from the command's is named on a line of its own, so running `adv chat
health` from another project no longer reports a working bridge as down; when
the bridge's registry cannot be read there, a target the command's registry
does not know is reported as a DEGRADED registry mismatch, not DOWN.
`--json` prints the whole report (schema `agentctl-chat-health/v1`). The
command writes nothing and never contacts the chat provider. Exit status: 0 OK,
3 DEGRADED, 1 DOWN or STALLED, so a timer or another agent can act on it; when
a bridge is up but typing into a dead pane, `adv chat repoint` fixes it without a
restart.

A reply is never held back for its age (#2420, owner decision: warning at
most, never delay). A reply sent `--hold-replies-older-than` or longer after it
was captured (default 15m; `0` or `off` never tags) goes out with a paragraph
of its own above it, `[late reply: written 4h ago, sent only now]`, as after a
restart; the stored reply keeps the agent's own text. Replies that an older
build held in `held-replies.json` are released when `adv chat run` starts, so
they go out tagged too. `adv chat held` still lists any held reply, oldest
first, as `KEY/ORDINAL` with when each was captured, why it is held and its
first 300 characters (`--json`: schema `agentctl-chat-held/v1`, whole texts);
`adv chat held --send KEY/ORDINAL` takes the hold off so the service sends the
reply, and `adv chat held --drop KEY/ORDINAL` marks it never to be sent,
so the request's later replies go out. To change a held reply, drop it and send
the new text with `chat reply`. Either wakes a running service. A reply that
comes after a held one in the same request waits behind it, in order; replies
captured after the start are never held. `chat status` and `adv chat health` list
the held replies.

`adv chat latency` reports how long each request took to reach each stage, from
the bridge's own records, since chat providers such as Slack record no time on
a reaction:

```sh
agentctl adv chat latency --bridge-state ~/.local/state/agentctl/project-chat --since 2h
```

```text
chat latency: 3 request(s) admitted since 2026-10-29T10:30:00Z, from the bridge's records (seconds; ...)
stage                                          n      p50      p90      p99      max
posted -> admitted                             3      0.7      1.7      1.7      1.7
admitted -> acknowledged (1st reaction)        3      2.0      2.1      2.1      2.1
admitted -> delivered (2nd reaction)           2      0.8     20.6     20.6     20.6
delivered -> first reply sent                  2      4.3      4.7      4.7      4.7
posted -> first reply sent                     3      8.7     25.6     25.6     25.6
```

Posted is the provider's message time; admitted is when the bridge stored the
request; acknowledged is when the first reaction was confirmed added; delivered
is when the prompt was verified typed into the agent, or a headless model
started it, which is when the second reaction is queued; the last is when the
provider accepted the first reply. A request that has not reached a stage is
left out of that stage's row, and a request whose message time cannot be read
counts its total from admission. Percentiles are nearest-rank. The table is
followed by the newest `--last` requests (default 20), one row each. `--since`
takes a duration back from now (`30m`, `2h`, `7d`) or an RFC 3339 time, and
`--json` prints every request with times in Unix milliseconds (schema
`agentctl-chat-latency/v1`). Only requests the bridge retains are counted;
`chat close` retires a request with its times.

### Binding health

`adv chat health` is the service verdict and `adv chat bindings NAME` is one
agent's bind guard. `adv chat binding-health` is the bridge-centred read
model a display or repair tool uses (#3056 chat-binding-health):

```sh
agentctl --registry ~/project/.agentctl adv chat binding-health \
  --bridge-state ~/.local/state/agentctl/project-chat --json
```

The command computes the document fresh, writes nothing, and contacts
neither Herdr nor the provider. A running bridge publishes the same
document atomically as `binding-health.json` in its state directory,
as it already publishes `short-refs.json`. Its owner loop recomputes
every 10 seconds of loop progress, writes when the revision changed,
and rewrites at the first check 30 seconds or more after its last write.
A reader's stale bound must exceed that heartbeat plus a check and a
round. The publisher only tries the state lock, so a bind or admission
batch holding it defers a check and never delays the loop. Rounds,
failure backoff, and the point before each pass all check, so a target
that fails before its first round still publishes. A bridge refused before
the loop, and a bounded `adv chat tick`, publish nothing. A round can block
in delivery, so the bounds are loop progress, not wall time: a stalled
loop lets `as_of_millis` go stale, and that staleness is itself the
signal. No separate thread freshens the file. The file route serves a
reader that can configure local bridge files; a reader on another host
needs its own authenticated push, which this is not. A sink that names
`binding.changed` gets a publisher wake after a changed revision is
written (see "Event sinks" above). The wake carries no rows. A reader
that knows it rereads this file, and poll stays the truth where a wake is lost, the
bridge is down, or the loop is stuck.

The document (schema `agentctl-chat-binding-health/v1`, times in Unix
milliseconds) carries `as_of_millis`, a `revision` hash of every other
published fact, channel ids, registry status, the bridge target's
record health and lifecycle, pending and last actual repoint agents
and time, and request counts. The revision excludes `as_of_millis`
itself, so a heartbeat with the same facts keeps it; it does not
exclude the facts read at that time. Undelivered is not delivered and
not settled. Stalled follows `adv chat health`: undelivered, not
uncertain, and admitted 60 seconds ago or more, so a request crossing
the stalled bound changes the revision with no durable write in
between, and the next check publishes that fact. Uncertain is
unsettled `delivery_uncertain` at any age. A
refused or same-agent repoint outcome is never the last repoint.

Rows are one current row per channel and thread: the active row, else
the last ended row in file order. Duplicate active rows and a state this
build does not know are stable-coded anomalies with no row. A duplicate
identity tuple is always an anomaly, and suppresses the row only when
the current row itself is duplicated. Each row names its hashed
`binding_id`, channel, thread,
and root, state, stored agent, the `sha256:` generation marker or null,
opened and ended times, a closed ended-reason code, the superseding
thread, a pending notice, resolution, health, the route admission
would choose from durable state, and that thread's undelivered count
and oldest admission. A row counts every retained request in its thread,
whatever agent it was admitted for. Row counts need not sum to the bridge
count, because unbound and anomalous threads hold requests too.

Token resolution stays in agentctl. A nonempty token resolves only by
current or former token, in the order admission picks, never by a reused
name. Missing needs a complete registry read: a corrupt record makes
the read `partial` and an unmatched token `unknown`, and an absent or
unreadable registry is `unavailable`, never an empty fleet, leaving
every token row unknown. An empty-token row needs no registry: it is
name-only and, while active, `unconfirmed` even when the registry is
unavailable, with no holder or lifecycle claimed then, and routes by
its stored name as admission does. An active token a complete empty
registry cannot answer also keeps the stored name, because admission
with no snapshot agents does; a missing token beside other records,
and every ended row,
routes to the bridge target. The route is the permanent-owner case: a
granted sender always goes to the target, outbound off routes no
binding, and an unconfigured or relay channel routes unknown. It is
what the rules would choose, not a promise that a down bridge delivers
anything.

The bridge target is a configured name, not a token. A registered name
reads its own record and is never followed, readable or not, so a
corrupt target record is `unknown`. A name that is not registered
follows its live rename alias read-only. This is the kept old name
`adv chat run` and `adv chat health` resolve, so a bridge they serve is not
called missing here. The chain is judged at `as_of_millis`, under the
same bound. It must be unexpired, keep one generation token, and end
at a readable record whose current token that is. A former token is a
replaced or revived generation and proves nothing. Target health and
lifecycle then come from that record. `target.agent_name` and every
route stay the configured name, and v1 carries no current target name,
so a display shows the alias and does not call the bridge broken. The
read prunes nothing, as the resolving walk prunes an expired alias,
and takes no registry lock. An expired or broken alias keeps `missing`
on a complete registry read and `unknown` on a partial or unavailable
one. A partial read that can read the end record still proves it, and
one that cannot stays `unknown`. An alias expiring changes the
revision at the next check, with no durable write in between.

Health is durable record state, not proved pane liveness. `running`
means the record says `running` or `starting`; every other lifecycle,
known or future, is `not_running` with the raw word beside it. Say
"bound, record running", never "connected", without a probe.
Thread-pinned under #2950 agentctl-tab-ordering-policy is not a synonym
for healthy: tab order keeps reading active bindings directly, with no
lifecycle filter, so a not-running or name-only agent can still pin a
tab, and a stale display file never moves one. This command changes no
routing, tab order, or alert policy.

No raw token appears even with `--show-tokens`. No path, request key,
message text, error, actor, pane, or free-form ended reason appears at
all. Endings now also record an advisory `ended_at_millis` in the same
atomic bindings write, in both editions that end a binding, and a
replacement records `superseded_by_thread_id`. Legacy rows keep null, an
older writer can drop the fields, and no routing or guard reads them.
`replaced_by` stays
notice-owed state and is still cleared after its notice. An unreadable
bindings file, repoint, or request record fails the command and never
replaces a good published snapshot with a false empty one. Registry
trouble and broken bindings are data. Exit status: 0 whenever a
document is produced, 1 when the bridge state cannot be read, 2 for a
usage error. The registry is `--registry`, as for `adv chat bindings`; pass
it when reading another project's bridge. The chat commands are the
Rust edition's. The Python edition guards its rename against these
bindings and stamps the same advisory ended time.

### Repairing one broken thread

`adv chat rebind-thread` (#3058 chat-rebind-thread) moves one existing
thread to a live agent without moving the bridge. Use it when that
thread's bound agent is missing, stopped, renamed, name-only, or
ended, or when the thread was never bound. `adv chat open-thread` still
makes a new thread, and `adv chat repoint` is still the right tool when
the bridge target itself, or every unbound request, must move. The
repair sequence is binding health, a dry run, the apply, then fresh
binding health:

```sh
agentctl --registry ~/project/.agentctl adv chat binding-health \
  --bridge-state ~/.local/state/agentctl/project-chat
agentctl --registry ~/project/.agentctl adv chat rebind-thread \
  --bridge-state ~/.local/state/agentctl/project-chat \
  --thread spaces/example/threads/abc --agent lane --dry-run
agentctl --registry ~/project/.agentctl adv chat rebind-thread \
  --bridge-state ~/.local/state/agentctl/project-chat \
  --thread spaces/example/threads/abc --agent lane
agentctl --registry ~/project/.agentctl adv chat binding-health \
  --bridge-state ~/.local/state/agentctl/project-chat
```

A dry run writes no logical bridge or queue state, and withdraws,
wakes, and posts nothing. Its request classes are predictions when
read: a queued prompt is `would_try_to_move`, never moved. An apply
rechecks every fact, so a dry plan is never authority.

The thread must be in a configured non-relay channel with outbound
enabled. No helper is required, because the thread notice is durable
and stays pending until one can post it. `--channel-id` and
`--root-message-id` are optional checked names. Without
`--channel-id`, one unique row, retained request, or configured
`<channel>/threads/` match must name the channel. A thread with no
row needs a retained request as bridge evidence: an operator may not
assert an unproved canonical thread. Its root is then the canonical
`<channel>/messages/<id>`, or a `--root-message-id` naming that root
or a retained message in the thread. An existing row keeps its exact
root. Duplicate active or duplicated rows, an unknown row state, a
pending repoint or conflicting rebind, a rename journal, and a
partial or unavailable registry refuse or defer with no flip. One
pending bridge operation stands at a time, so a repoint beside a
pending rebind refuses too.

The new agent follows `open-thread` rules. It must be registered and
record-running or starting, not pane-proved, so a dead pane under a
running record can be bound; say "bound, record running", as for
binding health. This thread's own row never blocks. A caller not
proved to be the owner at a terminal refuses beside the agent's other
active thread in this bridge. A proved owner terminal replaces those
rows with notices, one live direct thread per agent. Rebinding to the
same agent is a real rebind, not a no-op, and settles fallback work.
The old active row ends with reason `rebound` and a new row is
appended; no row is mutated into the new agent. One durable thread
notice and one parent notice for the new binding are queued. The chat
command moves no tab; tab pinning (#2950
agentctl-tab-ordering-policy) may repin at its next pass.

An apply records one durable operation in `rebind.json` and wakes the
running service. Only the service between owner-loop passes, a tick
or startup holding the runner lease, or the command itself holding
that lease when no service runs applies it, so no prompt is being
typed while the binding flips. The applier rechecks every fact and
journals the exact retained requests of the thread in the same
state-lock hold that ends the old row and appends the new one, and
then settles only those journaled requests. A crash after the flip
leaves the journal prepared, and every typing pass is held until that
journal finishes, so this bridge never types a journaled prompt into
its old queue meanwhile. The same arguments join a pending operation,
and a crash rerun finishes the same journal with no second notice. A
rerun after completion is a new operation.

Only that thread's retained permanent-owner requests settle, across
every historical queue, raw and `/goal` work included:

- never-queued work moves to the new agent;
- queued work moves only when it is taken back provably;
- work already in the new queue is adopted;
- typed work stays delivered where it was typed;
- uncertain or unreadable work stays uncertain and is listed.

Granted-sender, settled, answered, and closed work stays. Uncertain
work keeps the bridge's existing 30-minute resolver, which may later
return a still-queued prompt to its old queue. Nothing typed or
uncertain is typed again or dropped by the rebind.

The command prints one JSON object (schema
`agentctl-chat-rebind-thread/v1`): status, operation, channel,
thread, root, the old stored and current agents and their resolution,
the new agent and row, replaced threads, true counts and bounded
entries per request class, notice states, and the service wake. No
token, message text, or sender appears. `--wait SECONDS` bounds how
long the command waits for a running service to apply the operation
(1-600, 30 by default; ignored with `--dry-run`). Exit status: 0 for
a valid dry plan or an applied rebind, 1 for a refusal or unreadable
durable state, 75 while the recorded operation stays pending within
`--wait`, and 2 for a usage error. The chat commands are the Rust
edition's.

### Stranded requests

`adv chat stranded` lists the requests a bridge holds untyped past a bound, each
with what the agent registry says about the agent it is for:

```sh
agentctl --registry ~/project/.agentctl adv chat stranded \
  --bridge-state ~/.local/state/agentctl/project-chat
```

```text
chat stranded: 1 stranded request(s) in /home/me/.local/state/agentctl/project-chat (registry /home/me/project/.agentctl; bound 30.0 min; Fri 12-04 9:12 AM ET; read without locks, so a moment may separate its parts)
- 3f2a9c1e8b7d (reply id 014) :email:1207, submitting, admitted Thu 12-03 8:41 AM ET (24.5 h ago)
  thread: 1764770460.123456
  for: lane-old (generation 176450000012)
  registry: lane-old was renamed to lane-new (the same generation, the same queue)
  queue of lane-new (running): absent
  last error: unknown agent "lane-old"; use list to inspect the registry
  message: "can you rerun the failing shard and tell me which test it was"
```

A request is stranded when its prompt still waits to be typed (`pending` or
`submitting`, and not settled), it was admitted `--older-than` ago or longer
(default `30m`), and its last attempt does not say it waits only because its
agent is busy, the case the owner alarm also leaves alone. A request with no
attempt recorded at all past the bound is listed.

The agent a request is for is the bound thread's agent and the generation token
recorded when the request was admitted, or, for an ordinary request, the
bridge's own target. The registry line classifies it:

- `same`: the agent of that name is the recorded generation;
- `renamed`: the recorded generation is registered under another name, so
  its queue moved with it;
- `revived`: the recorded generation was revived into a registered successor,
  followed through `revived_from` and archived generations; the successor
  has a new queue, and the old one is in the archive;
- `name-reused`: the name belongs to a different generation, and both tokens
  are shown;
- `gone`: no registered agent answers to the recorded generation;
- `ambiguous`: more than one does;
- `journal-wait`: a rename or revive involving the agent is incomplete;
- `untracked`: no generation was recorded, so the request is delivered by name,
  and the line says whether the name is registered or a live alias of
  another name.

The queue lines give each entry for the prompt (its `chat-KEY` identifier) in
the registered queue it resolves to and in the archived queues of its
generation: `absent`, `pending`, `inflight`, `processed`, `failed` or
`cancelled`. A headless or agentcloud agent keeps no queue directory, so its
line says it was not read. `--all` also lists the waiting requests that are not
stranded, and the uncertain ones not settled. `--json` prints one document
(schema `agentctl-chat-stranded/v1`). The exit status is 0 when nothing is
stranded, 3 when something is, and 1 when the requests cannot be listed or the
listing is incomplete. A record the listing cannot judge makes it incomplete, and
its first lines name the record: one it cannot read (or one larger than 8 MiB),
one with a phase it does not know, or a waiting one with no admission time. A
`--registry` that does not exist does too. Text taken from records and the
registry is printed on one line, with control and direction characters written
as `\u{hex}`, so a record cannot move the cursor or forge a line. A definition
request is the one record whose message the listing won't quote at all: its
excerpt is the bridge's synthetic summary, or one fixed line when the saved
envelope doesn't carry a usable id and term count, because the human line
beside its fence is bot text nobody validated.

It only reads, so it is safe to run on another team's bridge, while that bridge
runs, with any agentctl build. It never opens the bridge state the way the
bridge does, which recovers and writes. It reads request records field by
field, so a record from an older or newer build lists. It uses no agent lock
and no alias lookup (that lookup removes expired aliases), and takes no lock at
all. Each file is read whole; the listing as a whole may be a moment out of
date. Agents are looked up in `--registry`. When the state lives under another
registry's `bridges/` directory, a note says which registry to pass.

### Retiring a waiting request

`adv chat retire` writes off one request whose prompt still waits (`pending` or
`submitting`), with a durable note, and tells the owner, never typing it. It is
the way out for a request `adv chat stranded` lists that will not be delivered, for
example one admitted for an agent that has since been renamed or revived:

```sh
agentctl --registry ~/project/.agentctl adv chat retire KEY \
  --bridge-state ~/.local/state/agentctl/project-chat \
  --reason "the owner asked again in a new message"
```

The bridge must be stopped. The command takes the bridge's runner lease and
holds it throughout, so no delivery pass runs between its checks and its write,
and it refuses while an `adv chat run` holds the lease. The bridge's owner stops it,
retires, and starts it again; messages that arrive meanwhile are admitted when
it starts. KEY is the request key or its reply ID.

It looks at every registered queue that could still type the prompt: the
agent the request resolves to by its generation token (through a rename or a
revive, or every candidate when that is ambiguous), and the agent the bridge
would deliver to today by the recorded name or a live alias of it, since a
bridge delivers by the recorded name. The archived queues of that generation
and its revive chain are read too. Since 0.24.0 that reach is wider than
the old display resolution, and retire shares the derivation with
deregister: it may now refuse a prompt as typed, demand `--force`, or
tombstone a queue it previously did not see. Unreadable registry,
archive, or journal evidence is an unknown queue row rather than
absence, archived headless, cloud, and single-file rows are unknown
too, and the registration recheck before a tombstone compares the
adapter as well as the token. It reads them all before it writes
anything, and each of these refusals changes nothing:

- a prompt already typed refuses;
- a prompt only a queue tombstone could keep from being typed refuses unless
  `--force`: a copy in flight, an archived copy a revive may still carry, a
  queue it cannot read, or an agent that is headless or an agentcloud session,
  whose input the command does not read (`--force` writes no tombstone there);
- with no queue to read, a `--registry` the state does not live under refuses
  the same way, since it is not known to be the registry the bridge delivers
  into;
- an incomplete rename or revive, a `--registry` that does not exist, a state
  under another registry's `bridges/`, or an owner notice that could not be
  stored (the request's replies are closed, or `--reason` fails the reply
  checks) refuses too.

Only then does it write a queue tombstone in each readable queue, setting a
waiting copy aside untyped; every drain at agentctl 53bcc1a5e or newer checks a
tombstone before it types. A drain that takes a queue between the read and the
tombstone makes the retirement go ahead as "may have been delivered", since the
copy may be typed before that drain checks the tombstone. If the registry or the
request changes meanwhile, the command refuses after that point and says so,
listing what it changed: what it wrote to the queues stays, and the request is
marked `delivery_uncertain` at once with the bridge's report to the owner
stored, so the owner is told when the bridge starts instead of after the
uncertain bound. Decide it later with `adv chat settle`.

The request becomes `delivery_uncertain` with an `abandoned` settlement (who,
when, why), the evidence in its delivery error, and its uncertain report time
set: a record every bridge release accepts and none types again. The owner is
told once, in the request's thread, by a bridge reply that opens
`[agentctl chat bridge] WARNING: Not delivered: ...`, or
`[agentctl chat bridge] WARNING: May have been delivered: ...`
when `--force` was needed or a queue shows the prompt possibly submitted; the
bridge sends it when it starts. Running the command again on a retired request
only completes that reply.

Exit status: 0 when the request is retired and the owner told (or outbound chat
is off for the bridge, so there is no one to tell); 75 when it is retired but
the owner's notice could not be stored, so run the same command again; 1 when it
is refused or fails; 2 for a usage error.

### Stamps, the think/tool split, jams and the weekly export

Each request is stamped when it is delivered with what it was delivered to
(#897 chat-latency-stamps): the target agent, its launch profile, harness,
model, effort and adapter (`tui` or `headless`), its role and its protocol.
They come from the agent record, its profile in the registry's `profiles.json`
and the registry's coordinator designation:

- **role**: `coordinator` for the designated coordinator; otherwise the launch
  profile's `role` (`coordinator`, `liaison`, `coordinator-hands` or `worker`);
  otherwise `worker`. It is never read from the agent's name.
- **protocol**: the launch profile's `protocol` (`self-tooling` or
  `hands-delegating`), otherwise `unknown`.
- any other field no source gives is `unknown`, never guessed.

Where the target's transcript is followed (Claude Code, Codex, Muse), the
bridge also keeps the transcript's prompt and tool-call times, and splits the
first reply at the first tool call after the prompt: `delivered -> first tool
call (thinking)` and `first tool call -> first reply (tools)`. A turn with no
tool call before its first reply is all thinking. Elsewhere (headless, an
unknown harness, no transcript found) the request records the split as
`unavailable` and those rows leave it out.

`adv chat latency --by DIMENSIONS` groups the folded day summaries (kept beside the
requests in `latency/`, so they outlive retired requests) by any of `profile`
(model, effort and adapter together), `model`, `effort`, `adapter`, `harness`,
`launch-profile`, `role`, `protocol` and `coordinator`, comma-separated, with
`--since-day` and `--until` as ET days:

```sh
agentctl adv chat latency --bridge-state DIR --by role,protocol --exclude-jams
```

A **jam** is a period in which delivery was blocked, not merely queued while the
agent worked: waiting for a busy agent is the latency being measured. The
bridge records one in `latency-jams.jsonl` when a delivery's errors said it was
blocked (a stranded paste or a draft in the composer, the pane's lock, a held or
paused queue, a refusal that is retried, a target that is down) for 5 minutes or
more, from the first such error to the last, or to delivery. `adv chat jam --start
T [--end T] --cause CAUSE [--note TEXT]` records one by hand, for example a
bridge outage (`bridge-restart`) or a provider gap. `--exclude-jams` leaves out
the requests admitted inside a jam: from the listing at once, and from `--by`
for requests folded after the jam was recorded.

Every folded request also leaves one row of timings and stamps, without its
text, in `latency-records/<ET day>.jsonl`. Each week the service writes the
export of the last full ISO week to `latency-exports/<week>.json` (schema
`agentctl-chat-latency-export/v1`: per stamp combination and jam state, each
stage's count, median and p90 buckets), and prunes day summaries, stamped rows,
exports and jams older than 90 days. Request records are never pruned by it.
`adv chat latency --export` writes last week's export at once.

## Service management

`adv chat run` is a foreground process and exits cleanly after SIGINT or SIGTERM,
within seconds (#870 agentctl-service-slow-stop). A stop still joining or
waiting on something 4 s after the signal, such as a provider plugin that never
answers Close or a delivery stuck in a Herdr call, is abandoned: the service log
says `chat run did not stop within 4s of the termination request; abandoning
what is still in flight` and names the owner-loop step it was in, and the
process ends as SIGTERM's default action would, which a service manager counts
as a clean stop. What was in flight is left as a crash would leave it: a prompt
not yet typed stays pending, and the next start recovers the rest. A stop that
lands while the provider plugin has not yet said hello, during startup or a
reconnect, ends that wait at once instead of waiting out the plugin's Hello
timeout. The log marks each stop with `SIGTERM received; stopping`, written
by the signal handler itself, and `chat run stopped N.Ns after the termination
request`, so a slow stop can be told from a slow start. Run by systemd as a
service's main process, it also logs the unit's other processes (pid, command,
state) when it stops, and ends any still in the unit's cgroup before it exits.
systemd waits for the whole cgroup, so a helper that outlived the service, such
as the FUSE daemon serving a packaged provider tail's mount, used to hold each
stop until systemd's own SIGKILL 90 s later. The cgroup is rescanned at every
step, subcgroups included, so a helper in a delegated cgroup or forked during
a grace is ended too, and each step is bounded. Every process but the FUSE
daemons gets SIGTERM and 2 s to exit; then each FUSE daemon's mount is
unmounted (`fusermount -u`), which ends a daemon that SIGTERM does not wake,
under one 2 s budget shared by every mount, and a process still owed a
SIGTERM gets it and 2 s more; whatever is left gets SIGKILL, verified by
rescanning, and any attributed mount still listed at the end is given a lazy
detach (`fusermount -uz`) under one shared budget, whoever died how, with a
mount that budget never reaches or the tool cannot take named rather than
left silent. The termination guard and the clean stop never run that cleanup
at the same time. The log names every process it kills, whatever is still
present after it, and what could not be read.
Run it under a service manager that restarts it on failure, with the same state
directory: `Restart=on-failure` in a systemd unit, as in the example below. A
unit without a restart policy leaves chat down after the first failure the
service cannot recover from, until someone notices. A transient unit gets the
same policy from its command line:

```sh
systemd-run --user --unit=agentctl-chat-project \
  -p Restart=on-failure -p RestartSec=5 -p RestartPreventExitStatus=78 \
  /absolute/path/agentctl --registry /work/project/.agentctl \
  --herdr-bin /absolute/path/herdr \
  chat run --bridge-state /home/USER/.local/state/agentctl/project-chat
```

Name Herdr by absolute path in every systemd command, as both examples here
do (#3094 bridge-herdr-path). A unit gets the user manager's environment
exactly as that manager holds it, and its `PATH` need not contain a home or
team directory, however well the same command works in a terminal. A bare
name can also find a different `herdr` earlier on that path than the pinned
server unit runs. `agentctl adv ops install-units --bridge NAME` now pins the path
the installer resolved, so the installed unit needs no hand edit.

Exit 78 is a permanent startup configuration failure, and
`RestartPreventExitStatus=78` is what keeps it from becoming a restart
loop. `adv chat run` exits 78 when the Herdr binary an interactive target needs
is proved absent or not executable by this user, and when its configured
target's record directory is absent under a registry that lists — a target
renamed with an alias and later removed included — after a waiting rebind
and repoint apply. The target checks run before the outbound transports and
the plugin preflight, so a later refusal never masks one. The watch honours
the same status under both `Result=exit-code` and
`Result=start-limit-hit`, since a unit without the restart policy reaches
its start limit within about a minute and keeps status 78 there. No start a
pass can make clears that limit: not unit repair, not a schedule-broken
timer's restart or direct start, and not the herdr duty's own unit. It
reports the unit failing with its remedy instead, while boot restore still
tries each configured unit once.
Fix the cause the log names — that path, or a target you register again or
repoint away from — then run `systemctl --user reset-failed UNIT` and
`systemctl --user start UNIT` deliberately. A down server, a timeout, a
gone pane, a corrupt record, a pending rename, an uninspectable binary or
registry, and a registry or `agents/` directory that is absent or cannot be
read stay exit 1, because boot recovery can heal them and a mount that is
not up yet looks that way. A directory holding a queue but no record yet
stays exit 1 too: a creation still in flight looks exactly like a queue
somebody left behind, so an abandoned queue does keep restarting until you
remove it or register the agent again. A
headless target has no startup pane check and a cloud target's pane facts call no Herdr, so neither gains a new hard Herdr
requirement at startup.

A deployed bridge needs one deliberate step, because refresh preserves the
effective command and invents no arguments. A base unit that was never
refreshed takes both the pin and exit 78 from a `--force` reinstall, a
reload and a restart. A refreshed bridge runs its
`UNIT.d/zz-agentctl-services.conf` drop-in command, so the reinstall gives
it the restart policy while the old command still runs; the install report
warns about that drop-in, on a dry run too. Insert `--herdr-bin
/absolute/path` after the registry in that drop-in, then reload, restart,
and check `systemctl --user cat` plus `adv chat health`. Do not remove the
drop-in, because the base would lose the services link, the snapshot plugin
home and any extra chat flags. A hand-made unit gets exit 78 once its
`zz-agentctl-after-herdr.conf` drop-in updates, but its own command still
needs the flag, and a transient unit changes only when it is recreated.

A transient unit does not survive a reboot or a restart of the user manager;
the installed unit below does.

Only one bridge may serve a channel. `adv chat run` takes a lock for each configured
channel before its provider subscribes and holds it until it exits, so a second
`adv chat run` naming a channel that already has a live bridge exits at startup with
an error such as `channel C0123456789 already has a live bridge (process 4242,
serving bridge state /home/USER/.local/state/agentctl/project-chat; ...)`,
whichever state directory or registry it uses (a bridge built before this
check takes no lock, so it is neither refused nor detected). Two bridges on one channel
would each admit every message, and the second could type them into another
agent's pane. To move a channel's bridge to another agent, repoint the running
bridge (see "Repointing a running bridge") rather than starting a second one.
The locks are one file per channel in `/run/user/UID/agentctl/chat-channels/`,
or `/tmp/agentctl-UID/chat-channels/` when the user has no runtime directory;
`AGENTCTL_CHAT_CHANNEL_LOCK_DIR` names another directory, for an isolated
installation or test. A bridge that exits for any reason, a crash included,
releases its locks. They are host-local: a bridge for the same channel on
another host is not detected. The user's runtime directory is removed when the
user logs out unless lingering is enabled, which a service that outlives the
login needs anyway.

Slow or briefly failing local tools do not stop `adv chat run`. A Herdr call that
fails or times out, finds Herdr unavailable, or finds its binary gone after
startup ends only the loop that types
prompts and reads replies: `adv chat run` logs a line starting `agentctl: warning:
the chat owner loop failed:`, waits, and starts that loop again from the
durable state, as a new `adv chat run` would, while the provider worker keeps
admitting messages. The wait follows the provider reconnect rule below (1
second, doubling up to 60, back to 1 after a loop that ran for 60 seconds).
Each operation on the agent registry also checks with `git check-ignore` that
the project's `.agentctl/profiles.json` is ignored by Git. A check that runs
past its 5-second timeout, cannot start, fails with an exit status other than
0 (ignored) or 1 (not ignored), or is killed does not count as an answer: once
Git has said the file is ignored, that answer stands, Git is asked again after
30 seconds (doubling to 10 minutes while it keeps failing), and the service
logs one warning and one line when Git answers again. Git saying the file is
not ignored still refuses at once. The earlier answer lives in the running
process only: a new `adv chat run` checks afresh, three times, before it gives up.
While the loop waits to start again, the provider's notices are still taken,
so a provider that stops on a protocol-breaking gap still ends `adv chat run`. A clean
stop clears both records. `chat status` reports both
under `service_health`: `owner_loop` while the loop has failed and not yet run
for 60 seconds since it started again, and `profile_policy` while Git is not
answering. Each holds `down_since_millis`, `failures`, `last_failure_at_millis`,
`last_error_class` and `last_error`, and is `null` while that part works. The
running service keeps them in `service-health.json` in the state directory.
A failure the service cannot recover from, such as a damaged state directory,
still ends `adv chat run` with an error, which is what the restart policy is for.
The startup exit 78 above is the exception a restart cannot help: a binary
swap during an upgrade heals itself in process, while the next startup with
the binary still gone stays stopped and named.
Size task and memory limits for the selected provider implementation; those
costs are outside the provider-neutral host and can differ substantially between
plugins. Disable swap for a latency-sensitive bridge only after giving the
provider enough physical-memory headroom.

`adv chat run` logs to standard error, and every line it writes begins with the UTC
time, to the second, at which it was written, so a service manager that appends
standard error to a plain file still records when each event happened. That
includes its final error line and every line of `graceful-stop-main`. Two kinds
of output have no time: an error in the command-line arguments, which is printed
before the command is known, and a panic message. Other commands, `adv chat tick`
among them, print their lines without a time. Each log line is written in one
piece, and a line that cannot be written, for example because the disk is full,
is dropped; the service keeps running. The provider worker logs one line each
time a provider subscription opens, such as
`2026-09-30T01:00:36Z agentctl: chat provider: subscribed from the saved cursor`,
and one line each time a subscription ends or fails, naming the reason and the
wait before the next attempt, such as
`agentctl: chat provider: stream ended; reconnecting in 1s` after the time. An
attempt runs from the start of connecting until its subscription ends or fails.
The provider reconnect wait starts at 1 second and doubles after each attempt
that lasted less than 60 seconds, up to 60 seconds. An attempt that lasted at
least 60 seconds counts as healthy, so the wait after it starts again at 1
second. A failed Herdr output subscription is logged the same way, with
`retrying in` and its wait. If the provider worker itself ends or panics while
the service is not stopping, `adv chat run` exits with an error, such as `chat
provider worker stopped unexpectedly`, so the service manager restarts it
instead of the bridge running on without chat events.

Derive the hard stop interval from the selected plugin manifest rather than
copying a universal number. Before Hello completes, the host may need
`hello_seconds + close_seconds + shutdown_grace_seconds + 7` seconds. After
Hello, it may need `close_seconds + shutdown_grace_seconds + 7`. The final seven
seconds reserve the process supervisor's two-second forced-reap bound and five
seconds for host reconciliation and worker joins. Start is interruptible after
Hello, so its independent phase timeout is not additive. An admitted reaction
or reply helper separately owns `outbound_command.timeout_millis +
outbound_command.shutdown_grace_millis + 7000` milliseconds. Set
`TimeoutStopSec` to at least the maximum of the applicable provider window and
that outbound window, plus measured service-manager scheduling margin. The
maximum accepted outbound window is 67 seconds. At startup the host pins the
complete selected provider timeout tuple. A later generation whose manifest
differs is rejected until the service restarts, so the configured outer bound
cannot silently become stale.

With systemd 258 or newer, a synchronous same-binary `ExecStop` can address only
the exact main-process identity. `graceful-stop-main` opens a pidfd for
systemd's `MAINPID`, requires its inode to equal `MAINPIDFDID`, sends SIGTERM
through that pidfd, and waits for exact process exit. It does not return at its
70-second diagnostic threshold, because returning would begin a second stop
phase. Pair it with `TimeoutStopFailureMode=kill`: at the one service-manager
deadline, systemd kills the complete control group rather than starting another
grace interval.

For example, a user service can run the same foreground command (replace every
absolute placeholder and tune the resource ceilings from a measured provider
probe):

```ini
[Unit]
Description=agentctl chat bridge
After=herdr.service

[Service]
Type=exec
Environment=AGENTCTL_HOME=/home/USER/.agentctl
ExecStart=/absolute/path/agentctl --registry /work/project/.agentctl --herdr-bin /absolute/path/herdr chat run --bridge-state /home/USER/.local/state/agentctl/project-chat
ExecStop=/absolute/path/agentctl chat graceful-stop-main --main-pid ${MAINPID} --main-pidfd-id ${MAINPIDFDID}
Restart=on-failure
RestartSec=2
RestartPreventExitStatus=78
KillMode=control-group
OOMPolicy=kill
# Replace every value below with a measured deployment-specific value.
TimeoutStopSec=<DERIVED_SECONDS_WITH_MARGIN>
TimeoutStopFailureMode=kill
TasksMax=<MEASURED_TASKS_WITH_HEADROOM>
MemoryHigh=<MEASURED_RECLAIM_THRESHOLD>
MemoryMax=<MEASURED_HARD_LIMIT>
MemorySwapMax=0
CPUQuota=<MEASURED_CPU_LIMIT>

[Install]
WantedBy=default.target
```

After installing the unit as `agentctl-chat.service`, make persistence explicit
and verify both properties instead of merely starting an ephemeral process:

```sh
systemctl --user daemon-reload
systemctl --user enable --now agentctl-chat.service
systemctl --user is-enabled agentctl-chat.service
systemctl --user is-active agentctl-chat.service
```

`enable --now` survives a user-manager restart; operation while the user is
logged out additionally requires lingering to be enabled for that account.
`Type=exec` makes an `active` transition contingent on successful executable
startup. `KillMode=control-group` and the one derived stop deadline keep plugin
and helper descendants inside the unit's cleanup boundary. Use the same pinned
`agentctl` executable in `ExecStart` and `ExecStop`; a mutable symlink can make
the control helper disagree with the running generation.

The resource tokens in the example are intentionally invalid placeholders, not
defaults, minimums, or evidence about an unmeasured plugin. Measure the whole
service cgroup—including every plugin and helper descendant—under bounded
end-to-end load. Choose limits with explicit headroom, verify their parsed
systemd values after reload, and then prove the selected envelope still meets
the deployment's latency target. A `TasksMax` below a plugin's startup fan-out
will prevent that generation from launching; an excessively loose limit does
not provide useful containment.

The host bounds retained requests, replies, retirement records, commit receipts, per-frame data, event drains,
mailboxes, process cleanup admissions, and helper deadlines. Ordinary provider
or terminal events touch direct durable records. Full directory scans happen at
startup and explicit/periodic recovery, not in the subscription inner loop.
