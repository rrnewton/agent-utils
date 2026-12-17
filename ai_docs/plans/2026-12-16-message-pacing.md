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
