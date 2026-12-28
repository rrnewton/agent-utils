# agent-teams user guide

`agent-teams` carries a message from one team's coordinator to another's,
across hosts, exactly once. A **team** is one host's agents under one coordinator;
a **fleet** is all the teams across hosts on the same repository
(`FLEET@HOST`). Control inside a team is a tree: the registry's
designated coordinator at the root, lieutenants below it. Cross-team sending
stays with the root coordinator, registered services, and a lieutenant the
root explicitly granted a revocable team-speaker right (see "Team
speakers" below); everyone else that needs another team asks its
coordinator. Messages are addressed to a team and delivered to its
designated coordinator, or to a current team speaker when they name one,
never to whoever happened to start the receiving process.

## Files

All files are JSON with a versioned `schema` (`agent-teams-teams/v1`,
`agent-teams-routes/v1`, `agent-teams-declaration/v1`,
`agent-teams-message/v1`). Any object may carry `comment` (string or list)
and `notes` (object); both are ignored and preserved by machine rewrites.
Unknown keys are warnings, and errors under `check --strict`. Files writable
by group or others are refused.

- **teams.json** — `$XDG_CONFIG_HOME/agent-teams/teams.json` (or
  `$AGENT_TEAMS_FILE`, or `--teams`). A sparse routing hint: hosts with
  ordered route names and registered services; fleets with one entry per host
  and ordered contacts (`host`, or `session` for a runtime session); an
  optional `topology` object naming star hubs. A fleet, or one of its per-host team
  entries, may also carry its own ordered `routes` list (see "Per-fleet
  routes" under Routes). Stale data costs a warning,
  not a misdelivery: the receiving host re-checks everything.
- **routes.d/*.json** — route definitions by name. Private definitions (for
  company-internal channels) go in git-ignored `*.private.json` files, found
  in `routes.d`, in `$AGENT_TEAMS_ROUTES_PATH` directories, and in `--routes`
  directories, one namespace. `*.example.json` files are placeholders and are
  never loaded as live routes.
- **declaration.json** — one per team, written by `init` under
  `$XDG_STATE_HOME/agent-teams/teams.d/<fleet>/`. Names the deliverer, how
  the coordinator is designated (the agentctl registry's designation, or a
  pinned harness identity from `--coordinator-self`), `accepts_from` policy,
  limits, and relay hubs accepted.
- **State** — `outbox/<id>.json` (sender), `teams.d/<fleet>/ledger/<id>.json`
  (receiver; the durable seen-set), `team-log.jsonl` (no bodies), `seq.json`,
  `links/<route>.json` (link health). Override with `$AGENT_TEAMS_STATE_DIR`
  or `--state-dir`; the host key with `$AGENT_TEAMS_HOST`.

Paths default under `0700` directories; create the state directory so.

**Shared configuration, private state.** `teams.json` and public route
definitions may be shared or even synced between hosts (a route list can
name `local` first for every host; it is skipped for other hosts). Host
state — declarations, ledger, outbox, link state, enrolment keys — must
never be shared or synced: a synced ledger would break exactly-once.
Some setups sync all of `~/.config` between a user's hosts; keep state
under the default `~/.local/state/agent-teams` there, never point
`$AGENT_TEAMS_STATE_DIR` into a synced tree, and install the binary
per host outside synced directories. `check` warns when the state
directory sits under a config tree.

## Commands

### Read-only model

- `show [FLEET] [--json]` — teams, hosts, routes, and freshness (`stale?`
  past 7 days unreviewed).
- `check [FLEET[@HOST]]... [--strict] [--json]` — verifies that local
  entries have a live declaration and coordinator, that route names exist,
  and that a spoke has a route to the first hub (`no-hub-link`). It also
  health-checks every local declaration's delivery target against its
  registry's control tree: `pinned-agent`, `target-not-designated`,
  `target-missing`, `target-archived`, `target-not-live`,
  `target-is-child`, `tree-root-mismatch` and `designated-not-root`. Every
  flag prints the command that fixes it. Exit 0 when every selected entry
  has at least one verified contact and no declaration is flagged.
- `probe [--json]` — what this host's own tools say: declarations,
  coordinator liveness, findings. Peers run it through routes; it never
  reads another host's panes.
- `import --coordinators-file FILE --team NAME` — converts a per-host
  coordinators file into proposed `teams.json` and routes. Prints only.
- `coordinators [--json]` — who coordinates what on this host, from the
  per-host coordinator index `agentctl` maintains (below), plus the teams
  file's entries on other hosts with their routes. This is the answer to
  "which team-lead coordinators are active here, in what directories,
  and how do I message one": each row names the team, the coordinator,
  live or stale, the harness working directory, and the repository
  origin when one was found.
- `join FLEET --registry R [--accepts-from SENDER]...` — one-step team
  setup on this host: writes the declaration like `init`, then adds this
  host's entry to teams.json when it is not there yet.
- `relay setup|status|announce|teams|confirm|ban|alarms` and `relay-in` —
  the chat relay: onboarding, discovery, stranger alarms, and the bridge's
  inbound hand-off (see "Chat relay" below). A **team** is one host's
  agents under one coordinator; a **fleet** is all the teams across
  hosts on the same repository. In `FLEET@HOST` the name before the `@`
  is the fleet and the whole address names one team.

### The host coordinator index

Designating a coordinator (`agentctl coordinator set`, or an
adopt/attach with `--as-coordinator`) registers it in a per-host index:
one file per registry under `$XDG_STATE_HOME/agentctl/coordinators`
(else `~/.local/state/agentctl/coordinators`; `$AGENTCTL_COORDINATOR_INDEX_DIR`
overrides). An entry holds the registry path, coordinator name and
token, harness working directory, harness identity, git origin URLs of
the harness's checkout(s) found by reading `.git` configs, and the
agent-teams team whose declaration names that registry when one does.
No secrets; written atomically; `coordinator clear` removes the entry.
It lives in host state, never in synced config. The registry's own
`coordinator.json` remains the authority - the index is a discovery
cache, so readers treat dead harnesses and changed boots as stale rows,
and `send FLEET` can fall back to it: a team missing from teams.json
resolves through a live index entry on this host, addressed at its
designated coordinator over the local route.

**Same-host trust.** A sender with no explicit `accepts_from` rule is
accepted by default when it is another team's designated coordinator
on this same host, ancestry-proved, sending from its own host, or a
lieutenant of such a team whose team-speaker grant the sending team's own
registry still confirms. Same
user, same host: such a coordinator could already act in this harness
directly, and the ledger claim, size, TTL and rate limits all still
apply. An explicit rule for that sender always wins - including one
that lists other kinds only, one host-scoped to another host, and one
whose host is malformed - and cross-host senders always need an
explicit rule.

### Messaging

- `init FLEET (--registry R [--members] | --coordinator-self [--coordinator-pid PID])
  [--deliver agentctl-queue|hook-inbox|command] [--argv CMD...]
  [--accepts-from SENDER]... [--accepts-relay-from HUB]...` — declares this
  host's team. Prefer `--registry R`: the declaration then names only the
  registry, and delivery resolves the registry's designated coordinator at
  send time, so a coordinator handover needs no declaration edit.
  `--coordinator-self` pins the current harness process and warns: when
  that session is retired the pin goes stale. Re-running init preserves
  existing `comment`, `notes`, `may_send_to` and (when `--accepts-from` is
  absent) policy. For a `command` deliverer, everything after `--argv` is
  the command.
- `send FLEET[@HOST] (--file FILE | --text TEXT) [--key KEY | --again]
  [--topic SLUG] [--supersedes KEY]... [--ttl DUR | --expires TIME]
  [--kind info|request|hold|resume|reply] [--private]
  [--from-service NAME] [--from-team FLEET] [--to-agent NAME]
  [--queue-anyway] [--json]`
  - `--file -` reads the body from stdin. DUR is seconds or `s/m/h/d`;
    TIME is RFC 3339 UTC. Default TTL: the receiving team's
    `default_ttl_seconds`, else 2 hours; never beyond its `max_ttl_seconds`
    (default 7 days). There is no `--ttl none`. Replies (`reply`, or
    `--kind reply`) get at least 24 hours by default instead: replies
    were the messages that expired while a direct route was down, and a
    relayed reply must survive the bridges' rescan window. An explicit
    `--ttl` or `--expires` always wins. The sender caps the reply default
    at the destination's `max_ttl_seconds` when that declaration is
    readable locally. A receiver delivers an envelope beyond its
    `max_ttl_seconds` and logs it (older receivers refused it, #2420).
  - A sender over the receiving team's `per_sender_per_hour` (default 30)
    is delivered with `[relay warning: sender over its rate: N in the last
    hour, limit L]`, never refused (#2420). Only a runaway, at 10 times the
    limit, is paced: the receiver answers `deferred` and records nothing,
    so the sender keeps the message and its pump retries it once the hour
    slides. One notice per sender per day
    (`teams.d/<fleet>/notices/rate-paced-<sender>-<date>.json`, event
    `rate-paced-notice`) tells the coordinator.
  - A body over the receiving team's `max_bytes` (default 8192) is
    delivered with a `[relay warning: N bytes, over this team's max_bytes
    M]` line, never refused (#2420). A body over both `max_bytes` and
    16 KiB is saved to `teams.d/<fleet>/bodies/<id>.txt` (private, kept as
    long as the message's ledger entry), and the coordinator gets the
    file's path and sha256 on the warning line and the body's first 20
    lines, so nothing is lost and a lane's context is not flooded.
  - A team's declaration may carry a `may_send_to` allow list: entries are
    `fleet` (any host) or `fleet@host` (only that host — the front door).
    `send` and `reply` refuse a destination outside the sender team's list
    (`refused: may-send-to`, naming the allowed front door; exit non-zero,
    nothing queued). Same-team sends are always allowed, and an absent or
    empty list means no restriction. The check runs once, on the sending
    host; a relay/serve hop does not re-check, because the envelope was
    already admitted under the sender team's list.
  - The receiver's `accepts_from` rules take the same host scope (#779): a
    sender is `fleet` (any host), `fleet@host` or `service:NAME[@host]`,
    and its `kinds` still gate it (an empty list means all kinds). Several
    rules for one sender are a union. A scoped rule whose host is not a
    valid host name matches nothing, but still counts as explicit for that
    sender, so a typo does not reopen the same-host default above. A
    refusal is durable, and its receipt detail names the sender address
    and only that sender's rules, for example `sender sim@host-b may not
    send kind info to team tools (accepts_from for sim: sim@lead-host
    [info])`. `accepts_from` has no hard-coded same-fleet acceptance, so
    one synced front-door policy lists the own fleet bare plus
    `other@lead-host` in `accepts_from`, and the same pair in
    `may_send_to`, in each fleet's declaration. The two lists prove
    different halves: `accepts_from` pins the sender instance and
    `may_send_to` pins the destination, and only together, for a current
    sender, do they express lead-to-lead traffic. A receiver holding
    `sim@lead-host` alone still accepts that sender addressed to its
    non-lead instance if the sender's list allowed it. Write scoped rules
    only once the receiver is updated: an old receiver never matches
    `sim@lead-host` cross-host, but does not count it as explicit either,
    so its same-host default can still accept that fleet locally.
    Envelopes and bare declarations are unchanged in both directions.
    Never open declaration.json for this: `agent-teams accepts FLEET [--json]`
    (also in `show` and `probe --json`) shows the rules, and `accepts FLEET
    add-kind SENDER KIND...` / `remove-kind SENDER KIND...` amends one exact
    sender, preserving every other rule and field. Add creates an absent
    sender with only the named kinds; empty kinds still means all, so removing
    a sender's last kind refuses rather than reopening it.
  - The ID is fixed at the outbox write and carried on every route. Without
    `--key` the key derives from (kind, topic, body), so re-running is a
    retry. Same key with a different body is refused as a conflict; a repeat
    of a settled message under a derived key is refused (`refused: repeat`,
    exit 65) — pass `--key` or `--again`.
  - Sender backpressure (#762) runs after that retry check. A new `send` or
    `reply` queues nothing and exits 77 when this host's outbox already has
    at least 3 unsettled messages for the same team and host, or
    one more than 15 minutes old. The refusal names the count, oldest id,
    its state and recorded reason. Terminal and `presented` rows do not
    count. `--queue-anyway` overrides the check. It is a fail-fast scan, not
    a lock, so simultaneous senders can race past it.
  - `--topic` makes the newest message from one sender supersede older
    untyped ones on that topic. `--supersedes KEY` supersedes one earlier
    message. Both act at the receiver, where delivery happens. A superseded
    message is still delivered, never cancelled (#2420): the first line of
    a hook-inbox delivery, and of one that arrives after its newer one,
    carries `· warning: superseded by <newer id>: reconfirm before acting`.
    Its ledger entry records `superseded_by`. A message already waiting in
    an agentctl queue is typed as queued.
  - `--private` keeps the body off routes that expose it.
  - `--from-service NAME` needs NAME registered for this host with a systemd
    unit and this process inside that unit; it is refused when an agent
    harness is in the ancestry. The service sends as its own team: the
    entry's `"team"` (`services.NAME = {"unit": "...", "team": "FLEET"}`)
    wins, then `--from-team`; with neither, a host declaring exactly one
    team keeps the legacy behaviour, and a host declaring several refuses
    rather than attribute the message to the wrong team. The named team
    must have a declaration on this host, and its `may_send_to` applies.
  - Proof is taken once, at the outbox write, in the sender's process tree.
    The caller resolves to the nearest registered agent in the ancestry (or
    to an agentcloud session), and that person must be the designated
    coordinator or a lieutenant with a current team-speaker grant.
- `reply ID ... [--queue-anyway]` — replies to the sender's team, and to
  the team speaker who sent the original when one did; key defaults to
  `reply:<ID>`, so answering twice sends one reply.
- `retract ID` — cancels a message not yet typed (this host's ledger).
- `status ID [--json]`, `outbox [--json]` — sender-side views.
- `body ID [--team FLEET] [--out FILE] [--force]` — the stored body of a message, byte-exact as sent (never the rendered form, whose header-like lines are indented and counted in an `[escaped: ...]` line under the message header). The body comes from the sender outbox, the receiving team's ledger envelope, or an oversize saved body file, and is verified against its stored `body_sha256` before it is printed or written; the command says (on stderr, or in its `--out` line) which copy it printed. If verified copies under different teams disagree, the ID is ambiguous: name `--team`, and nothing is printed. `--out` writes through a temp file plus rename at mode 0600, refuses a symlinked target, and refuses to overwrite without `--force`. Unknown flags, and `--out`/`--team` without a value, are usage errors. When no stored body remains (for example after its ledger entry was pruned), the command refuses by name and prints nothing.
- `pump [--retry-refused] [--deferred]` — retries deferred and ambiguous messages: asks
  the receiver first, resends the same ID only when the receipt says
  unknown, and never tries a second contact after ambiguity without a
  fence. `--retry-refused` only reports the successor key; a refused ID is
  never reopened. A deferred or ambiguous message is never expired by
  its `not_after` (#2420): the pump keeps retrying it, and current
  receivers deliver it late with the warning on its first line. A day
  past its `not_after`, one notice tells the sending team: the outbox
  entry gets `overdue_notice_at`, and agentctl watch-agents reads
  `teams.d/<fleet>/notices/<id>.json` (event `overdue-notice`) and tells
  the coordinator as an alarm, not as a refusal.
  `--deferred` retries only messages that never reached a receiver
  (state `deferred`); `agentctl watch-agents` pumps that way. One pump runs
  at a time per state directory (`pump.lock`); a second one does nothing.
  Mirror copies (below) are not pump's business: a mirror is attempted
  once, when the direct delivery lands, and never retried. An entry pump
  cannot walk this run is reported, not dropped (#2420): one whose team or
  host is gone from teams.json, or whose host names an undefined route,
  prints `<id>: skipped: <reason>`, keeps the reason on the entry as
  `pump_skipped`, and is tried again on the next pump. The other entries
  are walked as usual.
- `seen ID` — this host's ledger state for an ID.
- `resolve ID (--fence | --mark-delivered)` — human-only settlement on the
  receiving host.
- `hook [--team FLEET]` — the harness hook for `hook-inbox`: claims items by
  rename, re-checks expiry and tombstones, prints what survives, including
  ledgerless late parts, unverified and unparseable posts, and alarms. An
  item it cannot print is named with the reason and where it is kept, never
  dropped silently. Hook delivery never wakes an idle agent.

With the `agentctl-queue` deliverer, delivery starts on arrival: after an
item is enqueued, accept starts one bounded `agentctl drain
--deliver-while-working --ready-timeout 120` in a detached thread (never
more than one per queue, content-free entries in `team-log.jsonl`), so a
message does not wait for some other drain. Turn it off per declaration
with `"auto_drain": false` (and tune `"auto_drain_ready_timeout_seconds"`).

### Team speakers

The root coordinator can grant a named lieutenant an explicit, revocable
right to send and receive team messages as themselves (#3135
org-move-team-speaker): `agentctl org speaker grant NAME`, `revoke NAME`
and `list` own the grant, and agent-teams reads only the resolved list,
never the record behind it. The grant applies only to a team with a
registry designation and an `agentctl-queue` deliverer, because only
there does a lieutenant have a queue of their own. Pinned declarations,
hook inboxes, command deliverers and workers stay coordinator-only, and
each refusal names that rule. An agentctl too old to answer
`org speaker list` means no speakers can be proved, and the refusal says
so rather than blaming the lieutenant. A grant that's stale under a new
root becomes current again if the granting root generation returns,
without anyone re-granting it. The grant gate isn't a security boundary
against same-user processes, though: designation itself takes no caller
proof, so a local process that can run agentctl can make itself root and
then grant. The gate guards against accidents and confused lanes, inside
the same-user trust model the registry already lives under.

Sender proof resolves the caller to the **nearest** registered agent in
the process ancestry first, so a lieutenant nested under the
coordinator's process reads as themselves, never as the coordinator. A
tie between two records proves nobody. Only a caller no local record
names falls back to `$AGENTCLOUD_SESSION_ID`, so a cloud lieutenant
proves themselves the way a cloud coordinator does, and a local
lieutenant beside a cloud coordinator is not stranded by the
coordinator having no local process. Whether the lieutenant still
manages anyone is not re-tested: agentctl's current grant is the whole
judgement.

A speaker sends with the ordinary command and is named as themselves.
`send FLEET[@HOST] --to-agent NAME` addresses one agent at the
destination, and `reply ID` needs no flag: it addresses the speaker who
sent the original, while still carrying `in_reply_to`. Policy does not
move. `accepts_from`, `may_send_to`, kinds, size and TTL all still key
off the team, so a speaker needs no rule of their own anywhere.

**The wire stays `agent-teams-message/v1`, and only additive fields
move.** A speaker send stamps `from.agent`, `from.role: "team-speaker"`,
`reply_to.agent` and the proof string `team-speaker`; `--to-agent` and
replies to a speaker stamp `to.agent`. A plain coordinator or service
send stamps none of it, so its envelope keeps exactly its old shape.
Team identity, the ID namespace, the signing key and the team tag do not
move: the speaker's name rides the receiver-rendered
`[team message: kind info; team speaker lt; ...]` line, never the tag,
because relay admission compares a post's tag against its own. The
message ID and the outbox retry lookup do include the agents involved,
so a lieutenant's identical message is not a retry of the
coordinator's; with no agent on either side every existing ID keeps its
value. Signed envelopes carry a new `relay.sig4` over the agent fields
and the v2 material, only when an agent field is present, because the
v1/v2/v3 material is frozen. Tampering with a field fails the envelope.
Stripping `sig4` costs the fields their authority and nothing more: the
message still delivers, its signed `in_reply_to` still routes a reply,
and no unproved name is shown. Unsigned mail is trusted as the route
already trusts its peer.

Receiving decides in this order, on every envelope path — direct accept,
serve, relay delivery, quarantine drain, late parts and their
reconciliation, and retract:

1. **A recorded ledger target wins.** The claim records the agent beside
   the queue directory, and a claimed or accepted entry rebuilds its
   deliverer from that target. Exactly-once therefore survives a
   revocation and a coordinator handover alike, and late parts finish in
   the queue the first delivery reached.
2. **`to.agent`**, when the fields may be trusted and that person is a
   current speaker. Naming the coordinator is honoured as a decision.
3. **A reply link**: a trusted `in_reply_to` naming a local outbox
   original that a current speaker sent to this sender. The outbox proof
   (agent and grant, stored at send time) is the record, so a reply from
   a build with no agent fields at all still reaches the lieutenant,
   while a known ID in another team's hands steers nothing.
4. **The designated coordinator.**

A revoked, unknown or unverifiable speaker address therefore reaches the
coordinator with a warning line saying who it was meant for and why,
never a loss. Alarms, unverified posts and orphan parts keep the
coordinator, because nothing in them is proved enough to name a person.
The same-host default extends to speakers, but the receiver verifies
the grant in the sending team's own registry — its declaration names
that registry, and it's on this host — rather than trusting the proof
string.

**What revocation and rollout don't do, plainly:**

- Revocation stops new sends and speaker delivery of new arrivals. It
  doesn't recall mail already in the outbox, because `pump` re-proves
  nobody, so a queued speaker message may still arrive; mail already
  claimed at the receiver keeps its recorded queue for the same reason.
- An **old** same-host receiver with no explicit `accepts_from` rule
  refuses a `team-speaker` proof, and that refusal is durable: after
  upgrading it or adding the rule, the message needs a new `--key`,
  because a refused ID is never reopened.
- Attribution on a remote team waits for its upgrade, while mail itself
  never does. An old receiver checks schema, ID and body hash, so it
  delivers a speaker envelope to its coordinator and loses nothing;
  direct routes print the `team-speaker` proof, but the name isn't shown
  and `--to-agent` isn't honoured until that host is upgraded. Replies
  from that old build still reach the lieutenant here, by the reply link.
- Topics, supersede, rate limits, backpressure and stranded-mail
  notices stay team-wide on each sending host. A lieutenant's topic can
  supersede the
  coordinator's, both share one rate and one outbox count, and notices
  go to the team, which means the coordinator reads them.

**Until this is deployed**, the supported route is local handoff. While
the liaison stays root and this isn't deployed, the lieutenant sends
exact text to the root with `agentctl send`, the root sends it through
agent-teams, and the root forwards replies and receipts back. A
registered service isn't a workaround for an agent, and nobody should
rename the lieutenant or edit declarations to get around the gate.

### Coordinator handover

Delivery resolves the registry's designated coordinator, so handing a
team over is: designate the successor (`agentctl coordinator set NEW`,
which fixes declarations pinned to the old name and flags any pinned
elsewhere), get `agent-teams check` green, drain the old coordinator's
queue, then retire it (`agentctl stop OLD --handover-to NEW`). A send or
accept whose delivery target is missing or archived answers
`undeliverable` with the reason instead of `accepted`: nothing is claimed
on the receiving host, the message stays in the sender's outbox as
`deferred` with the reason beside it (`deferred` is a state every build's
`pump` retries, so an older sender retries it too), and the receiving host
records a notice under `teams.d/<fleet>/notices/`, which `agentctl
watch-agents` tells the designated coordinator once per message and then
moves to `notices-told/`. A hand-over that fails after the claim (the hook
inbox cannot be written, the queue proves the item absent, the command
deliverer cannot start) answers the same way (#2420): the claim is
released, nothing stays recorded, and the next copy or retry delivers,
where it used to record a terminal `refused` that every later copy then
matched. `pump` retries the message after the fix;
`agentctl watch-agents` starts `pump --deferred` every 10 minutes while the
outbox holds deferred messages. Senders see exit 75, never a silent
`accepted` into a dead queue. Over the relay route the same answer comes
back as a `deferred` receipt, which moves the sender's entry from
`in-custody` to `deferred`; a quarantined relay post refused this way stays
quarantined for the next drain.

An agent with a record (`agent.json`) in the registry is always a
deliverable target, whatever its archive holds (a stop and restart under
the same name leaves the predecessor there). The archive is matched by each
entry's recorded name, never a name prefix, and it decides for a directory
with no record: a queue recreated after the stop leaves the agent archived,
while a queue made ahead of registration, with nothing archived, is
deliverable. A registry that cannot be read is treated as unknown
(deliverable, with a `target-unknown` warning in `check`). `check`
marks each flag `error` (messages fail today: missing, archived or dead
target, dead pinned coordinator process) or `warning` (a pinned name or
process that goes stale later, a tree shape); warnings fail `check` only
with `--strict`.

### Teams whose every agent may speak (`members`)

On a machine whose agents work for a coordinator elsewhere, a grant for each
agent is only in the way. `init FLEET --registry R --members` (declaration key
`"members": true`) is one standing grant: every running agent registered in R
sends as itself and can be addressed with `--to-agent NAME`, and a reply goes
back to the agent who wrote. All rules above stay the same, and the envelope
looks like any speaker's. Mail that names nobody goes to the registry's
designated coordinator, and so does, with a warning, mail for an agent that is
unknown or not running. `accepts_from`, `may_send_to`, rates and the count of
unsettled messages stay those of the whole team. Leave `members` out where only
the coordinator should write to other teams.

### Receiving host (run by routes)

- `serve --stdio --peer HOST [--peer-auth key|asserted]` — the protocol
  endpoint. It prints a ready banner before reading a length-prefixed
  frame; verbs: `accept`, `receipt`, `fence`, `probe`, `ping`. Routes
  never pass `--peer-auth`, so their peer stays asserted: the caller ran
  the command and named itself. Only the forced command `ssh enroll`
  prints passes `--peer-auth key`, and only a peer authenticated that
  way may carry an envelope claiming a hub hop.
- `accept --protocol 1 (--envelope - | --envelope-base64 B)` — claims the ID
  in the ledger (`O_EXCL`, naming the hand-over target), applies policy,
  hands to the deliverer. A second arrival returns the recorded state; a
  different body under the same ID is a `conflict`. Refusals of the message
  are durable; refusals of the route (wrong host, unlisted relay) leave no
  ledger entry.
- `receipt ID [--team T]` — a pure read; never recovers. An `accepted`
  entry whose delivery drain typed nothing (an unreadable composer, a draft
  in the agent's editor, a refused recipient check) also carries `held`
  {since, reason, checked_at}, and its `detail` begins "held at the
  receiver since", so a sender learns that its message is waiting and why.
  Delivery removes `held`.
- `fence ID --team T --not-after TIME` — bars an ID before it arrives, so a
  sender may move to another contact.

### ssh and links

- `ssh enroll --peer HOST [--from ADDR]` — creates a dedicated key under
  `~/.local/state/agent-teams/ssh/` (host state, never synced config) and prints the restricted `authorized_keys`
  line (`command="... serve --stdio --peer <this host> --peer-auth key",restrict`).
  The key's holder chooses neither flag, which is what makes the peer
  authenticated rather than asserted. A line enrolled before
  `--peer-auth` existed still carries direct mail; add the flag to it
  before that peer relays anything. Only `machine add` and `machine remove`
  edit `authorized_keys`. Dedicated keys are optional.
- `link run ROUTE | up ROUTE | down ROUTE | status [ROUTE]` — managed
  persistent links (OpenSSH ControlMaster). Health lands in
  `links/<route>.json` with `checked_at`, `since` (when the state began,
  kept while it holds), `last_ok` and `manual`. A sender skips a down
  link only while the record is fresher than twice `link.ping_seconds`,
  so a supervisor that died does not skip the route forever; a missing,
  unparseable or future stamp proves nothing and the route is tried.
  `link down` is a decision rather than an observation, so a manual
  down stays down however old it is, legacy records included. `status`
  names a stale record instead of presenting it as current. Run
  `link run` under a user service you install; only `machine add` and
  `machine remove` run `systemctl`. The runner pings and writes health; it does not start or
  supervise an ssh master, back off, or fail over.

## Routes

Drivers are built in (`local`, `ssh`, `command`, `uplink`); routes are data.

- `local` — built in; `serve` as a child process on this host.
- `ssh` — fields: `target`, `user`, `identity`, `known_hosts`,
  `connect_timeout_seconds` (default 10), `answer_timeout_seconds` (default
  120, for one whole exchange), `use_user_ssh_config`,
  `link.mode` (`none` default, `on-demand`, `persistent`; with
  `use_user_ssh_config` the owner's own master and `Control*` settings
  apply and are never overridden — agent-teams' managed socket is only for
  dedicated-key routes), `link.ping_seconds` (default 30),
  `link.down_after_failures` (default 3), `capabilities.max_envelope_bytes`.
  The runner honours both link fields, and an unusable value falls back
  to its default. Without `use_user_ssh_config` the driver uses
  `-F none`, `BatchMode`, `IdentitiesOnly`, `StrictHostKeyChecking` with its
  own known-hosts file, and no forwarding. With `use_user_ssh_config: true`
  (allowed permanently) it uses the owner's configuration and agent; the
  receiver records the peer as asserted over owner ssh.
- `command` (host mode) — fields: `argv` template with `{remote...}`,
  `{vars.X}`, and `{host.address}` variables, `outcome.pre_exec_failure`
  entries (exit code plus a literal stderr prefix; only these are definite
  non-delivery), `interactive` (banner protocol when true).

Every attempt is `answered`, `not-delivered` (definite; for banner routes,
no banner means the envelope was never sent) or `ambiguous`. After ambiguity
the sender asks for a receipt; it never resends blind.

- `command` (relay mode) — the chat relay: fields `channel`, `sender_id`
  (the bot user this host posts as), `post_argv` and `list_argv` templates
  (`{channel}`, `{thread}`, `{message_id}`, `{text_file}`), 
  `max_envelope_bytes` (default 10000, one post per envelope, never split),
  `max_post_bytes` (default 3500; the whole post measured after escaping the
  visible text — an envelope whose fence alone exceeds it skips this route),
  `limits.per_hour` (default 6), `visible_to_owner: true`, and `mirror`
  (default false; see "Mirror copies" in the Chat relay section), and
  `post_timeout_seconds` (default 10; raise it when the helper waits out
  rate limits — a timed-out post kills the helper's whole process group),
  and `chunk_posts` (default false; true sends an envelope too large for
  one post in parts, see "Messages sent in parts" below; leave it off until
  every receiving host runs a build that assembles parts).
  It posts the
  envelope as one chat post and never reposts: ambiguity is settled by the
  receipt in the post's thread, delivered back through the sender's bridge
  to `relay-in` (a channel listing has no authenticated poster, so the
  route's receipt verb never settles from one), or by a receipt over
  another route to the same contact. `list_argv` remains useful for
  operator diagnostics. Bodies are visible to
  every channel member, so `--private` messages never take a relay route,
  and the walk's other rules (order, pinning, failover to ssh/node-exec)
  apply unchanged: the relay is a route like any other, chosen last.

### A machine that cannot dial home (`uplink`)

A cloud machine should hold no key to the coordinator's host. With an
uplink the coordinator's host ("home") opens the one ssh session, and the
machine's mail travels back through it. Two routes describe it.

On home, an `ssh` route with an `uplink` object:

```json
{"schema": "agent-teams-routes/v1", "routes": {"cloud-1": {
  "driver": "ssh", "target": "cloud-1.example.net", "user": "agent",
  "link": {"mode": "persistent"},
  "uplink": {"teams": ["home"], "per_hour": 30, "max_body_bytes": 16384}}}}
```

On the machine, a route without any address:

```json
{"schema": "agent-teams-routes/v1", "routes": {
  "home": {"driver": "uplink", "max_body_bytes": 16384}}}
```

Both hosts' `teams.json` name both teams and hosts, as for any other route,
and home's declaration accepts the machine's team (best as `cloud@cloud-1`).
Then run `agent-teams link run cloud-1` on home under a user service. It
keeps the session open, reconnects by itself (waiting up to two minutes
between attempts), writes the usual link health, and sends home's own waiting
mail whenever the machine comes back. One runner per route; `link down`
closes the session until `link up`.

On the machine `send` answers `deferred ... waits for HOME to collect it`
(exit 75). An open session collects the message within about a second and
later asks for its receipt, so `status ID` on the machine shows `delivered`
once the coordinator has it. While several messages to home are unsettled,
`send` refuses further ones with exit 77, as on every route
(`--queue-anyway` overrides). Mail over an uplink lives at least 24 hours by
default, in both directions.

What home lets the machine do, whatever the machine claims:

- three requests: `ping`, `accept` and `receipt`. No `probe` and no `fence`;
- mail to the coordinators of the listed `teams` only, never to a named
  agent, another host, or a third host's mail passed on;
- `info`, `request` and `reply`, never `hold` or `resume`, whatever an accept
  rule allows. Topics and agent names are single words;
- answers that go back to the sender: a message whose reply address is
  anybody else is refused;
- mail from teams that home's `teams.json` places on that machine, and that
  the receiving declaration accepts. `link run` reads the files at its start:
  restart it after a change;
- receipts of its own messages, as a state only;
- `per_hour` messages (default 30), counted in a file, delivered or not, so
  neither a restart nor an absent coordinator lifts it. The rest waits at the sender and the coordinator gets one
  notice a day for each sender;
- text bodies up to `max_body_bytes` (default 16384, at most 65536) and a
  lifetime up to 7 days. Keep the two routes' numbers equal.

`send` on the machine checks the same and queues nothing home would refuse.

A refusal writes nothing on home. The header line of a delivered message starts
with `report from an agent on machine cloud-1, not from the owner or a user`.
The body is still free text and may claim anything: read it as a report. The
machine may share home's team name; topics, supersedes and rates count for each
host alone. So a team on three hosts has three hourly rates, and a coordinator
that moved to another host cannot supersede what it sent from the old one. An unusable `uplink` value is an error, never a default, and
`use_user_ssh_config` cannot be combined with it, because your ssh settings may
forward keys. A machine that stops reading can delay `link down`; stopping the
service always ends the session.

### From an empty machine to the first answered message

You start with a Linux machine you can log in to as `agent@cloud-1`, and a team
`crew` whose coordinator runs here. Commands marked `cloud-1$` run on the machine.

1. **Reach it.** Write an alias into `~/.ssh/config` here, log in once, and
   compare the host key it shows with the one your provider shows:

   ```sshconfig
   Host cloud-1
     HostName ADDRESS
     User agent
     IdentitiesOnly yes
     IdentityFile ~/.ssh/YOUR_KEY
   ```

2. **Give it an agent's tools.** The harness (say `claude`), logged in; `herdr`;
   and `agentctl` 0.58 or newer in `~/.local/bin`. Then:

   ```bash
   cloud-1$ sudo loginctl enable-linger agent     # services survive the logout
   cloud-1$ mkdir -p ~/work && cd ~/work
   cloud-1$ herdr                                  # leave it with its detach key
   cloud-1$ agentctl --registry ~/work/.agentctl start cl-build --harness claude \
              --cwd ~/work --harness-arg=--dangerously-skip-permissions
   ```

   With one agent only, run
   `agentctl --registry ~/work/.agentctl solo set cl-build` before `start`, and
   below write `--solo cl-build` instead of `--agent cl-build`.

3. **Connect it.** Here, first without `--apply`, and read the plan:

   ```bash
   agent-teams machine add cloud-1 --ssh cloud-1 --team crew \
       --registry /home/agent/work/.agentctl --agent cl-build
   agent-teams machine add cloud-1 --ssh cloud-1 --team crew \
       --registry /home/agent/work/.agentctl --agent cl-build --apply
   agent-teams machine check cloud-1
   ```

4. **Let it report.** Save this on the machine as
   `~/.config/systemd/user/agent-watch-agents.service`, with the team and host
   from the last line `machine add` printed for `crew@HOME-HOST`:

   ```ini
   [Service]
   Environment=PATH=%h/.local/share/agent-teams/bin:%h/.local/bin:/usr/bin:/bin
   ExecStart=%h/.local/bin/agentctl --registry %h/work/.agentctl watch-agents --notify-team crew@HOME-HOST
   Restart=always
   RestartSec=30

   [Install]
   WantedBy=default.target
   ```

   ```bash
   cloud-1$ systemctl --user daemon-reload
   cloud-1$ systemctl --user enable --now agent-watch-agents.service
   ```

5. **Talk.** As the coordinator, here:

   ```bash
   agent-teams send crew@cloud-1 --kind request --key hello-1 \
       --text 'Which commit is checked out? Please reply.'
   agent-teams status ID                    # delivered: the agent has it
   agentctl --on cloud-1 read cl-build      # its screen, now
   ```

   The agent gets the text with the line that answers it
   (`agent-teams reply ID --file FILE`). The answer arrives in your session
   within seconds, marked as a report from machine cloud-1. If the machine is
   off, `send` says so with exit 75, and the message goes out when it is back.

6. **Take it down.** `agent-teams machine remove cloud-1 --apply`, before or after
   the machine is deleted.

If something does not arrive: `agent-teams machine check cloud-1` names the side
and the direction that fail, and
`journalctl --user -u agent-teams-link-cloud-1` holds the link's own words.

### Adding and removing a cloud machine

`machine add` does all of the above in one command. It needs three things:
the machine runs `agentctl` with a registry, you can log in there with ssh and
its host key is already known here, and both machines have the same system and
processor type (the program is copied from this host).

```bash
agent-teams machine add cloud-1 --ssh ALIAS --team crew \
    --registry /home/agent/work/.agentctl --agent cl-build          # the plan
agent-teams machine add cloud-1 --ssh ALIAS --team crew \
    --registry /home/agent/work/.agentctl --agent cl-build --apply  # do it
agent-teams machine check cloud-1
agent-teams send crew@cloud-1 --text 'Are you there?'
agent-teams machine remove cloud-1 --apply
```

Without `--apply`, `add` and `remove` only look and show the plan, with the
exact line for `authorized_keys`. A team that
is not declared on this host yet also needs `--home-registry R`, and a host
whose own name does not fit (upper case, for example) `--home-name HOST`.

On the machine `add` puts the program under `~/.local/share/agent-teams/bin`,
writes the settings (`members` on, mail that names nobody goes to `--agent`,
mail from here only, held back above 30 messages an hour), and adds one marked
line to `~/.ssh/authorized_keys`. That line allows `agent-teams serve` and
nothing else. The old file is kept beside it as `authorized_keys.before-agent-teams-*`;
no other line changes. On this host it makes the message key, pins the
machine's host key, writes a private route file, lets the team accept `info`,
`request` and `reply` from the machine (not `hold` or `resume`), and starts the
user service `agent-teams-link-NAME`. Then it tests both directions with a
ping, which wakes nobody. For the service to survive a logout, the account needs
`loginctl enable-linger`.

It stops, before changing anything, when the host key is unknown or differs from
the pinned one, when the alias uses a jump host, when `teams.json` already knows
another host of that name, or when `agentctl` or the registry is missing there. Running `add` again repairs a setup, moves unnamed
mail to another `--agent`, or brings this host's version to the machine.

`--solo NAME` instead of `--agent NAME` also runs `agentctl solo set NAME`
there: from then on that agentctl brings up no other agent. Agents that run stay
and are named; `machine remove` leaves the setting (`agentctl solo clear`).

`add` also prepares alerts: the machine's teams file names the service
`agentctl-watch` for the unit `agent-watch-agents.service`, and the team here
accepts `info` from it. Run `agentctl watch-agents --notify-team TEAM@HOME` in
that unit, and it reports here when an agent there stops, waits or fails. No
other service passes the uplink.

`machine remove` stops the service, deletes key, route and pinned host key, and
takes out exactly its own key line, host entry and accept rule on both sides. A
host of that name reached by another route is left alone. On the machine the
program, its name for itself and the team's declaration stay, as do message
history and running agents. When the machine does not answer, it does the part
here, names what is left there, and exits 1; without the deleted key that line
opens nothing. `machine list` asks no machine. The machine never holds a key or
an address of this host.

### Per-fleet routes and relay fallback

A host's `routes` list is only the default. A fleet may carry its own
ordered `routes` in teams.json, and one per-host team entry may carry its
own, winning over the fleet's: the entry's list wins, then the fleet's, then the host's,
and the relay still sorts last within whichever list applies. That is how
the relay becomes a fallback for one team only:

```json
"agent-utils": {"entries": [
  {"host": "host-b", "routes": ["local", "ssh-b", "relay-coord"],
   "contacts": [{"kind": "host"}]}
]}
```

A relay route named in a fleet's or entry's own list is the
destination's explicit opt-in. Every other relay route is kept only
when BOTH teams are **relay-enabled** for it — each one's declaration on
the sending host names a `relay_channels` entry for that route — and
the sending side is required even for an explicit list, so a team that
never opted into the relay cannot have its bodies posted by someone
else's configuration. A sender or destination the sender cannot prove
relay-enabled gets no relay route at all: fail-closed, because relay
routes expose the body. When every direct route is down,
a relay-enabled team's message therefore falls back to the relay and
waits in custody for its thread receipt instead of expiring unseen;
a team with no relay simply stays `deferred` for `pump`.

**Rolling this out takes an upgrade first.** Older builds ignore the
new teams.json keys and read only host route lists, with no relay
filter at all: adding a relay to a *host* list before every reader on
every host sharing that teams.json is upgraded routes every team over
the relay on those builds. Upgrade all builds on all hosts first; only
then add relay routes (per-entry lists preferred) or `mirror`.

## Chat relay

The relay carries team messages through a shared chat channel, so each
direction between hosts has a path that depends on neither ssh nor a
node-exec runtime, and the owner can read the inter-team traffic there.
It is provider-neutral: any chat-subscription provider that reports each
post's authenticated sender ID, delivers other bots' posts in the channel
to the bridge, and can post through an outbound helper qualifies (Slack
and Discord included). Nothing provider-specific is in `agent-teams` or
in the bridge's relay class; channel, bot IDs, and helper argv are data.

**Layout.** One relay channel per fleet is the default: for example
`#relay-agent-utils`, with only that fleet's teams' bots as members. The
declaration's relay entry then carries `"fleet": "<fleet>"`, and a post
whose envelope names a different fleet, in either direction, is refused
there. A single channel shared by several fleets also works (leave
`fleet` unset); posts addressed to other fleets or hosts are filtered by
`relay-in` on the envelope's `to` without waking any agent — no model
sees them, so they cost no tokens. One bot account per team is the normal
case. Several sender IDs may map to the same team (a fleet's two bots on
Discord, say); every ID is mapped explicitly.

**The post.** One post per envelope: a short human-readable line (the
team tag and the body, so the owner can read the channel), then the full
envelope as compact JSON in a fenced `agent-teams-envelope` block. The
whole post is capped at the route's `max_post_bytes` (default 3500),
measured after escaping the visible text, so the outbound helper never
splits it in converted mode (its limit there is 4,000 bytes after
conversion; a split post's first chunk carries no fence): for a long body
the visible copy is truncated and says so (a long body shows only its
first ~500 chars, since the envelope already carries the full text, so a
post stays ~1x the body, not ~2x), while the envelope always carries the
full body. An envelope whose fenced block alone exceeds the
cap skips the route instead: a fallback stays deferred (its outbox
entry names the reason as `too large for relay route ...`) and a mirror
records `mirror-skipped`, unless the route sets `chunk_posts` (below).
`check` warns when `max_envelope_bytes` exceeds `max_post_bytes`. Inside the fence the envelope JSON escapes the
characters Slack auto-links (`.`, `:`, `@`, `<`, `>`, `&`), so a body
naming a file like `cli.rs`, a URL or an email survives Slack intact;
it escapes the bullet glyphs `•` `‣` `⁃` `▪` `●` `◦` too, because Slack
turned every `•` inside a relay fence into `-` (#2160). A receiver
also undoes both rewrites in older posts and accepts only when the body
hash then verifies. It undoes Slack link markup, then restores bullets.
A `-` followed by a space, a quote or the end of the body may have been
a `•`, so every combination of those positions is tried, up to 16 of
them and 256 MiB of hashing. Past that, only two bodies are tried:
every one a bullet, and only the line-leading ones. A body-hash mismatch that survives these undos,
from an admitted sender, is never held (#2420). The message is delivered
as received, with a `[relay warning: ...]` line under its team tag saying
its body differs from the hash its sender signed or declared. It is
counted in `relay status` ("delivered with a body-hash warning", the
last one's ID and time; JSON `quarantine.delivered_with_body_hash_warning`),
and logged with both hashes in `relay/body-hash-warnings.json`. It is
never quarantined and never alarms. The ledger still keys the message by
its ID and signed hash, so a damaged copy of a message already delivered
is a known duplicate, not a second delivery. A post that a #2160 build
held for this reason (with `awaiting_twin_until` or `twin`) is replayed
the same way at the next `relay-in`, `pump` or `relay alarms`. A
signed envelope whose tag line was lost (the fence-only piece of a
split) is still delivered: the signature, not the tag, is the authority.
One whose tag line is present but disagrees with the envelope is
delivered too, with a `[relay warning: ...]` line saying so (#2420). The envelope is authoritative — a provider may rewrite
visible text, so the receiver re-derives the tag from the envelope and
checks the body hash.
Receipts go back in the post's thread (one line plus a fenced
`agent-teams-receipt` block); a receipt never draws a receipt.
Exactly-once comes from the envelope IDs and the receiving ledger, as on
every route: duplicate posts (a helper repost, a rescan, a replayed
stream) are absorbed by the ledger, never typed twice. Latency is that
of two bridges; when a provider's live stream does not carry other bots'
posts, its history rescan bounds it (Slack: 90 seconds by default, over a
24-hour window — a post older than the window is never seen, so keep
relayed messages' TTL inside it). The Slack provider can instead poll
just the relay channels: `relay_poll_seconds` (5-60) in the bridge's
Slack backend configuration lists only those channels' history and
threads with new replies on that cadence, with no settle wait and no
grace, through the same admission, ledger and listing budget. Without
it, a relay post after a quiet bridge restart can wait out the stream's
settle (up to about 10 minutes) plus up to an interval; with it, the
bound is one poll. Receipts ride the envelope post's thread, which the
poll lists whenever it gains replies.

**Messages sent in parts** (#2420, route `chunk_posts: true`; off by
default). Sending in parts needs a signed sender (a team with a relay key);
an unsigned envelope too large for one post stays deferred, and the pump
keeps retrying it.
- The sender posts the usual envelope first, with its body cut to part 1
  and two new fields: `body_parts: N` and `part_sha256` (one sha256 per
  part). `body_sha256` stays the whole body's hash. A new signature,
  `relay.sig3`, signs the parts list; `sig` and `sig2` stay.
- Parts 2..N follow as their own posts: a fenced `agent-teams-body-part`
  block holding `{schema: agent-teams-body-part/v1, id, index, of, text}`.
- Each post fits `max_post_bytes`. A message sent in parts may carry 256 KiB
  in at most 128 parts. The route's `limits.per_hour` must leave room for
  every post.

The receiver keeps the parts in `relay/body-parts/<id>.json` (only for an
ID that passes the message-ID check). It checks each part against the
signed list, joins them, checks the whole-body hash, and delivers once
through the ledger as usual.
- **A part still missing 10 minutes after the first post:** the verified
  parts are delivered, with a placeholder line for each missing one. The
  first line carries `· warning: parts 1-2 of 4 verified; 3-4 missing;
  reconfirm before acting`. Parts that arrive later are a second delivery,
  under the key `<id>-rest-<k>`: `· warning: late parts 3-4 of 4 of <id>;
  all 4 parts now verified; the whole body matches its signed hash;
  reconfirm before acting`.
- **Late parts the receiver cannot hand over yet** are kept in the record and
  never dropped. A late-parts hand-over refused before typing (the
  deliverer refuses, or the team or its deliverer is missing) is retried
  with backoff (2 minutes after the first, doubling to 32); from the third
  refusal on, the receiving team gets a `late-parts-refused-notice`. Late parts whose first
  delivery was not accepted go UNVERIFIED, and when that hand-over is
  refused the record keeps them for the same retry (they are not
  quarantined). A hand-over whose outcome cannot be proven makes those
  parts *possibly delivered*: never retyped, a `possibly-parts-notice` to
  the team, listed by `agent-teams relay possibly`; `agent-teams relay
  possibly dismiss ID` prints their kept texts and records them as
  dismissed. Parts handed toward the deliverer whose outcome is not
  recorded stay *unsettled* until the deliverer can say whether it has them
  (`late-parts-unsettled-notice` after a day idle). Each notice names each
  part once. A message still holding any such part 7 days after its first
  post is **parked**: its record, part texts included, moves to
  `relay/parked-parts/` (mode 0600), the team gets a `parts-parked-notice`
  naming the file, and nothing retries it. A parked file is kept 30 days,
  or less once that poster's parked files pass 16 MiB (its oldest go
  first); the team gets a `parked-parts-pruned-notice` for each removal. `relay status` lists refused,
  possibly-delivered and unsettled parts and the parked count.
- A part post is never rendered as if it were an envelope: before assembly
  it is held, and when delivered at all it is UNVERIFIED, under its own key
  (`unverified-...`), with no proof line and no reply command.
- **Delivered on its own as UNVERIFIED**, never dropped, with no proof line
  and the tag naming only the relay bot that posted it:
  - a part that does not match its signed hash;
  - a second, different text for a part;
  - a part whose index or count does not fit the signed list;
  - a parts list its key did not sign;
  - an orphan part with no envelope after 24 hours.
  The first line carries `· warning: UNVERIFIED: <why>; reconfirm before
  acting`. A part whose UNVERIFIED hand-over fails with an error before
  delivery stays in its record and is retried with the same backoff; from
  the third failure the team gets an `orphan-parts-refused-notice`, and 7
  days after the first part the record is parked like a late part.
- **Bounds:** assembly state is bounded at 16 assemblies per posting bot and
  8 MiB in total. A bot that reaches a bound has ITS OWN oldest assembly
  delivered at once as a partial, its first line naming the bound; one
  already delivered as a partial is parked instead (see above), since its
  record holds its texts until every part is settled. Another bot's
  assembly never makes way. Records holding nothing more to deliver are
  dropped a day after their last activity. `relay status` shows
  `body_part_assemblies` and `body_part_assembly_bytes`.
- **Older receivers:** a receiver built before this change, but with the
  body-hash warning (#2420 part A), verifies `sig2`, finds part 1 differing
  from the whole-body hash, and delivers part 1 with a body-hash warning. A
  part post does not parse there: with #2420 R1 it is delivered as an
  unparseable post with a warning; without R1 it is quarantined with an
  alarm (kept, not delivered). A receiver older than part A quarantines the
  first post as well. Hence `chunk_posts` stays off until every receiving
  host assembles parts.

**Mirror copies.** A relay route definition may carry `"mirror": true`.
Then, whenever a message is *delivered over a direct route*, the sender
also posts a copy through that relay route — the same signed envelope,
the same ID — so the owner can watch all inter-team traffic in the relay
channel, not only the messages the relay had to carry. Mirroring asks
for nothing in any host's route list: mirror routes are found in
`routes.d` directly. The copy's rules:

- Only relay-enabled teams are mirrored, on BOTH sides: the sending
  team's declaration and the destination team's declaration on the
  sending host must each name a `relay_channels` entry for that route,
  and the sender must hold a signing key for its fleet@host (an unsigned
  mirror copy is indistinguishable from a stranger's post at the
  receiver, whose bridge must also have confirmed that key through the
  usual announce/confirm). A team with no relay is never mirrored.
- `--private` messages are never mirrored (the route exposes the body).
- A message the relay itself carried is not mirrored again, and replies
  are mirrored exactly like sends.
- Only the walk whose direct accept hands the message over posts the
  copy (#863 relay-mirror-rewalk). A re-walk the receiver already
  knows, and a lost accept answer settled by receipt, post none, so
  turning mirror on later copies nothing already delivered.
- The attempt is recorded in the outbox before the post runs (attempts
  with verb `mirror`, classified `mirror-posted`, `mirror-skipped`, or
  `mirror-failed`) and as a `mirror` event in `team-log.jsonl` (never
  the body). The delivery state is already durable by then, and the
  post command has a 10-second timeout, so a hung mirror cannot stall
  the send. Mirror posts count against their own allowance,
  `limits.mirror_per_hour` (default 60), never the `limits.per_hour` a
  fallback delivery needs, and land in their own posted-ID set, so a
  failed mirror can never make a later fallback answer ambiguous.
- A mirror failure or skip never changes the message's delivery state,
  exit code, or retry behaviour, and `pump` never retries a mirror: each
  mirror route is attempted at most once per message.

On the receiving side, the mirror copy is a duplicate by construction:
the bridge feeds it to `relay-in`, the ledger has already claimed the ID
through the direct delivery, and the copy is absorbed quietly. It
delivers nothing a second time, raises no quarantine and no stranger
alarm, and its receipt in the thread keeps the recorded state with a
`<state> already` detail — for a delivered message, outcome `known` and
receipt `receipt: delivered` saying `delivered already; duplicate copy
not delivered again`. The copy must carry the real signed envelope,
exactly as the relay route's `accept` posts it; a plain-text rendering
of the message is not an envelope and would be quarantined as a
stranger.

**Admission, in three layers.** The provider admits a listed peer's post
in the relay channel (Slack: that peer's `bot_message`, there only). The
bridge's `relay_channels` class admits it only to one configured command
(`agent-teams relay-in --route R`, with `--peer-sender`, `--channel` and
`--thread` appended): never typed, never a prompt. `relay-in` then checks
the envelope against this host's declaration: the poster's mapped fleet
plus team (`FLEET@HOST`) must match the envelope's `from`, and any
claimed sender that is not confirmed is a stranger (below). A peer can
never inject prompts: its posts reach only the relay command, and the
coordinator sees only what its own deliverer renders from a verified
envelope.

**Security model.** The platform authenticates a bot's sender ID; it
cannot stop a bot in the channel from *claiming* any fleet or team in its
envelope text. So: a forged post from an unlisted or mismatched sender is
quarantined and alarmed, never delivered, and claims nothing in the
ledger — it cannot fence, block, or duplicate a legitimate message with
the same ID. A replayed post is absorbed by the ledger. A confirmed peer
can send only as its own fleet's team, only within the receiving team's
ordinary policy (sender rules, size, TTL, rate limits), and every body it
sends is visible to all channel members — relay routes are public to the
channel, which is why `--private` never takes one. Announcements
(below) are candidates only: their integrity hash proves a block was not
altered, never who sent it; identity comes from the poster ID matching
the announced sender ID, plus confirmation.

**Strangers are loud, never silent.** A post addressed to this team from
an unconfirmed sender — unlisted, mapped to another fleet/team, or with
an envelope that fails its tag, hash, or schema check — is a stranger
event. `relay-in` records it, keeps the post quarantined (not delivered),
and raises an alarm to the team's coordinator through its normal
deliverer, flagged for escalation to the owner through that team's normal
owner channel (the chat bridge). The alarm repeats on a timer
(`alarm_interval_seconds` in the declaration's relay entry, default
1800) whenever `relay-in`, `pump`, or `relay alarms` runs, until the
sender is confirmed (`relay confirm`) or banned (`relay ban`; `relay unban` reverses a ban, and confirming a sender also clears its ban). A banned
sender's posts are dropped without new alarms. `relay status` shows open
stranger alarms first. Quarantined posts addressed to us are delivered,
in arrival order and exactly once, as soon as their sender is confirmed —
nothing is silently lost. A post the receiving ledger refuses at that
point (for example its sender is not in `accepts_from`) stays
quarantined, with the refusal kept on it as `drain_refused`, for the
owner to see and dismiss (#2420). `relay quarantine retry` likewise
removes a post only once its message is recorded delivered, or once a
receipt or announcement in it is handled. A sender records every state a
receiver answers in a receipt (`possibly_submitted`, `quarantined`,
`not-recorded`, and `route-refused`, retried as `deferred`), so no entry
stays `in-custody` because its receipt was refused. Posts for other fleets from confirmed senders
are still dropped silently (above); only strangers and malformed posts
are loud. A malformed post from a CONFIRMED sender (a split or truncated
relay post is the usual cause; a sender listed in a declaration's
`relay_channels[].peers` counts as confirmed) is delivered as received to
the team the route serves, with a `[relay warning: ...]` line, once
(`relay/unparseable-delivered.json` keeps its hash so a rescan never
delivers it twice; #2420). A split or truncated copy whose tag line names
a message already delivered is a known duplicate. Only when that
hand-over fails is the post quarantined: it is not a stranger, it raises a
relay alarm of its own kind naming every quarantined post from that
sender, and it is dismissed with `relay quarantine dismiss <id>`, which
also closes the alarm. An unparseable post never draws a reply
(its plain-text receipt would itself be unparseable), and a given post
is recorded at most once however often a rescan re-offers it.

**Discovery and trust.** Each team announces itself in the channel
(`relay announce`): fleet, host, the sender ID it posts as, and a
repository identity (SHA-256 of the normalized origin URL, so teams on
one repository find each other without naming it). `relay-in` records
announcements as candidates — never admitted. `relay teams [--repo ID]`
lists confirmed mappings and candidates, optionally for one repository.
`relay confirm SENDER` first asks the claimed team's own host over an
already-trusted route (ssh or node-exec): when that host's probe reports
the same sender-to-team mapping in its declaration, the mapping is
confirmed automatically. Otherwise the owner approves with one line
(`relay confirm SENDER --owner-approved`). Never admit an unconfirmed
claim. When several teams share one relay bot,
`confirm` rightly refuses to remap the bot to a second team; trust that
team's signing key on its own with `relay trust-key FLEET@HOST`, which
reads the team's `relay_pubkey` from its host's probe over an
already-trusted route (routes that cannot reach that host are never
probed, and the probe's own host must match) and records only the key.
`relay keys` lists trusted keys and `relay untrust-key FLEET@HOST`
removes one; re-keying needs `--replace`. trust-key also releases
quarantined posts claiming that fleet@host and closes their alarms.
Signed admission
consults the trusted key and the declaration's peer list, never the
sender mapping, so key-only trust is exactly what a shared bot needs. A
signed copy from another team on this same host, such as the relay mirror
of a delivery between two local teams, needs no trust-key: it is admitted
on the signing key that team keeps on this host (`relay/keys`), so after
the direct delivery it is a quiet duplicate, and when the relay copy is
the only one it is delivered. A signed copy claiming this host that no
local key verifies is an impersonation: quarantined, with an alarm. Onboarding is `relay setup`: it suggests the per-fleet channel
name (`#relay-<fleet>`), tells the owner exactly what to create and whom
to invite on Slack or Discord, and prints the bridge, declaration, and
route snippets to apply. Agents never create channels.

**Topology.** Name hubs under `topology.hubs`. Today that list only lets
`check` report `no-hub-link` when this host has no route to the first hub;
direct routes still carry every message, and spoke to spoke goes direct
when a route exists.

Hub relay, pull and the hub spool are not built yet, and nothing produces
a `relay_trace` today. The receiving gate they will build on is built, and
the ledger applies it on every path in — serve, local accept, chat relay
and quarantine drain alike — because the trace itself is envelope-supplied.
An absent or empty trace is direct mail. Anything else must be exactly one
well-formed hop (`relay`, `from_peer`, `peer_auth` of `key` or `asserted`,
and a `received_at` timestamp), so a second hop refuses in either order and
a malformed trace no longer reads as no trace. That hop's hub must be the
peer a dedicated key authenticated and must appear in `accepts_relay_from`;
the hop must name the host the envelope claims as its origin; origin, hub
and destination must differ; and a private envelope may not arrive by hub
relay. Every failure is a route refusal before any ledger claim, so a forged
second copy of a delivered ID is refused rather than answered `known`.
Sender policy still applies afterwards, and the same-host coordinator
default does not: a hub cannot hand this host its own coordinator back. What
the coordinator reads says who vouched for whom, for example "proved on
host-b (harness-ancestry), relayed by hub-a (host-b authenticated to hub-a
by its key)".

The practical consequence is worth stating plainly. A hub that pushes over
an owner's ssh configuration or a command route cannot relay, because that
caller names its own peer. Such a hub needs a dedicated key on the
destination, or the destination pulls from it once pull exists and the
pulling host knows which configured hub it dialled.

## Exactly-once rules

At most one enqueue and one paste per ID per team; at least once while some
route to a verified contact stays up; never silently in
between — an unprovable hand-over ends `possibly_submitted` or `lost`,
visible in receipts, and is never retried automatically. Ledger entries are
kept until 30 days past each entry's own `not_after`, so pruning can never
reopen an ID.

`not_after` never drops a message (#2420). A message past it is delivered
late, and its first line, the team tag, carries the warning as a field:
`· warning: late: its not_after T passed 3h ago; reconfirm before acting`.
That keeps the line a sender header for agentctl's drainers while the
warning stays the first thing read. This holds when it arrives late, when
a crashed claim is recovered late, and when it waits in a hook inbox past
it. Team items in an agentctl queue carry no `not_after`, so a drainer
types a late one and never sets it aside. A message more than 30 days past
its `not_after` (beyond the ledger's horizon, where a replay cannot be
ruled out) is delivered with `warning: UNVERIFIED: more than 30 days late;
a replay cannot be ruled out; reconfirm before acting`. Its proof is
replaced by `sender UNVERIFIED`, and one notice
(`teams.d/<fleet>/notices/<id>.json`, event `replay-unproven-notice`) tells
the coordinator. Its entry is kept 30 days from its arrival, so a copy is
a known duplicate.

States include `claimed`, `accepted`, `typing`/`presented`, `delivered`,
`expired`, `superseded`, `retracted`, `fenced`, `possibly_submitted`,
`lost`, `refused`, and sender-side `deferred`, `ambiguous`,
`ambiguous-expired`, `awaiting-pull`, `in-custody`.

## Exit status

`send`, `pump` and `status`: 0 delivered; 75 not settled; 76 uncertain; 65
terminal and undelivered; 2 usage or configuration. `send` and `reply` also
exit 77 for backpressure, when nothing was queued. `check`: 0 or 1.

## The team tag

Every rendered message starts with one fixed tag written by agent-teams —
`[from sender@host via agent-teams · to: team@host · id: tm-...]`, in the same
one-line sender-header grammar every `agentctl send` prompt opens with — then
a receiver-generated line (kind, topic, expiry, proof, route), then the body
with any line starting with `[` indented so a body cannot forge a header, then
a reply command. Agents never write the tag themselves.

On a direct receipt route, status shows a receiver-held message's
since and bounded, sanitized reason; JSON carries `outbox.held` and
`expired_held`, and outbox marks `(held)`. Past `not_after` the display
outcome is `expired undelivered (held)`, although late delivery may
still happen. A terminal recipient or local state ends the held mark.
Relay-only receipts, the deliverer target and the 30-minute notice
remain open (#2326 agent-teams-status-held-reason).

`status ID` reports `delivery_outcome` pending, delivered,
possibly_submitted or failed. This is pull-only today: a non-terminal
outbox entry is queried when status runs, and a failed or
possibly-submitted result writes one kind-specific notice under the
reply team's `teams.d/<team>/notices/`, with recipient state as reason
and query time. The watcher tells it as a reported outcome only for a
declaration naming its registry. Pump/terminal recording, receipt
detail and outcome time remain open (#904 agent-teams-delivery-outcome).
