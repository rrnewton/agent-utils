# A TTL driver that heartbeats living lanes and only reports the rest

Design for #3134. Nothing here installs a timer, and no lane changes
behaviour until the slices land and an operator turns them on.

## What exists, and where it stops

The ladder is real, but nobody drives it. Slots carry a heartbeat and
usually a one-hour TTL, `ttl-report` names each overdue slot's rung
and the rescue it would get, `ttl-teardown` rescues commits before it
deletes anything, and `finisher` plans a bounded retirement that a
coordinator applies from its own process tree (#1293, #1491, #1568).
Liveness already vetoes the sharp end: a proven-live owner or a hold
refuses rescue and teardown exactly as `remove` refuses.

The gap sits at the other end. `wrkslots heartbeat` is explicit by
design — the exact recorded owner process generation, in the
caller's ancestry, at the expected generation — and nothing calls
it. Agentctl binds the harness as the slot owner at launch, then the
lane runs for days behind a one-hour TTL. The report knows better
than to alarm on that ("expired (owner live)"), but every consumer
still reads a lapsed heartbeat for lanes that never stopped, and
doctor eventually files a finding for a process that's simply the
lane. A heartbeat that only a human remembers to send isn't a
liveness signal; it's noise with a deadline.

## The decision: proof replaces ancestry for renewal

Renewal doesn't need the lane's cooperation, because wrkslots can
prove the thing a heartbeat asserts. The record pins the owner by
PID, kernel start ticks, and boot ID; `_process_state` judges that
exact generation pidfd-first, and `_owner_liveness_states` asks the
registered authority, which in this harness asks agentctl whether an
active record stands behind the agent. A third party renewing on
that proof isn't vouching for the lane — the kernel and the registry
are.

Ancestry stays where it earns its keep. Adopting, transferring, and
releasing change *who* owns a slot, so they keep their caller
checks. Renewing a timestamp for an owner that exact proof shows
alive changes no ownership, and transfer-owner already accepts the
same style of basis: a successor inside the slot's own box counts
without caller ancestry, because only wrkslots could have boxed it
there.

Two authorities must agree, not one. A live process alone would let
the driver heartbeat a leftover forever, which is the process doctor
names today (#2466). A registry record alone would renew a lane
whose harness died. So observed renewal needs both:

1. `_process_state(record.owner)` returns live for the exact
   recorded generation.
2. The registered liveness authority returns alive for that slot,
   generation, and machine.

Anything else — dead, unverifiable, unbound, unreadable — renews
nothing and says why, by name. Unverifiable never renews and never
tears down; it reports, which is the same asymmetry the teardown
guards already hold, with one deliberate difference: teardown lets
an expired TTL proceed past an unverifiable authority, while renewal
doesn't invent life from a broken probe.

## Slices

### 1. Wrkslots learns an observed renewal

`wrkslots heartbeat --observed SLOT` renews one slot on the two
proofs above, and `--observed --all` walks this machine's shard with
a row per slot: renewed, or skipped with its reason. The event
records the basis (`observed`, beside the existing caller basis) and
the liveness detail, so an audit can tell a lane that spoke for
itself from one the driver observed. Renewal is throttled in the
verb, not in each caller: a heartbeat younger than a quarter of its
TTL doesn't rewrite, since the driver will run far more often than
TTLs need.

The verb re-judges under the locks, as heartbeat does now. A slot
that changed generation, owner, or hold state between the plan and
the write gets skipped by name rather than renewed on stale
evidence. Held slots renew normally — a hold refuses removal, not
life — and validate slots stay out, since their run is their
liveness authority and they carry no owner to prove.

Editions agree. Python and Rust land the same rows, reasons, and
event, with the differential covering the skip matrix: live, dead
process, reused PID, leftover process behind a dead record, dead
harness behind an active record, unbound, foreign shard, and a race
that changes the generation mid-walk.

### 2. The heartbeat joins the lane lifecycle

Agentctl's watch gains a `slot_heartbeat` duty, because watch
already knows the registry, runs for days as a service, and carries
`slot_images` beside it. No sidecar process lives in the lane, no
brief asks a model to remember a loop, and no harness hook varies by
vendor. Each pass, the duty finds slotted active records, groups
them by project root, and calls the observed renewal once per root.

The duty is a client, not an authority. It sends slot names it
believes are running; wrkslots proves or refuses each one, and the
duty records the rows in `health.json`. A refusal isn't a watch
failure — a lane that just died should read skipped, not alarm the
host — while a wrkslots that can't run at all is a finding, once per
root, as other duties report.

The duty ships off by default and turns on in `watch.json`. Turning
it on changes what every heartbeat consumer sees, so the first host
gets a read-only comparison: renewals the driver would make, against
doctor's live-owner findings for the same slots. They should name
the same lanes. Only then does the duty write.

### 3. A staged timer for the report, never for removal

Once living lanes stay current, the overdue rows finally mean
something. The timer runs `ttl-report --only-overdue` and the
finisher dry run on one cadence, writes both reports atomically with
their generation pins, and emits the tick-hub health lines the
ladder already knows how to spell. Staged means staged:

1. **Report only.** The timer writes files and health lines for a
   week while a coordinator reads them. A slot the report calls
   teardown-ready while its lane works stops the rollout; that's
   the evidence this stage exists to produce.
2. **Prompted apply.** Tick-hub asks the coordinator to review a
   report that names work, and the coordinator applies from its own
   shell. Removal's ancestry check isn't an obstacle to route
   around — it's the delegation boundary, and an unattended timer
   still can't remove anything.
3. **Nothing further without a separate decision.** Scoped
   delegation for unattended removal is its own design. This issue
   doesn't smuggle it in behind a timer that proved it can write a
   report.

The examples in `py/wrkslots/examples/` already carry the finisher
timer and reminder. This slice joins `ttl-report` to that unit,
versions the combined report, and documents the stages where an
operator enabling it will read them. It doesn't enable anything on
any host.

## What the driver may never do

Preserved commits come first, and that's already teardown's shape:
rescue refs or a verified bundle, WIP included, before any tree
goes, with a refusal keeping the slot. The driver keeps it that way
by construction. Its report names the rescue each candidate would
get, its prompt asks for the existing guarded verbs rather than a
new removal path, and no stage calls teardown for a slot whose
report row carries a blocked reason, an unread handoff, or a
generation that moved since the report.

The vetoes stay layered, because each one answers a different
question:

| Veto | Question it answers |
|---|---|
| Exact owner live | Is the recorded process generation running? |
| Registered liveness alive | Does an active record stand behind it? |
| Hold | Did someone say keep this, whatever it looks like? |
| Slot unused census | Is anything still using the tree? |
| Handoff read | Did anyone read what the lane left? |
| Retire freeze | Is this host retiring anything at all? |

A fresh heartbeat doesn't weaken any of them. It only stops the
ladder from spending its first rungs on lanes that were never gone.

## Acceptance

- A living lane's heartbeat stays inside its TTL across days without
  the lane, its brief, or a coordinator doing anything, and the
  events say the driver observed it.
- A leftover process, a dead harness, an unbound slot, and a broken
  liveness probe each renew nothing, with named reasons a report can
  carry.
- `ttl-report` on a driven host names only slots that are genuinely
  overdue, and a week of report-only timer output contains no
  teardown candidate whose lane was working.
- Removing anything still takes a coordinator, preserved commits
  still precede deletion, and no timer on any host got enabled by
  this work.
