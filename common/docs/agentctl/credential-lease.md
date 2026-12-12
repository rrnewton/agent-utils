# Local chat credential lease

The lease is a library boundary for a future credential supervisor. Both
transports use the same supervisor, persistent private directory and lock for
a given public bot identity. The journal contains generation numbers,
transport names and exact process identities. Credential material stays in
the mediator. The library has no command-line or provider wiring.

## Ownership and recovery

| Phase | Required evidence and allowed next step |
| --- | --- |
| Fenced | The mediator proves neither transport can use credentials through the recorded generation. Increment the generation and journal one exact grant intent before asking the mediator to admit it. |
| Granting | The mediator may already hold the exact grant. Reconcile that grant by identity, or release the attempted generation. A different holder cannot take over. |
| Held | The mediator reported this exact exclusive grant and all recorded holder processes were proved live. Release writes its intent before asking the mediator to fence. |
| Releasing | Wait for the mediator to prove both ingress and outbound access are fenced and every prior holder and helper identity to be positively dead. Persist the fenced phase before any new grant. |

Grant and release visit the persisted state under the same lock. A retry uses
the same generation and exact holder. A restart reloads the journal and
reconciles effects through fresh mediator observations. A failed launch still
consumes its generation. Release it before rolling back to the former
transport with a newly prepared process and a new generation. Missing or
unreadable state stops the operation. Keep the lock file and its directory
intact and reopen the same persistent state after supervisor restart.

## Contract for the future adapters

- **Credential mediator.** Make grant and fence compare-and-set effects
  durable across adapter restarts. Approve access only for the exact bot,
  holder and generation. Recheck the process identities immediately before
  provisioning a grant. Report `Exclusive` only for the sole admitted
  grant, and `Closing` while the exact former grant is shutting down. Keep
  adapter calls bounded under the lock. Start any shutdown asynchronously
  and recheck its outcome on retry.
  `Fenced(g)` attests that neither transport can use the credential and all
  connections and helper work through generation g are closed. A stop
  request or missing PID alone cannot establish the fence. Return
  `Uncertain` when proof is incomplete. Apply the same generation checks to
  ingress, historical reads, outbound sends and reactions. Account for
  inherited file descriptors, credential copies and work already in flight.
- **Claude launcher.** Prepare the named session with its Discord plugin and
  ambient access disabled. Prevent alternate launch or plugin configuration
  paths from acquiring the same credential. An exit-only plugin requires
  verified process and connection shutdown, including helpers. The
  coordinator protocol must preserve channel/thread watermarks and settle
  or record ambiguous deliveries before permitting that exit.
- **Bridge.** Prepare the registry, cursor, inbox and outbound ledger with
  provider access fenced. Bind the runner and provider subprocess identities
  before activation. Stop the runner, provider and credential-bearing
  helpers before the other transport can start. Reconcile the fenced interval
  from saved cursors and operation IDs before resuming traffic.
- **Outbound helper.** Require the current mediator grant for each use.
  Register every credential-bearing process in the immutable grant inventory
  before it receives access. Any transient process outside that inventory
  needs mediated calls that keep the credential inside an already tracked
  process. Reject stale work even if a queued request predates cutover.

The local lock serializes compliant callers on the same backing filesystem.
Exact process observations are host-local. Cross-host exclusivity requires
evidence that a single authority mediates every credential-access path and
that all alternative holders are fenced. The local journal supplies no
cross-host certificate and does not authorize designation or retirement.

## Executable local fixture mediator

The Linux library adapter runs in the fixture test executable and accepts one
bounded binary request on a private Unix socket. It holds a singleton lock and
persists the bot's highest mediated generation and active grant separately from
the lease journal. A socket request needs agreement between both journals on
the held grant. On reopen, the mediator recovers that authority under the lock.
An intent that lost its grant acknowledgement stays closed to socket requests
until the supervisor reconciles the lease.

The kernel connection credentials and pidfd identify the original peer.
The kernel credentials on each request must identify that same process, and
its current boot, PID start time and executable must match a listed holder
or helper. Kernels without the required peer pidfd support fail closed.
A fork that inherits an authorized descriptor still sends under its own
process identity and is refused. This proof assumes unprivileged peers in
the mediator's trusted kernel and process namespace. The request vocabulary contains only a
generation, an operation and a numeric fixture ID. Replies contain only
a numeric fixture receipt or refusal. There is no credential retrieval,
arbitrary request forwarding or persistent provider connection in this
adapter. The provider must finish each operation synchronously inside
the mediator before a fence can be recorded. The lease still requires
positive exit of the recorded prior transport and helpers.

The synthetic provider checks a disposable in-memory credential and records
typed channel and thread effects. The fixture checks those records, including
after reopen, reverse and rollback. It gives the child processes no raw
material. This architecture offers no production trust boundary for a
same-user process that can inspect or modify mediator memory or files,
invoke a separate provider, or start another copy in a different root.
Production needs a verified launcher and a credential access boundary
that excludes those paths. A launcher that can retain or export a bearer
token outside mediation is unsupported. Keep cutover fenced until that
access is eliminated or proven revoked by an independent authority. A
lost IPC result also needs reconciliation against the real provider's
receipt ledger before replay.

## Remaining acceptance

Use the provider checklist in [#396 chat-discord-provider](https://github.com/rrnewton/agent-utils/pull/396)
with authorized test traffic, access to a dedicated test bot token and private
test channel, a verified credential and launcher contract, and isolated
registry, bridge state and accounts. Its Gateway lock covers the bot in its configured
state directory. The handover needs one credential authority that covers both
transports, all outbound helpers and every participating host.

Exercise Claude plugin to bridge and bridge to Claude with the same isolated
bot. Preserve inbound message IDs and per-thread cursors across both release
boundaries. Verify the no-holder interval and rejection of competing starts
and stale helper use, then start one transport. Prove channel and thread
inbound delivery, outbound posting to the exact reply destination, native
thread creation and replies in an existing thread. Crash before and after
mediator effects, replay stable outbound operation IDs and confirm receipts.
Show which old deliveries remain uncertain. In each direction, fence the
failed transport and restore the prior transport under a new generation.
The handoff journal still needs to bind these transport receipts to the
prepared successor and its exact route before any production switch.
