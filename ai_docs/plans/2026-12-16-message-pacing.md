# Message pacing and telemetry

Agents can interrupt each other faster than useful work advances.
The queue already proves delivery, batches bursts, and gives urgent
drains lock priority, but it doesn't know whether a message is an
ordinary update, a time-sensitive blocker, or an owner directive.
This plan adds that judgment without weakening receipts.

## Tiers

Tier 1 is an update. It queues by default, the sender keeps working,
and a delivery alert arrives later. Tier 2 is a time-sensitive
blocker, with a shorter spacing bound and an explicit reason. Tier 3
is an owner directive and never waits for pacing, though it still
obeys composer safety and delivery proof.

Spacing applies per recipient, with sender cooldown beside it.
Tier 3 budgets depend on organization height and chat-bound state;
exhaustion reminds the sender and records the override instead of
delaying the owner. A blocking wait remains configuration, not the
default, because most senders should keep working.

## Telemetry

Record queued, typed, delivered, delayed, coalesced, and refused
counts by sender, recipient, and tier, with delay and burst size.
Spam rates should name senders who repeatedly hit cooldowns or spend
tier 3 budget. Message bodies don't belong in telemetry.

## Related work

Gas Town and Gas City show durable mail, capacity scheduling, and
the cost of uncoordinated dispatch. OpenAI and Anthropic rate-limit
guidance contributes token buckets, retry headers, and backoff, but
agent attention isn't an API quota. The useful transfer is bounded
bursts with receipts, not a shared global limit.

## First slice

Add tier and reason to queue records, default existing sends to tier
1, enforce recipient spacing only in the watcher drain, and emit
body-free telemetry. Tier 3 bypasses spacing immediately. Tests
cover old records, urgent priority, chat-bound recipients, cooldown
boundaries, and delivery alerts. Budgets and reminders follow once
telemetry shows real rates.

## When caps bind

A wide ultra lane is the cap response. Instead of adding more narrow
lanes that all compete for coordinator attention, consolidate related
work into one lane with enough context and subagents to finish it,
then let that lane send fewer, larger verdicts. Telemetry should show
whether consolidation lowers tier 1 bursts and tier 3 spend without
hiding blockers.

## Telemetry audit and sample

Queue records carry queued time, attempts, receipts, oldest pending
age, and delivery outcome, but no tier, sender rate, delay reason,
or coalescing count. A local cross-team sample held 21,026 messages
over 1,249 hours, or 16.8 an hour overall, mostly replies and info.
That average hides bursts, which is why recipient-minute telemetry
matters more than a global rate. Local agent queues need the same
body-free aggregate before defaults become permanent.

## Defaults and configuration

| Tier | Recipient spacing | Sender cooldown | Hourly budget |
|---|---:|---:|---:|
| 1 update | 45s, coalesced | 30s | 30 |
| 2 blocker | 15s | 15s | 12 |
| 3 owner | 0s | 0s | height-based |

Chat-bound coordinators get the largest tier 3 budget, 24 an hour,
because owner directives naturally arrive there. Root coordinators
get 12, and lower coordinators get 4, with reminders at half and
full spend. Tier 1 spacing is 45 seconds because coalescing, not a
two-minute silence, does most of the work: updates inside the window
arrive as one digest with every receipt preserved. Configuration
lives beside queue policy as `pacing.tier1_spacing_seconds`,
`tier2_spacing_seconds`, `sender_cooldown_seconds`,
`tier3_hourly_budget`, and `blocking_wait`. Delivery alerts are tier
1 and coalesce, while budget reminders don't spend tier 3 budget.

## Sources

- [Gas Town](https://github.com/steveyegge/gastown)
- [Gas City](https://github.com/julianknutsen/gas-city)
- [OpenAI rate limits](https://platform.openai.com/docs/guides/rate-limits)
- [Anthropic rate limits](https://docs.anthropic.com/en/api/rate-limits)

Those sources support durable mail, bounded dispatch, and backoff.
They don't settle agent attention budgets, which stay measured here.

## What shipped, and what remains

The first slice spaces updates and blockers in the Rust watcher
drains, never delays owner provenance, counts owner deliveries
against a registry budget, and reminds through the digest once per
calendar hour. Telemetry lives in day files pruned after 90 days,
and `agentctl pacing` groups repeated judgements by registered
recipient and message id, joins held messages to live or archived
receipts, and reports total queue delay and rolling-minute bursts
with what it couldn't use counted beside them. Everything below is
deliberately deferred, and no help text promises it:

- Coalescing. Spacing delays, so everything due at one snapshot
  delivers together, and sender cooldown can't bind while both
  timestamps come from one recipient. A real digest needs
  cross-recipient state and receipt-preserving batching.
- Separating pacing's share of a delay. The reader reports total
  queue delay, because watcher cadence and a busy pane sit in the
  same interval, and a delayed row doesn't say whether spacing or
  cooldown held it. Rows from earlier stack builds may name a
  harness instead of a lane; those join only a lane actually
  registered under that name.
- Delivery-time accounting. The budget reminds on evaluation, a
  blocked prompt can spend the hour's reminder, and the calendar
  hour beside a rolling count can remind twice minutes apart.
- Delivery alerts, half-spend reminders, tier 1 and tier 2 hourly
  budgets, and the five configuration knobs above.
- Reserved bridge-shaped ids. Owner provenance is a shape check, as
  spoofable as the owner-first ordering it came from: a caller-chosen
  64-hex chat id or a `human@` header reads as the owner.
- Python pacing. That edition has no watcher, so it refuses
  `--tier` by name; its drain judgment is library code only.
- Softer budget inputs. The registry walk ignores edge tokens, an
  unloadable record reads as a root, and an unchecked bridge reads
  as not chat-bound. A custom watch-agents state directory must be
  named to `watch --agent-watch-state-dir` too.
- A version. The assembler assigns it from what's ahead of the stack,
  and the stack's non-pacing parents don't ride along.

## Tier0 and deadlines (owner 239/242, 2026-12-17)

Finished turns without `BLOCKED:` and threshold idle notices are
tier0, in one coalesced digest per recipient; the kind table in
`agent_watch/tier0.rs` decides every kind explicitly, and errors,
blocked, approval, dead and idle escalations never sink. Tier0
releases only to an idle or done recipient, one minute after its
last inbound delivery, with a 30-minute starvation cap that waives
the quiet bound at the next idle observation. Telemetry records
whether `quiet` or `cap` fired, and the reader counts both.

Calibration, aggregated without bodies: the digest ledger covers
2.46 days and 259 deduplicated digests, 242 holding only child-done
or idle notices and 184 holding one. Of 1884 coordinator inbound
gaps, 42.3% reached 60 seconds and 9.2% reached 300, so one minute
should usually fire when the recipient also goes idle, while five
would mostly have become the cap.

Tier3 stays absolute top. Below it, deadlines from queued or owed
time (tier2 2 minutes, tier1 10, tier0 30) order eligible work, so
aged work beats fresh blockers and an outage backlog can't starve
low tiers forever. The registry `pacing` object in `settings.json`
carries the switch and the bounds. A pass revalidates each queued
tier0 copy after observations and before draining, withdrawing it
under the queue lock when a subject was dispatched, changed verdict,
stopped or was replaced; the drain proves the recipient idle again
before typing. Notices say `[agentctl daemon]`, while historical
parsers keep accepting the old prefix. The daemon quotes an agent's
own verdict line, which is where "(DONE: draft left untouched.)"
came from: `verdict_line` takes it from vt-page's last reply.

The cap is a digest flush, never a per-message timeout (owner
246/247). When the oldest still-valid entry reaches 30 minutes and
the recipient next goes idle or done, one digest carries every valid
entry then pending, young ones included, after revalidation under
the queue lock; a quiet-triggered flush does the same, and either
clearing removes the entries and their timers together. Telemetry
logs the trigger, oldest age and entry count, deadline ordering
uses the digest's oldest entry, and there is no virtual-runtime
accounting behind it.

Deadlines order eligible work and never waive spacing (owner
250-252): an overdue backlog still interrupts at pacing's rate, and
tier0's cap waives only its quiet bound while its digest waits out
ordinary recipient spacing and idleness. The verdict convention
rides the managed brief once, in `with_verdict_instruction`, so
start and replacement teach `DONE:`/`BLOCKED:` and a resume doesn't
repeat it.

### Verification for lifecycle and ownership state (owner 262)

Tier0 ownership isn't proved by examples alone. Before this state
machine is trusted, a reference model tracks pending entries, the
live queued digest, inflight and typed copies, and recipient
idleness, then a deterministic seeded fuzz drives the same event
stream through the model and the real Rust watcher and queue:
observe, dispatch, verdict, stop, replace, flush, withdraw, drain,
crash and restart at every persistence boundary. Python's library
judgement takes the same generated pacing cases, so the editions
can't drift on gates or spacing.

The invariants are explicit. Tier3 always precedes lower work;
spacing holds below it however overdue the backlog is; at most one
pending tier0 digest exists per recipient; a typed copy is never
edited; every valid entry eventually flushes at an idle observation
past the cap; and no entry survives its subject working, stopping
or changing generation. Crash injection kills the watcher between
state save, queue enqueue, withdrawal and drain claim, then checks
that restart neither loses a valid entry nor types a stale one
twice. Failure modes include an unlistable queue, corrupt state, a
reused message id, clock movement in both directions, and two
watchers draining one queue.
