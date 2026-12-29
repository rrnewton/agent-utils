# remote-lane-placement: a cloud lane carries the local disk contract (slot, lease, census, teardown)

Status: design, revision 11, after eight cold reviews and two sibling answers, and one
change the outputs owner's own cold review forced on revision 8 (revision 9 made it,
revision 10 pinned its write points, its freshness proof and its reconciliation, revision 11 closes the seams
between them): an export id covers
**one attempt** and is then spent, so a retry is a new id (section 8; the old text
reused one id per incarnation). The first build is a fake backend, compiled only into
tests, with no provisioning, no credential, no dispatch and no network. Issue: #3484
remote-lane-placement. The interfaces this note shares with the admission, outputs and
census designs (#3485, #3486, #3487) are proposals awaiting those owners and say so
where they appear; #3486 exported-output-channel's cold-review fix (minibeads
`47ed3e4`) now settles the attempt rule below.

Scope, stated once: this is the **disk half** of the local `--slot` contract: a
bounded, declared, leased, counted, torn-down working area. A local `--slot` is
also a boxed launch with containment and a judged working directory. Containment
is not in this design. The one piece of containment it does require is that the
lane runs inside a node-side cgroup created when its session starts (section 4),
and it binds the lane's working directory to the slot. The harness support matrix
changes in the slice that adds the flag.

## 1. What is wrong today

`agentctl start --harness agentcloud` creates a cloud session in one command and
gives that lane none of the disk contract a local lane has. All of it is in code:

1. `--slot` is refused for the cloud harness (`rs/agentctl/src/subagents.rs`,
   "--slot does not apply to harness agentcloud"). No slot, build directory,
   declared writable set, lease or teardown exists for the lane.
2. `agentcloudctl create` creates a session and provisions in one call, and the
   brief rides that same call as `--prompt` (`start_cloud`,
   `rs/agentctl/src/subagents/cloud.rs`). A leading `/goal` is refused there and
   goes through `send`, where ingress consumes it and journals no input; its
   orientation follows as its own send. Creation returns at session existence
   while provisioning continues server-side, so a session ID is not proof of a
   machine or a checkout.
3. `start_cloud` registers the local record before it runs `create`, and treats
   "exit 0 but no session ID" as "a session may exist, check `list` before
   retrying". Any placement design must keep at least that much.
4. `stop` halts and archives the session but does not release the node
   reservation. Its own output says the orchestrator releases it "on its own
   schedule after the halted session goes idle" and points at the reservation
   line of `agentcloudctl inspect --session`. No platform verb extends or releases
   a machine.

The owner asked for parity: a remote lane as easy to start as a local one and as
transient in its disk. While remote lanes escape slots, leases, census and
teardown, disk pressure on a local host cannot shed work to fresh machines.

## 2. Invariants

- **I1, one command.** Placement is a start option (profile or flag). Name,
  brief, effort, `send`, `read`, `status` and `stop` do not change. The
  coordinator never learns the provisioning tool, picks nodes, or writes disk
  manners into a brief.
- **I2, no input precedes the contract.** The session is created with no prompt,
  and no input of any kind (brief, orientation, `/goal`, slash brief) is
  delivered until every contract step has succeeded, so a lane never works in a
  slot nobody bounded.
- **I3, no contract, no lane.** A lane whose contract cannot be established
  refuses, naming the step and what was left behind. What a failed attempt cannot
  release (the reservation) is recorded and kept, never tombstoned while it may
  exist.
- **I4, no lane-created bytes without a clock.** The node timer and the lease
  exist before the lane creates any byte. The adopted checkout, the pinned build,
  the small contract files and the platform's own provisioning exist before the
  clock; the row counts and bounds them from `ready`: the ready reading sets the allocation's `referenced`, so it can only raise the counted figure above face (section 9).
- **I5, one clock.** The lease runs to the earlier of ours and the platform's
  guaranteed time, minus a harvest margin. Renewal is allowed only when the
  platform covers it and teardown has not begun.
- **I6, teardown is one decision, with one driver.** The node's reaper is the only
  teardown executor: it quiesces the lane, exports its outputs (including a rescue
  of the checkout), deletes, and verifies; `stop` writes a request and waits. The
  row stays until the machine is confirmed gone.
- **I7, stop is not release.** `stop` reports a typed outcome and never claims the
  reservation was released. `stop` never halts a session whose export has not
  finished.
- **I8, the node owns its clock, under stated conditions.** After a successful
  start the coordinator may be asleep, disconnected or dead, and expiry still
  quiesces, exports and frees, provided: a node-side credential exists, the
  scheduler survives a reboot, and the lane runs in the node cgroup. Where the
  contract boundary is only an accident boundary, the credential's secrecy and
  the contract's integrity carry that condition in words (section 5).
- **I9, one lane, one lease, one row, per incarnation.** Every record carries an
  incarnation id; a reused lane name or node inherits nothing (section 9).
- **I10, the fake is the contract.** A real backend may add verbs. It may not weaken
  a refusal the fake proves.
- **I11, count before you ask.** A row naming the establish operation exists before
  the backend reserve call. An unknown reservation counts against the cap.

## 3. The adapter surface

A new module `rs/agentctl/src/placement/` (`mod`, `lease`, `census`, `reaper`,
`outputs`, `fake`, `tests`). In the first slice the whole module is `#[cfg(test)]`:
nothing in it is reachable from a shipped binary, so "the fake is the contract"
cannot be selected by accident. It spawns nothing and opens no connection. Every
number the adapter uses comes from a `PlacementPolicy`; no test hard-codes one
outside the worked-example test.

### Verbs

The columns separate what the `agentcloudctl` CLI is known to have from what agentctl
calls today. They are not the same thing.

| Adapter verb | What it must do | In the CLI | agentctl calls today | Gap |
|---|---|---|---|---|
| `reserve` | provision a node from an envspec; report the reservation id and its expiry with a kind | `create --provision --envspec` (a session and a node in one call) | yes | returns at session existence; expiry is not reported to agentctl |
| `observe_platform` | the reservation line: held, gone or unknown | `inspect --session` | printed as a hint in `status` and `stop`, never parsed | needs a lookup by reservation id that survives the session |
| `list` | sessions and attached nodes | `list` | yes | a lagged projection, not proof |
| `ready`, `observe_node` | prove a machine and read it: id, boot id, clock, free bytes, checkout facts, pool readings | none known | no | needs node-level reads |
| `exec` / `copy` | run and read or write files on the node | documented node exec and file verbs | no | whether they work for a provisioned node under an agent identity is the owner's question |
| `halt`, `archive` | stop the session | `halt`, `archive` | yes | session only; the node lives on |
| `deliver` | send each input of a delivery plan | `send-message` (attributed, from inside another session) and the ordinary journaled send with `--idempotency-key` | the journaled send | exists, with a stable key; a leading `/goal` is not journaled |
| `release` / `extend` | give the machine back / lengthen it | none | no | absent by platform design; the trait has no such verb |

### Types and trait

```rust
pub enum Step {
    Preflight, Intent, Reserve, Ready, PinBuild, Probe, WriteContract, StartReaper,
    CreateSlot, Bind, DeliverBrief,                 // establish, in order
    Quiesce, Export, Delete, Verify, ConfirmGone,   // teardown, run by the reaper
}

pub struct Capabilities {
    pub fence: Fence,                 // Cgroup | ProcessGroup | None; only Cgroup is accepted
    pub contract_boundary: Boundary,  // OtherUid | ReadOnlyBind | AccidentOnly
    pub reaper_survives_reboot: bool, // required
    pub node_credential: bool,        // a narrow per-incarnation outputs credential can be minted
    pub contract_pool: ContractPool,  // Bounded | None: a bounded pool for the contract allocation
    pub can_release: bool,            // false for every real backend we know of
    pub can_extend: bool,             // false likewise
    pub expiry: ExpiryKind,           // Guaranteed | NotLaterThan | Unreported
    pub outputs_listing: bool,        // the pinned outputs channel has the operation listing (section 8); required
}

pub trait Backend {
    fn capabilities(&self) -> Capabilities;
    fn reserve(&mut self, req: &ReserveRequest) -> Result<Reservation, Refusal>; // promptless session in a lane cgroup + node
    fn find_by_title(&mut self, incarnation: &Incarnation) -> Result<Vec<Reservation>, Unreadable>;
    fn ready(&mut self, r: &Reservation) -> Result<Node, Refusal>;
    fn pin_build(&mut self, n: &Node, pin: &BuildPin) -> Result<(), Refusal>;
    fn probe(&mut self, n: &Node, plan: &EgressPlan) -> Result<CheckoutFacts, Refusal>;
    fn write_contract(&mut self, n: &Node, c: &Contract) -> Result<(), Refusal>;
    fn start_reaper(&mut self, n: &Node, c: &Contract) -> Result<Armed, Refusal>;
    fn create_slot(&mut self, n: &Node, d: &Declaration) -> Result<NodeSlot, Refusal>;
    fn bind(&mut self, n: &Node, s: &NodeSlot) -> Result<Bound, Refusal>;
    fn deliver(&mut self, r: &Reservation, plan: &DeliveryPlan) -> Vec<InputOutcome>;
    fn request(&mut self, n: &Node, req: &InboxRequest) -> Result<(), Unreadable>; // stop, renew, refuse, begin, revise
    fn halt(&mut self, r: &Reservation) -> Result<(), Refusal>;       // after export, never before
    fn observe_platform(&mut self, r: &Reservation) -> Result<PlatformState, Unreadable>;
    fn observe_node(&mut self, r: &Reservation) -> Result<NodeObservation, Unreadable>;
}
```

There is no `quiesce`, `export` or `delete` on the coordinator-side trait: the reaper
does them (section 5), and the coordinator reaches it only through `request` and
`observe_node`. A delivery plan is an ordered list of keyed inputs, each with an
outcome:

```text
DeliveryPlan { inputs: [Input { kind: Brief | Goal | Slash | Orientation, key, text,
                                journaled: bool, after: Option<input index that must have landed> }] }
InputOutcome = Landed | Failed | Ambiguous | NotSent
```

A leading `/goal` has `journaled: false` (ingress consumes it and journals no input, so
its key buys no history evidence) and is confirmed by the session's goal state read
back, not by history. An orientation has `after` set to the goal or brief it follows,
and is sent only if that input landed. Ordinary and slash inputs are journaled sends
under stable keys (`placement:<incarnation>:<kind>`), so a retry after an ambiguous
send is safe.

Refusals use the admission design's own names for admission-type conditions, not
remote synonyms: `reservation-budget-exceeded` (pool and class, arithmetic with every
encumbrance class, largest admissible request, holders) and its pause-by-doubt
refusal, which names the evidence that is missing instead of reporting a budget
problem nobody proved. Only conditions with no local analogue carry new names:
`IdentityDenied`, `OverCap`, `PlatformExpiryUnreported`, `PlatformExpiryNotGuaranteed`,
`LeaseTooShort`, `NotReady`, `BuildMismatch`, `PublicRepoNoEgress`, `EgressPlanWrong`,
`NoFence`, `NoNodeCredential`, `NoContractHeadroom`, `ReaperNotPersistent`, `OutputsListingMissing`,
`ReaperAbsent`, `NotBound`, `RowWriteFailed`, `NodeWriteFailed`, `DeliveryFailed`, `BeginUnacknowledged`, `Swept`, `Refused`, `TeardownDue` and the `outputs-stranded` outcome. `Refusal { step, reason, detail }` always carries
the step, so a user reads "refused at create_slot: reservation-budget-exceeded, pool
cache needs 40 GiB, node can back 31 GiB; left behind: contract files (kept for the
timer); reservation held, guaranteed until 09:00 ET". `reason` is a closed enum; tests
match it, not text.

### Declaration

```text
Declaration { incarnation, owner, assignment_id, purpose, git_identity,
              outputs: [{ name, path }],      // what the export collects; names unique and never `rescue`, paths relative to
                                              // and inside the slot root, else the declaration is refused; an output absent at
                                              // capture is recorded `absent` in the manifest, never omitted
              allocations: [Allocation] }
Allocation  { category: slot | state | cache | outputs | eden | contract,
              path, pool_id, requested_bytes, adopted: bool,
              enforcement: Quota | Image | ObserveOnly{reason, expires},
              backing: { class judged at admission, image identity } }
```

Enforcement and backing belong to each allocation: one lane can hold a quota'd slot
beside an observe-only cache, and a quota on a sparse image is still ledger-only
backing. Categories may share one pool, so nothing may sum them as if each were a
filesystem. A lane is recorded with what the node can enforce, allocation by
allocation; where it cannot, the allocation says `ObserveOnly` with a reason and an
expiry and claims nothing beyond that. `ObserveOnly` without a reason is a row that
fails to load, not a refusal path.

What bounds an observe-only allocation is the census, which charges the larger of what
was declared and what was observed and flags the overrun, plus one rule that protects
the clock: the `contract` allocation always sits on a bounded pool that observe-only
allocations cannot consume (`Capabilities.contract_pool`), with its files preallocated
at `WriteContract`, so a full filesystem cannot stop the reaper writing a lease
revision or a receipt. A backend with no such pool is refused (`NoContractHeadroom`).
An observe-only exception that expires before the lease raises one ask; expiry of an
exception is an ask, never an action.

What counts as backed, per kind: **Quota**, a read-back of the subvolume identity and a
limit equal to the sidecar on a pool the ledger judges bounded; **Image**, a read-back of
an image that is allocated rather than sparse; **ObserveOnly**, never. Measured free
bytes at `ready` are a necessary floor check and never backing on a shared filesystem,
so an unproven pool yields a ledger-only reservation, not a claim of backing.

## 4. The lifecycle: session, checkout, working directory, delivery, quiesce

**The session is created with no prompt, inside a lane cgroup.** `create --provision`
is the reserve call and carries no `--prompt`; the session sits idle while the contract
is established. Its title carries the incarnation id, which is how an ambiguous create
is found again (section 6). The working directory is bound at creation: `--workspace`
is the declaration's slot allocation `path`, so the harness starts in the directory that
will be the slot. The harness runs inside a node-side cgroup created for the incarnation
when the session starts. That cgroup is the one piece of containment this design
requires: membership survives `setsid` and double forks, so it is the only fence the
timer can rely on. A backend that cannot place the session in one has `fence: None` and
is refused at preflight (`NoFence`). A process-group fence is not a fence and is not
accepted.

**Delivery is a plan.** After the contract stands, the adapter sends the delivery plan
(section 3): brief, orientation, `/goal`, slash brief, each its own keyed input with its
own outcome, an orientation only after the input it follows has landed. This is exactly
how a `/goal` and its orientation already travel today. The fake can therefore represent
a goal that landed while its orientation failed, which today's code handles explicitly.

**The checkout is adopted, not materialized, in slice 1.** The envspec provides the
checkout, and its location, repository and base come from the policy's envspec table. At
`ready` the node reports the checkout's root, remote, base commit, whether it is clean
and its measured size; the adapter refuses (`EgressPlanWrong`) if any identity fact
differs from the plan, and refuses (`reservation-budget-exceeded`, naming both numbers) if
the measured checkout exceeds the slot allocation's `requested_bytes`. The adopted
checkout becomes the `slot` allocation with `adopted: true`, and `WriteContract` writes
it into the manifest as an `adopted` entry with its identity (device, inode, git root
commit), so the reaper may delete it even though creation did not make it. Section 9's counting rule is the only statement of how it is counted: the `ready` reading sets the slot allocation's `referenced`, so it can only raise the counted figure above face. On a lane that proceeds it cannot, because the probe has already refused a checkout larger than `requested_bytes`; the reading is observable on the refused, held row, where it is recorded before the refusal. The declaration's git identity is applied to the
checkout at `CreateSlot`. A repo with no envspec checkout needs a materialize step (a
vendored tree or a mirror fetch); that is not designed here (section 10).

**Quiesce is checkable.** `Quiesce` freezes the lane cgroup (`cgroup.freeze`) or kills
it, then verifies that every process holding an open file under the slot root is inside
the frozen set. A frozen process keeps its descriptors, so "no holder at all" would fail
exactly when the fence worked; "all holders frozen" does not. A holder outside the
cgroup is an escaped writer: the export does not proceed, the holders are named in the
row, the reaper retries, and an ask is raised after the doubt budget. The fake models an
escaped process, since cooperative lanes produce them by accident.

**`halt` never precedes export.** A session `halt` is a platform call, and the platform
may release a halted session's node on its own schedule. Under placement, `stop` writes a
stop request and waits a bounded time for the reaper's typed outcome (section 8); it
halts only after the row says the export finished, and never when the node is
unreachable.

## 5. The node side

I8 is the design's strongest promise, so what runs on the node is stated, not implied.

**The code and its cadence.** `placement::reaper` is a pure state machine over a node
store: it reads the node's own files, the node clock and a narrow credential, and returns
the next files, the actions it took, and a `next_fire`. The pinned agentctl build installs
it as the hidden subcommand `agentctl placement-reaper --incarnation ID --root DIR`, and
`StartReaper` arms a node-local scheduler entry that runs it. The entry is **periodic**,
with a period of at most `poll_interval` (policy, proposal 60 s), so one crashed tick does
not stop the next, and each fire decides which phase boundary is due. Each tick also returns
a `next_fire`, which the census shows and the fake advances to: the tick's end plus `poll_interval`,
brought earlier only by a phase boundary that lies strictly after the end. A phase therefore starts at the first fire at or after its boundary, at
most one `poll_interval` late; the margin's `skew` term pays for that lateness: policy defines `skew = residual + step
allowance + poll_interval`, and validation refuses a policy whose margin does not include it.
**A tick is single-flight**: it holds an incarnation lock for its whole run, including a
synchronous export (a lock the kernel releases when its holder dies, so a crashed tick never
wedges the next), and a fire that finds the lock held skips. The node-side verbs take the same
lock for their whole run. **A tick finishes every phase that is due or ready before it releases the
lock**: it applies the inbox, then runs quiesce, export, delete and verify in sequence, each
starting the moment the one before it succeeds, so no later phase waits for another fire and the
only lateness the margin pays is the scheduler's own, once, at the first fire after `E`. What
waits for the next fire is a named blocked retry: a partial or refused export, an escaped writer,
an unverified delete, and the next convergence of a swept incarnation. A tick computes
`next_fire` from the node clock at its end, after the work, as the formula above says, so it is
future by construction: a blocked retry, a boundary already passed and an export stranded after `H`
(no boundary left) all wait at most one `poll_interval`. The lock
does delay an inbox request, for as long as its holder runs (an export attempt is bounded by its
own deadline: the reaper's client timeout abandons a call that outlives it, section 8), so how long a request waits is the holder's run and not one poll interval;
`begin_wait` and `stop_wait` are the typed timeouts that handle that.
`StartReaper` verifies the entry's period and that its first fire is before the lease end. The scheduler must survive a reboot; a backend where it does not is
refused at preflight (`ReaperNotPersistent`). Slice 1 builds the state machine for real
and ticks it against a fake node store rebuilt from files, advancing the node clock to
each returned `next_fire`.

**One driver for teardown.** The reaper is the only executor of quiesce, export, delete
and verify, whether teardown starts at `effective` or because someone asked for an early
stop. The coordinator never writes `export` or `teardown`. `stop` writes a `stop`
request into `inbox/` (via the backend's `request` verb) and waits a bounded time
(`stop_wait`, proposal: two poll intervals plus the quiesce budget) for the node's typed
outcome; if it does not arrive (an export still running at the deadline is the common case), `stop`
reports `TeardownRequested` with the node's phase showing, and the census row keeps tracking
it. A coordinator and a timer therefore never both start teardown.

**The state, and one writer per section.** A node directory `placement/<incarnation>/`
holds the contract: `declaration.json`, `lease.json`, `manifest.json` (the paths creation
intends plus the adopted checkout, written before the first directory exists), `row.json`
(the node's sections of the census row), `inbox/`, `receipts/` and the credential.

| Section of the row | Writer |
|---|---|
| `platform`, `reservation`, `node` (reachability), `owner`, `purpose`, `plans`, `policy`, `placement.establish`, `delivered_at`, `bound`, `late_ready`, `export_reconciliation`, `contract.chain_anchor`, and the **initial** `lease`, `contract.hash_chain` and intent-stage `allocations` at face, written at contract-write time before any node writes | coordinator |
| once the reaper is armed: `lease` revisions, `placement.teardown_phase`, `begun_at`, `swept`, `refused` (the node's flag), `contract.hash_chain`, `export`, `teardown`, `allocations` (readings, identity, pool, state), `machine`, `contract.reaper`, `observation` | node (reaper), each with a monotonic `node_revision` |

A renewal, an early stop, a `refuse` (abandon a half-built slot), a `begin` request
(delivery may begin; see the sweep) and a lease revision for a clock step are request files
the node applies and acknowledges. When the node applies a renewal it rechecks it
against its own clock (`now < E`, `E' - now >= minimum useful time`, `O' <= G`; the same
strict rule section 7 states), because
inbox latency and clock domains can make a request that was valid at send invalid at
apply; a rejected request is moved to `inbox/rejected/` with its reason, and the
coordinator reads that back.

**A tick's order is fixed.** (1) Read the contract and the lease. (2) Apply the inbox, requests in
the order of the sequence number their file name carries (the request path assigns it with an
exclusive create, so a number another process already took is skipped and none is reused;
directory order is not the contract), each rechecked at apply: `begin` sets `begun_at` unless the incarnation
is swept or refused, a teardown has started (an earlier `stop` in the same inbox included) or
expiry is already due, in which case it is rejected; a renewal or a revision replaces the lease;
`stop` sets the teardown start, except that a `stop` for an incarnation that never began is a
`refuse`; `refuse` sets `refused` unless the lane already begun. (3) Judge the sweep, from the row as
step 2 left it. (4) Judge the warning and expiry against the lease as step 2 left it. (5) Run what
is due: a swept or refused incarnation runs only its manifest convergence (delete and verify, never
a warning, quiesce or export, and its stop outcome is the verified delete); any other incarnation
writes the warning when it is due and runs every due phase of teardown (quiesce, export, delete,
verify). (6) Write the row and lease and compute `next_fire`. So a live coordinator's `begin`,
applied by the first fire past `sweep_after`, wins over a sweep that has not recorded `swept`
yet; an expired renewal still cannot win over `E`, because it is rechecked at apply; a renewal
applied in step 2 governs that same tick's expiry decision and `next_fire`; and a `begin` is
never accepted for delivery in the tick that also starts a teardown.
A `begin` rejected at apply goes into `inbox/rejected/` with a typed reason: `Swept`, `Refused`
or `TeardownDue`. The coordinator reads rejections back on every poll of its `begin_wait`, and
`establish` ends at once with that reason and no input sent, not after the full wait as
`BeginUnacknowledged`. For the one case a rejection cannot cover (a `begin` applied first and a
`stop` from another process applied after it, in one inbox), the coordinator accepts the
acknowledgement only from an observation that shows no teardown started; otherwise it ends
`establish` with `TeardownDue`, again with no input sent.

**Durable writes inside a tick.** Step (6) is the tick's last write, not its only one. Every row
write is an atomic whole-file replace (temp file, fsync, rename, fsync of the directory) that bumps
`node_revision` by one. A mid-tick write extends the contract hash chain only when it changes a
contract file (`declaration`, `lease`, `manifest`), and none of these does; step (6)'s write is
unchanged and still carries `next_fire` and `last_fire`. W0 belongs to step (1); the others to step (5). The reaper writes, in
this order and each before the act it guards:

| Write | When | What it records | What waits for it |
|---|---|---|---|
| **W0** | step (1), after reading the row and before step (2) applies the inbox: it finds an attempt `in_flight` (the incarnation lock is released only by finishing or dying, so its holder is gone) | that attempt becomes `in_doubt` | the rest of the tick |
| **W1** | a window opens (section 8): entering `quiescing` for attempt 1, the start of a later window | `n`, `window_start`, `in_flight`, and `teardown_phase = quiescing` for attempt 1 | the re-quiesce |
| **W1b** | before every call: the first attempt of a window, after its quiesce and capture, or a continuation after a spent answer | `quiesced_at`, `captured_at`, `evidence`, `deadline`, the call's `at`, and `teardown_phase = exporting`; for a continuation also the new `n`, a new entry `in_flight` that copies the window's instants | the call |
| **W2** | the answer comes back, or the call is abandoned, or the attempt closes unsent | the answer (`exported`, `refused`, `partial`, `spent_receipt`, `spent_error`, `in_doubt`, `not_called`), its `reason`, `export.state` as section 8's table says, the receipts set, `remaining`, `left_behind`, the ask counters; for `Exported` with complete receipts, also `teardown_phase = deleting` | delete, a continuation, any later window |
| **W3** | delete finishes, then verify finishes | the existing `teardown.disk` and `teardown_phase` steps | verify, then `torn-down` |

**A failed write ends the tick.** Any failed durable write returns `RowWriteFailed` at once and runs
no later step of that tick, step (6) included, and the tick discards what it held in memory, so a
recorded `Exported` is never persisted by step (6) after a failed W2. The lock is released and the
next tick starts from the file: a leftover `in_flight` becomes `in_doubt` at W0 and a new window
opens. A continuation lives only inside the tick that opened its window: if a tick dies after a
spent W2, the next tick opens a fresh window (its own quiesce included), never a continuation.

A crash is therefore always one of: before W1 (nothing happened); after W1 and before W1b, or after
W1b and before the call (the id never reached the channel; the attempt is `in_doubt` and its id is
never called); mid-call or before W2 (`in_doubt`, and bytes may have landed, which the listing will
show); after W2 `Exported` and before or during delete (the row says `exported` and `deleting`, so
the next fire resumes delete from the manifest and never exports again, and no retry ever meets a
missing slot); after delete (verify resumes). `Exported` is never recorded after the slot started to
go, because delete starts only after W2 returns.

**The sweep, and the begin marker.** Before the first input of the delivery plan, the
coordinator writes a `begin` request and waits up to `begin_wait` (policy, proposal three poll intervals) for the reaper to acknowledge it, and the node
records `begun_at`. That marker ends the sweep's eligibility for good: a lane that then never
confirms delivery just runs its normal lease to a quiesced, exported teardown. A slot with no
`begun_at` within `sweep_after` (policy, proposal 15 min) of the contract being written was
never given a lane. The reaper records `swept` in the node row first, then deletes by manifest
and verifies, with no quiesce and no export. `swept` is terminal: node-side `CreateSlot`, `Bind`
hold the incarnation lock for their whole run, the lock every tick holds, check `swept` under it and refuse
(`NodeWriteFailed`, detail `swept`) instead of recreating bytes behind a timer that has
finished with the incarnation. (`begin` is a request a tick applies, under the same lock; a
swept incarnation rejects it, above.) A slow but live coordinator that crosses `sweep_after`
mid-establish therefore sees its next verb refuse and records the refusal; it cannot leave lane
bytes without a clock. The sweep bounds the crash window between a half-made slot and any later
mark; it is not waiting for `effective`. The reaper never deletes the contract or the node row
(section 6). A swept incarnation keeps converging to verified zero on every later fire, so
even a verb that somehow finished after the sweep cannot leave bytes behind. If the reaper does
not acknowledge within `begin_wait`, `establish` ends with `BeginUnacknowledged`: no input was
sent, the lease keeps running, and a retried `begin` is idempotent whether the lost message was
the request or the acknowledgement.

**The credential.** The reaper must call the outputs channel, so it needs an identity
that channel accepts. This design asks the owner for a narrow, per-incarnation outputs
credential: write-only export into that incarnation's destination, scoped to its salvage
quota, expiring at `C` where one is reported and otherwise at `G` plus the doubt budget (the
reaper keeps retrying an export after `H`, so the credential must outlive the horizon), and
delivered at `WriteContract` into a file readable only by the reaper. The fake enforces the
expiry. It asks for no general exec credential on the node, because that
would be a credential the lane could go looking for. Without one a real backend refuses
(`NoNodeCredential`) at preflight, and the lane is not placed.

**The boundary, and what it honestly gives.** A lane that can rewrite its lease or disable
its timer has no clock. The contract directory therefore sits outside the lane's writable
set: owned by another uid, or in a read-only bind (`OtherUid`, `ReadOnlyBind`). Where the
node offers neither (`AccidentOnly`), the lane and the reaper share a uid, and the design
says so in words: the credential is readable by the lane, and its narrowness is its only
protection; the contract can be edited by the lane, and the hash chain is tamper-evidence,
not a barrier. The chain proves nothing unless something the lane cannot write anchors it,
so the coordinator stores the chain head in the row (`contract.chain_anchor`) at every
observation and compares at the next one; a break is `contract-tamper`, one ask, never a
silent repair. Under `AccidentOnly`, I8 holds for cooperative lanes only, which is the
threat model the master plan already states for cgroup-only lanes. The fake models both
boundaries: its lane handle can write only under the slot root, a write to the contract is
refused under `OtherUid`, and flagged under `AccidentOnly`.

**What the pin installs.** `pin_build` installs or verifies the pinned agentctl build
(version and commit id named in the declaration), which carries the reaper. Those bytes
exist before the clock; they are charged to the `contract` allocation, measured, and bounded by policy.

## 6. The sequence and its refusals

`establish()` runs the steps in order and stops at the first refusal. The declaration,
lease and timer precede the slot because a coordinator that dies between "create slot"
and "start reaper" would leave slot bytes with no clock.

**Preflight** is pure and runs before the intent row and before any backend call. It
judges only what the backend's `Capabilities` and the policy already say: the egress plan
(section 10), the expiry kind (`PlatformExpiryUnreported` when `Unreported`,
`PlatformExpiryNotGuaranteed` when `NotLaterThan` without a policy haircut), `NoFence` (for a
`ProcessGroup` or `None` fence),
`NoNodeCredential`, `NoContractHeadroom`, `ReaperNotPersistent`, `OutputsListingMissing` (the pinned outputs channel
has no operation listing, section 8). A refusal here means
nothing was reserved, so there is nothing to keep.

| Step | What proves it | Refusal reasons | Unwind if a later step fails |
|---|---|---|---|
| Preflight | the capabilities and the policy already allow a placement | `PublicRepoNoEgress`, `PlatformExpiryUnreported`, `PlatformExpiryNotGuaranteed`, `NoFence`, `NoNodeCredential`, `NoContractHeadroom`, `ReaperNotPersistent`, `OutputsListingMissing` | nothing |
| Intent | the intent row with the establish operation id is durable before the backend is called | `RowWriteFailed` (nothing reserved) | tombstone the row |
| Reserve | a promptless session in a lane cgroup, a Reservation id, and the granted expiry; the row moves from intent to reserved | `IdentityDenied` or `OverCap` when the backend answers that nothing was created (tombstone). **Any refusal learned after the backend created something keeps the row**: a grant with no expiry, or `LeaseTooShort` against the `G` actually granted, leaves a held reservation and a cap slot: no contract, no brief, the row kept until `gone`, and the human told why | none possible: the reservation stays held |
| Ready | a Node with id, boot id, clock offset, free bytes and checkout facts | `NotReady` (a session id is not a machine), pause-by-doubt | same |
| PinBuild | the node reports the pinned build id | `BuildMismatch` (expected and actual) | same |
| Probe | the plan's promise holds on the node: the adopted checkout is clean at its base, within the slot's requested bytes | `EgressPlanWrong`, `reservation-budget-exceeded` | same |
| WriteContract | declaration, lease, manifest (including the adopted checkout), node row and credential exist, are preallocated and read back, incarnation matching | `NodeWriteFailed` | none: the contract stays, counted, until the reservation is gone |
| StartReaper | the timer is armed, its period is at most `poll_interval`, and it reads the contract | `ReaperAbsent` | none: nothing to disarm; the contract stays |
| CreateSlot | node admission against the node's pool; the manifest precedes the first directory | `reservation-budget-exceeded`, pause-by-doubt | send `refuse`; the armed reaper deletes by manifest, verifies and records the proof |
| Bind | the harness's working directory is the slot root; its cgroup is recorded | `NotBound`, `NoFence` | same |
| DeliverBrief | only after all of the above: a `begin` request the reaper acknowledged, then the delivery plan, each input keyed | `BeginUnacknowledged` (no input sent), `Swept` or `Refused` (a `begin` rejected because the node had already swept or refused the incarnation: no input sent), `TeardownDue` (a teardown had started or expiry was due: no input sent), `DeliveryFailed` (retry the failed input with its key; an ambiguous one is resolved, not resent blind) | `BeginUnacknowledged` and `DeliveryFailed`: the lane stays and the lease runs. `Swept` and `Refused`: the reaper's convergence deletes the manifest paths and verifies, the row says refused, and the reservation stays held until gone. `TeardownDue`: the node is already tearing down, and the row follows its phases |

**Unwind, one driver per phase.** Before the reaper is armed (a partial `WriteContract`, a
failed `StartReaper`) nothing is deleted and nothing is disarmed: the contract files stay,
counted as the `contract` allocation, until the reservation is gone, so no cleanup verb is
needed. After the reaper is armed, `refuse` is a request the **reaper** executes: it sets its node-owned `refused` flag (the coordinator's `placement.establish: refused` records the same decision on its side), deletes by manifest, verifies, records the proof in the node row, and keeps retrying
an unverified delete at every fire; the coordinator does nothing else. The contract directory
and the node row survive until the node is gone, and the manifest excludes them (it lists lane
roots only), so "delete by manifest" never removes the proof. With nothing left to do, the
reaper's later fires find nothing to do. Every step is idempotent, and a crash between a half-made
slot and `refuse` is covered by the sweep.

**A partly delivered lane is live, not refused.** The delivery plan's outcomes are `Landed`,
`Failed`, `Ambiguous` and `NotSent`. An input whose prerequisite did not land is `NotSent`,
never `Failed`, and a retry never sends a `NotSent` input before its prerequisite lands (an
orientation is not sent without its goal). `DeliveryFailed` is returned when the primary input
(the brief or goal) did not land. It is not an unwind: the contract stands, the lease runs, and
the row shows `delivered_at` empty and one line per input. A goal that landed beside a failed
orientation is a live lane with a recorded outcome.

**The backend may not honour our operation id.** The establish operation id makes our own
retries idempotent, but nothing known about `create` says it accepts an idempotency key,
so a retried create after an ambiguous outcome could provision a second machine. The
adapter never retries a create blind. It keeps today's rule (the record is written before
`create`; exit 0 with no session ID means a session may exist), records `reservation:
unknown`, and runs `find_by_title` for the incarnation id. Because `list` is a lagged
projection, finding nothing cannot settle the row: **an unknown reservation counts against
the cap** and is re-checked on every census pass. A match is adopted. If none turns up
within the doubt budget it becomes one ask, re-raised daily, and never closes itself.
That lookup is unverified against the real tool.

## 7. Lease arithmetic and the timeline

`O` is our lease expiry. The platform reports an expiry of one of two kinds. `G` is a
**guaranteed-until** time and is the only platform time the timeline relies on. `C` is an
optional **not-later-than** ceiling: where it is reported the machine is gone by `C`; where
it is not, the platform may release the node at any time after `G` and `C` is unknown. A
backend that reports neither is refused (`PlatformExpiryUnreported`); one that reports only
a ceiling is refused too (`PlatformExpiryNotGuaranteed`) unless the owner's policy allows
it with an explicit haircut, in which case `G = C - haircut` and early loss is expected
rather than exceptional. A guaranteed expiry does not imply a ceiling.

```text
H          = min(O, G)                       the horizon
M          = quiesce + export + delete + verify + skew      the harvest margin, fixed per lease revision
E          = H - M                           effective: teardown starts here
```

Budgets are policy proposals, unmeasured: quiesce 5 min, export 20 min, delete 10 min,
verify 5 min, skew 5 min, so `M` = 45 min. One timeline, stated once, in offsets from a
teardown start `T0` (`E` for expiry, `now` for an early stop):

| Phase | Window | Deadline carried to |
|---|---|---|
| warn | `T0 - 30 min`, only for expiry | `EXPIRING` written to the declared handoff path |
| quiesce | `T0` to `T0 + 5` | the fence and its holders are verified |
| export | `T0 + 5` to `T0 + 25` | nominal window for the first attempt; every attempt has its own `window_start` and its deadline is that instant plus the quiesce and export budgets, and that is the only deadline rule (section 8) |
| delete | `T0 + 25` to `T0 + 35`, only on `Exported` | |
| verify | `T0 + 35` to `T0 + 40` | |
| skew | `T0 + 40` to `T0 + 45` | spare; ends at `H` |

Worked example: ours 24 h, platform guarantee 24 h granted at 09:00, so `H` is 09:00 next
day and `E` is 08:15. Warn 07:45; quiesce 08:15 to 08:20; export to 08:40; delete to 08:50;
verify to 08:55; skew to 09:00. Early stop at 14:00 runs the same table from 14:00. The table is
nominal: a late first fire or a quiesce that ends early moves the real starts, and the attempt rule
above is what the fake asserts. The worst case holds: a first fire one `poll_interval` late, a
clock step of the full allowance backward, and every phase spending its full budget still end by
`H`, because the lateness and the step are exactly the `skew` term and a tick does every due
phase without waiting for another fire.

| Number | Source |
|---|---|
| `G`, `C` | reported by the backend at `reserve` with their kind; never assumed; `C` may be absent |
| `O` | a **new** lane-lease policy value, default 24 h from start. It is not the wrkslots ladder, which tears down three days past a heartbeat expiry after warn, alarm and stop rungs; remote lanes are for work that outgrew local disk and are bounded per day, and renewal needs evidence of work |
| budgets | proposals in the policy; a real backend measures them before they are trusted |
| `skew` | residual measurement uncertainty plus a clock-step allowance plus one `poll_interval` of scheduler lateness (proposal: 1 min, 3 min and 1 min). A measured offset is translated out of the lease, not budgeted; the allowance is for a future step the offset cannot predict |
| minimum useful lane time, 60 min | proposal: admission refuses a lease whose `E - now` is under it (`LeaseTooShort`, naming `O`, `G`, `C`, `M`) |

**Re-measuring skew** does not silently move an armed teardown. `M` is fixed at the lease
revision that wrote it. If a later observation shows a step larger than the allowance, the
coordinator sends a lease revision that moves `E` earlier; the node applies it in the tick's inbox step and bumps `lease.revision`, and that tick's own expiry decision and `next_fire` use it, like a renewal.

**The policy.** The placement numbers (lane lease, budgets, `poll_interval`, `stop_wait`,
`sweep_after`, `begin_wait`, minimum useful time, doubt budget, contract headroom, envspec table with
checkout roots and repo classes, observation age limit, the unguaranteed haircut, and the export numbers: `export_calls_per_window` (proposal 3),
`export_attempt_detail` (8), `min_export_window`, `stranded_retry` (one hour after `H`), `spent_ask_after` (3),
`refusal_ask_after` (6) and `settle_after` (the export budget)) are a
`placement` table in the one machine-readable pool file the admission design proposes,
and validation refuses a policy where `min_export_window` is not below the quiesce plus export budgets (nothing would ever be called),
or where `export_calls_per_window`, `export_attempt_detail`, `refusal_ask_after` or `spent_ask_after` is under 1,
read at establish and recorded in the row by path and digest. Until that file exists, the
fake reads a `PlacementPolicy` struct with the same fields, and the row records the digest
of its canonical serialization.

**Renewal.** `O` to `O'` is accepted only if `O' <= G`, `now < E` (teardown has not begun),
and `E' - now >= minimum useful time`, judged by the coordinator when it sends and again by
the node when it applies (section 5). It reaches an armed timer as a request in `inbox/`;
the node applies it in the tick's inbox step and bumps `lease.revision`; that tick's own expiry decision and `next_fire` use the new lease, and the acknowledgement is the
coordinator reading back that revision and the timer's next fire. Until then the old lease
governs, and the node never relies on a lease it has not durably received. Renewal evidence
is evidence of work (transcript progress, a running gate ticket, CPU movement), never a
heartbeat nobody sends; can't-tell renews nothing. Nothing extends `G`.

**Clock domains.** The lease file holds instants in the node's clock, and the timer reads
only the node clock. `G` is translated into node time with the offset measured at the latest
observation. A forward clock step on the node runs phases early (the safe direction); a
backward step delays them by at most the step, which the skew allowance must cover. The fake
has two clocks, coordinator and node, each steppable and drifting on demand. The outputs door runs on
the node (section 8), so it adds no clock domain.

Time in code comes from an injected clock. No test sleeps or reads wall time.

## 8. Teardown, outputs, and "confirmed gone"

The reaper runs the teardown (section 5). In order:

1. **Quiesce** (section 4): freeze the lane cgroup, verify every holder is inside it. This is also
   the first step of every export attempt below, not a one-time step: attempt 1's quiesce is the
   `quiescing` phase, and each later window quiesces again inside `exporting`.
2. **Export.** One synchronous export-then-verify call to the exported-outputs channel
   **per attempt** (revision 9). The shape below is still our proposal, but the attempt
   rule is the channel owner's contract, not ours to bend:

   ```text
   export_and_verify(ExportRequest {
       operation_id,      // ONE ATTEMPT: export:<incarnation>:<n>, n counted from 1 (see "One id per attempt")
       lane, owner,       // owner identity that survives the machine (the channel treats owner as opaque, `owner` in its JSON)
       assignment_id,     // the channel's own key for this lane, from the owner record (the listing is keyed by it)
       slot_root, commit, // the commit the lane produced, read after THIS attempt's quiesce
       at,                // node clock, sent as the channel's `--at`; the CLI refuses |at - its own clock| > 300 s before touching the store (`at-outside-clock-bound`)
       window_start,      // node clock: the instant this attempt's window opened, written to the row BEFORE its quiesce
       quiesced_at,       // node clock: when this attempt's quiesce verified; never before window_start
       captured_at,       // node clock: when the rescue and the declared outputs were read; never before quiesced_at
       deadline,          // window_start + quiesce budget + export budget; the only deadline rule
       rescue: Required,  // present, or proven empty (below); each attempt carries its own
   }) -> ExportAnswer
   enum ExportAnswer {
       Exported { objects: [{ name, sha256, destination, expiry }], left_behind: [..] },
       Refused  { reason: Option<request-level>, objects: [{ name, reason }] },  // request-level: export-operation-spent, slot-root-missing, rescue-missing (the owner names more, e.g. rescue-bundle-malformed; any request-level reason we do not know is a Refused: the slot stays and the next window tries a fresh id)
       Partial  { exported: [..], remaining: [{ name, reason }] },
   }
   // The same call can also come back as an ERROR rather than an answer: the owner's general
   // spent-operation error, for a reused id carrying a different payload or another assignment.
   status(operation_id) -> ExportAnswer   // what the channel holds under that ONE id, a spot reading; an id it
                                          // never saw reads as refused with nothing held, not as an error
   list_operations(assignment_id, prefix: "export:<incarnation>:") -> [OperationReading]   // reconciliation (below)
   ```

   The channel collects declared outputs only. **The rescue** is a declared output the
   export cannot skip: local teardown rescues unpushed work to a dated ref or bundle before
   deleting anything, and a remote lane gets no weaker contract. The reaper makes it, after
   quiesce, without rewriting any branch: a bundle of the commits not on the upstream, a
   commit object from `git stash create` for uncommitted tracked changes (it creates a commit
   and touches no ref and no worktree), and an archive of untracked files. The reaper streams them into the channel; any local staging is charged to the `outputs` allocation, which the declaration must size for it. For a clean lane
   with nothing unpushed there is no bundle to make, so "required" means present **or proven
   empty**: an empty rescue is a small record (HEAD, the upstream comparison and a clean
   porcelain status, captured after quiesce) that goes into the receipt. An export with
   neither is `Refused` (request-level reason `rescue-missing`). The bundle goes into the channel (private cold
   storage), never to a public remote, and is charged against a separate salvage quota, not
   the evidence bound, so a lane that filled its evidence quota cannot lose commits to
   arithmetic. Other undeclared bytes stay behind, named with sizes in `left_behind`, and die
   with the slot. Teardown happens once per incarnation, so an id needs no lease revision,
   and a renewal cannot straddle a retry: renewals are refused once teardown has begun.

   **One id per attempt (revision 9).** Revision 8 reused one id for every retry and relied on
   the channel resuming from its journal. The channel's owner found that wrong: after a refusal
   the slot is kept and the lane's files can change (a bundle appears, a handoff is rewritten),
   a destination can vanish, and a proof ages, so answering a second call from the first call's
   journal printed `exported` over bytes nobody had re-read. The contract is now that an id
   covers one attempt, whatever that attempt answered and even if it never returned (no outcome
   event lets the channel tell a crash from a partial). A reused id with the same request answers
   the request-level `export-operation-spent` and collects nothing; a reused id carrying a
   different payload or another assignment fails earlier, as the owner's general spent-operation
   error. The channel no longer has an `operation-frame-mismatch` answer, and this design drops
   it. What follows for us:

   - **The id.** `export:<incarnation>:<n>`, `n` the attempt, counted from 1. An incarnation id is
     non-empty, lowercase letters, digits and hyphens, at most 64 bytes, with no colon (section 9), and
     `n` is a u64, so the longest attempt id is `export:` + 64 + `:` + 20 digits = 92 bytes, far inside the channel's
     bound (an opaque id of at most 512 bytes, no control characters). The closing colon makes the
     prefix `export:<incarnation>:` match this incarnation's attempts only, so no incarnation's
     prefix reaches another's. A test pins the longest id, the charset and the prefix.
   - **A window and its attempts.** A **window** is one pass of re-quiesce, capture and call, bounded
     by one `deadline`. It holds its first attempt and, after a spent answer, **continuations**. Every
     window opens with a fresh `window_start`, so the first attempt of every window (attempt 1 of the
     teardown included) quiesces again and captures after that quiesce; a continuation does not, and
     reuses the window's instants. A window's first attempt runs: (1) **Open**: W1 records `n`,
     `window_start` and `in_flight` (and `quiescing` for attempt 1). (2) **Quiesce**: re-freeze the
     lane cgroup and verify every holder. (3) **Capture**: read the commit, build or reuse the
     rescue and read the declared outputs' manifest, all after (2). (4) **Pre-call write**: W1b
     records `quiesced_at`, `captured_at`, `evidence`, `at` and the phase `exporting`. (5) **Call**
     the channel under the client timeout. (6) **Record** the answer: W2. A continuation runs only
     W1b (a new `n`, the window's instants copied, a new `at`), the call and W2. The reaper never
     calls the channel twice under one id. If it dies anywhere from W1 until W2 has returned, or the
     call returns nothing, the attempt is `in_doubt` (W0 turns a leftover `in_flight` into that at
     the next tick's start), and the next window opens `n + 1`. A row write that fails sends
     nothing and ends the tick (section 5).
   - **Freshness is in the request, and `at` is a node stamp.** The channel's owner confirms the
     window slides: each proof is judged against that attempt's own window, so a retry long after
     the first teardown's timeline is not trapped by it, and a proof carried over from an earlier
     attempt is refused. The request carries the instants `window_start <= quiesced_at <=
     captured_at <= at`, and the deadline. What the channel does with them depends on the rescue:
     for the **proof of an empty rescue** its door checks `captured_at <= at <= window_start +
     quiesce budget + export budget`, so a stale proof or one sent past the window refuses; for a
     **present bundle** it checks neither, the deadline rides in the receipt and refuses nothing, and
     the bytes are verified by hash. So the deadline for a bundle is ours alone: **the reaper checks
     `captured_at <= at <= deadline` itself before every call** (at W1b, a continuation included),
     and a wall-clock step that breaks it abandons the window, `not_called`, reason `clock-step`.
     The client timeout is the only judge of how long a copy runs; the channel's README leaves the
     timer to the adapter, and a copy that uses most of the export budget gets no second clock check.
     A sent `at` is **not an independent arrival stamp.** The CLI requires `|at - mb_now| <= 300 s`
     once, when it builds the mutation, and the supplied instant then becomes the time of every
     event the export writes; with no `--at` the stamp is the clock of the host running `mb`. We
     send `at` anyway, as the node's clock, so that the instant the empty-rescue proof is compared
     with is the one we chose and recorded in the attempt (the journal then carries our window's
     instants, and the fake can step the clock between reading `at` and the CLI's run). Arrival is
     never independently timed. **The door runs on the node** (the outputs owner's
     answer: it collects from a slot root it can read, so it belongs beside the slot), so the CLI's clock
     is the node's own and the 300 s bound is the node against itself. There is no third clock domain: a
     node-clock step between the reaper reading `at` and the CLI reading its own `now` is the only way
     to meet the bound, which is why the fake's CLI reads the node clock again at its own run, and a
     test can step it between the two.
     **The CLI's clock refusal** is `at-outside-clock-bound`, raised by the CLI as an error before
     the store is touched, so the id is **not spent**, no frame lands in the journal and the attempt is
     absent from the listing, and the clock check comes before the spent-id check. It is not a
     returned `Refused` receipt. Our mapping is: the attempt closes `not_called` with reason
     `clock-bound` (its number stays spent so `n` never goes backwards), the same-reason counter in
     `export.asks` advances, `refusal_ask_after` raises the one ask, and the next window retries.
     **Nothing in preflight judges a clock for the channel:** preflight is pure, runs before any
     backend call and sees only `Capabilities` and policy, and with a node-local door there is no
     second host to judge. A node-clock step beyond the skew allowance already moves the lease
     (section 7); the CLI's own refusal is the evidence of a step between two reads, and the ask is
     the guard. `T0` in section 7
     stays the teardown start; an attempt's start is `window_start`, and the first attempt's
     `window_start` falls just after `T0`.
   - **Evidence is ours, and it is source material.** The request carries no manifest, and nothing in it binds the channel's collection to the frozen
     slot: what binds them is the frozen cgroup (the quiesce proof) plus our receipt comparison. The channel
     collects the declared outputs from the slot and hashes each object it lands. Our own manifest,
     read after the quiesce, is what we check the answer's receipts against (a landed hash that
     differs from it makes the answer a `Partial` with reason `receipt-mismatch`). `evidence` is the
     reuse check for staged rescue parts, and it is a sha256 over the **source** material, never over
     the artifacts built from it: the HEAD commit id; the upstream ref and its commit id; the
     sha256 of `git diff HEAD --binary --full-index` for tracked changes, computed in place (a
     `git stash create` commit would carry a creation time and write an object, so an unchanged
     tree would give a new digest); the untracked files as sorted (path, mode, content
     sha256), hashed in place; the bytes of `git status --porcelain=v2 -z`; and the declared outputs'
     (name, path, sha256 or `absent`). Computing it builds nothing. A staged bundle or archive
     records the digest it was built from and is presented again iff the digest recomputed after THIS
     window's quiesce equals it; a commit that matches while a dirty or untracked file beside it
     changed gives a different digest and the parts are rebuilt. `evidence` stays in the attempt's
     row entry and is never sent.
   - **Every step is bounded by the deadline, and no window is starved.** Re-quiesce, capture and
     call share one window. The re-quiesce gets the quiesce budget, capture the rest less
     `policy.min_export_window`, and the call what remains; the reaper abandons a step at its limit
     (killing a child process it spawned, such as `git`), closes the attempt `not_called` (reason
     `step-timeout`) and releases the lock. The call carries a **client timeout** of `deadline - now`:
     at expiry the reaper abandons it (it may still finish on the channel's side, which is what
     `in_doubt` means), records `in_doubt` and releases the lock. So the lock is held at most
     `deadline - window_start` plus one write. That bound is measured on a **monotonic** clock, so a
     backward step of the node's wall clock cannot stretch it, and a step that would put
     `quiesced_at` before `window_start` abandons the window (`not_called`, reason `clock-step`).
     Before **every** call, a continuation included, the reaper checks `deadline - now >=
     min_export_window`; otherwise the window ends and the attempt closes `not_called` (reason
     `window_spent`), because sending a known-expired export would only spend an id.
   - **Spent answers.** A reused id is answered two ways, and the design records which without
     trying to tell more: `export-operation-spent` in the receipt (the same request) or the owner's
     general spent-operation error (another payload or assignment under that id). Each window
     carries a new `window_start`, so a counter behind the channel will usually get the general
     error; neither answer proves another writer, and `spent_error` does not rule one out either.
     Revision 8's definition of "the same request" is gone because the owner dropped the frame; the
     classification is the channel's. W1b precedes every call, so the counter can only be behind
     after a node row restored from an older copy, and a restore also resurrects that copy's phase,
     receipts and attempt list, which this design does not repair: a `node_revision` that goes
     backwards is refused as stale (section 9) and is the real alarm. On either answer the attempt
     closes `spent_receipt` or `spent_error` (W2, `export.state` unchanged) and the reaper
     **continues** inside the same window: W1b writes `n` as one past the highest id in its own list
     and re-presents the window's instants and evidence with a new `at`, at most
     `policy.export_calls_per_window` calls (proposal 3) and never past the deadline. The owner
     confirms this works, since its door frames ids rather than requests and dedupe re-reads sources
     and destinations, though the proof still has to sit inside that window (only `at` is new). A
     counter k ids behind needs `ceil(k / export_calls_per_window)` windows, and after `H` a window
     opens only every `stranded_retry`; the design tolerates being a few ids behind, not hundreds.
     `policy.spent_ask_after` consecutive windows (proposal 3) that end `spent_*` raise one ask
     naming the counter and the last id; the count lives in the row (`export.asks`), not in the
     D attempts of detail.
   - **Cadence, and one due rule.** A window is **due** when teardown has begun and no window has
     opened yet; on every fire while `now < H`; and after `H` when `now - window_start(last window
     opened) >= policy.stranded_retry`, the instant persisted in the row. At most one window opens per
     fire (continuations belong to their window). The last answer never decides *whether* a window
     opens, only what it finds; an escaped writer's `not_called` follows the same rule. A fire with no
     window due does no export work, but step (6) still writes the row as it always does, carrying
     `next_fire` and `last_fire`, and is where `stranded` is set: at the first tick at or after `H`
     whose `export.state` is not `exported` (from `none` too), whether or not a window is due, and
     `stranded` stays until `exported` replaces it. A stranded export therefore still wakes every
     `poll_interval`.
   - **Refusals that never end.** `policy.refusal_ask_after` consecutive attempts (proposal 6)
     answered with the same request-level reason, known or not, raise one ask naming it (an expired
     node credential refuses the same way every time); the count and the reason live in the row
     (`export.asks`), and the ask never stops the retries.
   - **What an answer does to the row.** `receipts` is a set keyed by (name, sha256) that only grows: a
     refusal after a partial never erases receipts. Each answer sets `export.state`, `remaining` and
     `left_behind` as the table below says. `Exported` counts only after the reaper checks the
     receipts, this answer's plus every earlier one, against THIS attempt's manifest and rescue by
     name and hash, because the channel may attribute deduplicated bytes to an earlier operation;
     an object with no receipt makes the answer a `Partial` with that name in `remaining` (reason
     `receipt-missing`).

     | Answer | `export.state` after W2 | `receipts` | `remaining` | `left_behind` |
     |---|---|---|---|---|
     | `Exported`, receipts cover the manifest | `exported`, and phase `deleting` | add the answer's objects | cleared | the answer's |
     | `Exported`, receipts do not cover it | `partial` | add the answer's objects | the uncovered names, reason `receipt-missing` | unchanged |
     | `Partial` | `partial` | add `exported` | the answer's (name, reason) | unchanged |
     | `Refused` | `refused` | unchanged | the per-object (name, reason); the request-level reason goes in the attempt's `reason` | unchanged |
     | spent (either kind), `in_doubt`, `not_called` | unchanged (`none` until a real answer) | unchanged | unchanged | unchanged |

     Once `stranded`, `refused` and `partial` answers leave the label alone (their receipts and
     `remaining` still update) and only `exported` replaces it. A call that crosses `H` follows
     the table like any other; step (6) sets `stranded` as above.
   - **The row stays bounded.** Attempts grow with every window for as long as the node lives, so
     the row keeps `n` (a u64, at most 20 digits) and the detail of the last D attempts, where D is
     `policy.export_attempt_detail` (proposal 8, at least 1); older attempts are the ids `1..=n-D`
     (none while `n <= D`), which is enough because an id is derived from `n`. Everything a counter
     or a reconciliation needs beyond that is in `export.asks` and the receipts set, not in the
     attempts.

   **What a fire does with the export.** One precedence: (1) `export.state = exported`: no window, delete
   resumes (a restart after delete began never exports again). (2) Otherwise W0 has already made any
   leftover `in_flight` an `in_doubt`. (3) Otherwise, if a window is due (the cadence rule), open
   `n + 1`: a first attempt for the first window, and for every later one whatever the previous
   attempt left (`in_doubt`, `not_called`, refused, partial, spent, or a stranded export). (4)
   Otherwise do no export work. Step (6) then sets `stranded` as above. The answer table above
   says what each answer does to the state, and nothing else decides it.

   There is no `Lost` answer: a synchronous call on a vanished node returns nothing. When the
   platform later reports the reservation gone, the coordinator reconciles by the channel's
   **listing** (minibeads `9b88d71`, "list every framed export", carried by agent-utils pin
   `cb7e531233`): the operations the channel framed for the lane's `assignment_id` whose id starts
   with the literal prefix `export:<incarnation>:` (the closing colon matters, and a longer
   incarnation starting with the same text stays out). It is one locked journal snapshot, in
   journal order, each entry that operation's whole status reading. It guesses no id: a call that
   never arrived (an attempt that died before the call, or closed `not_called`) is not invented, a
   spent id appears once with what its attempt holds, and refused and partial attempts stand beside
   exported ones. A listing that ran exits 0 whatever the attempts did; an unknown assignment exits
   1 and an unreadable journal refuses the whole listing rather than shortening it. A channel pin
   that predates the listing is refused at preflight (`OutputsListingMissing`, judged from
   `Capabilities.outputs_listing`), since the loss report rests on it.

   **The listing's entry type**, which the first slice's fake builds and the code step maps from
   the owner's JSON (a field the owner's reading lacks is a question to the owner, not an
   invention):

   ```text
   list_operations(assignment_id, prefix: "export:<incarnation>:") -> [OperationReading]
   OperationReading {
       operation_id,
       frame: { manifest: [{ name, sha256 | absent }], rescue: present | empty | missing },
       reading: all | some | nothing,        // the channel's own, relative to this operation's frame
       objects: [{ name, sha256, destination, expiry }],
       remaining: [{ name, reason }],
       refusal: Option<request-level reason>,
   }
   ```

   **What the reading says**, in the coordinator's terms, over the listed operations:

   - **`all`**: there is one frame (one listed operation's manifest and rescue, which was taken at
     one quiesce) whose every manifest entry that has a hash is held by name and sha256 under *any*
     listed operation, and whose rescue is held (a bundle by hash, or an empty-rescue record).
     Coverage is by hash and not by operation, because the channel attributes a deduplicated object
     to one operation, so a verified export is not reported `some` for that reason. Two frames'
     manifests are never combined: an old rescue joined to outputs no single quiesce saw is not
     `all`. A manifest entry recorded `absent` at capture is never covered and never counted as
     missing bytes; it is reported in `missing` with reason `absent-at-capture`.
   - **`some`**: no frame is covered, but at least one object is held. **`nothing`**: none is held,
     which includes an empty listing.
   - **`best_operation`**: the frame covering the most manifest names, ties going to the later one
     in journal order; none when the listing is empty.
   - **`objects`**: every held (name, sha256, destination, operation id), keyed by that whole tuple
     so two declared outputs with identical bytes both appear: this is where the recoverable
     bytes are. **`missing`**: the best frame's uncovered entries (name, sha256 where known,
     reason); for an empty listing, the declaration's outputs by name with reason `never-framed`,
     and the rescue.

   **The journal is the node's, and its durable home is open.** With the door on the node, the
   store and journal the listing reads today live in a checkout that will not outlive the node, and
   nobody has designed their home. This design does not assume a durable remote store. It models the
   journal as a node file in the contract directory (exempt from delete, section 8 step 3) that the
   reaper copies out with the outputs at each W2, before any delete, and that the coordinator
   reads the listing from once the node is gone. The reading therefore says **as of** the last
   harvest (`journal_as_of` in the row): exact for every operation the copy frames, blind to attempts
   after it, and a node lost before its first harvest leaves the coordinator with no journal and
   `channel_holds: unread`. The durable home for the journal is a decision between #3484 and
   #3486 (section 14), and a stronger one would remove the as-of caveat.

   **A listing is a snapshot, not a final state.** An abandoned call may still finish on the
   channel's side, so a reading taken before every call the coordinator can name has certainly ended
   is provisional. `settle_at` is the later of the last attempt deadline the coordinator can name
   from its last observation (or, for an attempt it saw `in_flight`, that observation's
   `node_reported_at` plus the window length) and the `gone` observation, plus
   `policy.settle_after` (proposal: the export budget). Until `settle_at` a successful listing is
   stored with `settled: false` and read again on each census pass; after it, one successful
   listing settles. A listing that errors leaves the row as it was with `settled: false`, and if
   nothing was ever read, `channel_holds: unread`; it never settles `nothing` from an error. The
   row is a tombstone after `gone` and its loss report is never pruned (section 9), so `objects`,
   `best_operation` and `missing` are what a person reads later to find the bytes.
   `export_reconciliation` is coordinator-written; the node's `export` section stays the node's.
   The lane's **`assignment_id`** is the channel's own key for it (`owner` stays opaque, spelled
   `owner` in its JSON). It is a coordinator-written row field beside `owner`, not inside that exact-key
   record, whose keys wait on the admission and ledger owners; it is also carried in the
   declaration and in every export request, so the listing is keyed by something the row actually
   holds. The ledger shape behind it is not agreed between the outputs and ledger owners, so
   nothing here builds on more than those two names.
3. **Delete,** only on `Exported`: first kill what is left in the frozen lane cgroup, because a frozen
   process keeps its descriptors and a process holding a deleted file keeps its bytes; then the lane roots (slot, including an adopted checkout, state,
   cache, outputs, eden) with bytes before and after. The contract directory and the node row are exempt: they survive until the node is gone.
4. **Verify.** Bytes under the lane roots are zero; anything left names its path and holder. A
   verify that cannot prove zero is `deleted-unverified`, never verified.
5. **Halt**, by the coordinator, only after the row says the export finished. **Confirm
   gone**, a separate later check.

`Refused` and `Partial` keep the slot and the row standing, and the reaper retries every fire,
each retry a fresh attempt id, until the horizon `H`. Only when `H` arrives with the answer still not `Exported` does the
export become `stranded`, and the reaper does not delete even then: the platform may release
the node at any time after `G`, so deleting early buys nothing and destroys the only copy of
whatever was not exported. Bytes keep counting until `confirm_gone`, and the named objects are
the loss report. This matches the admission design's rule that expiry is not deletion. The
reaper keeps retrying after `H` while the node lives, at the slower `policy.stranded_retry`
cadence; the label changes once, at `H`.

### Confirmed gone, and doubt

`reservation.state = gone` needs a successful `observe_platform` whose answer is a positive
"not found" or "expired" for this reservation, **at any time**. A platform that answers
"expired" before `G` ends the row's reservation occupancy then; the design does not hold a cap
slot because a clock says the machine should still exist. An answer that errors, times out or
is ambiguous is `unknown`, never gone. The node's reachability is a separate answer
(`observe_node`, section 9), so a platform that says "held" beside an unreachable node is
`reservation: held, node: unreachable`, and a node failure never poisons the platform axis.
Before `G` an unknown costs nothing, since the bytes are counted anyway. The doubt clock starts at the first unknown answer at or after `G` (or `C`, where one was reported); for a reservation whose `G` is not known, as after an ambiguous create, it starts at the first unknown, which is the intent row's time; after
`doubt_budget` (proposal: 6 h) the row becomes one ask: owner, machine, the last good
observation, what is still counted and the commands to re-observe or to close the row by hand
with a named reason. It is re-raised daily and never auto-closes.

### `stop` outcomes

`stop` writes the stop request, waits up to `stop_wait`, and returns a typed outcome rendered
from the node row:

```text
DeletedVerified     stopped: disk deleted and verified (7.9 GiB); reservation held, guaranteed until <G> (it cannot be released early)
ExportIncomplete    stopped: export refused/partial (3 objects remain: ...); the slot is kept; the node timer keeps opening export windows (every fire until <H>, then one per `stranded_retry`); nothing was deleted; the session was NOT halted
EscapedWriter       stopped: quiesce found writers outside the lane cgroup (pids ...); nothing was exported or deleted; the session was NOT halted
TeardownRequested   stopped: teardown requested; the node is in <phase> (an export still running is the common case) and has not finished within the wait; the session was NOT halted; census row kept
HaltedDiskPending   stopped: export finished and the session halted; disk NOT verified deleted (cache: 1.2 GiB held by pid 4242); the node timer retries
NodeUnreachable     stopped: node unreachable; the session was NOT halted (a halt before export can lose the node); the node timer acts at <E>; census row kept
StateUnknown        stopped: reservation state unknown; census row kept
```

The test asserts the typed outcome and that the renderer never *claims* a release
(`release_claimed` is always false and no rendered line says the reservation "is", "was" or
"has been" released); the clause "cannot be released early" is permitted.

## 9. The census row, and incarnation

The coordinator's record of a placed lane mirrors node facts and adds observations. It is not
the ledger (the node's own sidecars stay authoritative for node admission) and not the census
(which derives its rows from this record). Three objects stay apart in it: the placement
lifecycle, one allocation entry per node sidecar, and the observations that say how each number
was judged. Its schema is a **proposal awaiting the census and ledger owners**; it already
reflects the census owner's review. Section 5 gives the single writer of each section.

One file per incarnation at `.agentctl/placement/census/<incarnation>.json`: a flat directory of
its own with no lane name in the path, since a lane name there only invites reuse confusion.
Exact keys, strict types and fail-closed loading, as the sidecar has them; the only place an
unknown key may live is an opaque `extensions` object.

```text
{ schema: "agentctl-remote-lane-row/v1", rule_version,
  incarnation, establish_op_id,
  owner: { kind, registry, agent, slot, run_id },     // the admission design's exact-key record
  purpose: "#3484 remote-lane-placement",
  backend,
  platform: { reservation_id, session_id, machine_id,
              expiry: { guaranteed_until, not_later_than: optional } },
  machine:  { boot_id, reboots, clock_offset },        // node-written observations

  // axes, so no single enum erases history
  placement:   { establish: intent | reserved | ready | armed | slotted | live | refused,   // coordinator
                 teardown_phase: none | quiescing | exporting | deleting | verifying | torn-down,  // node
                 delivered_at, bound, late_ready,
                 begun_at, swept, refused },   // begun_at, swept and refused are node-written
  reservation: { state: held | gone | unknown, last_inspect, doubt_since },   // the platform's answer
  node:        { reachable: yes | no | unknown, last_seen },                 // the node's answer
  assignment_id, channel_owner,                                               // coordinator; the channel's key for this lane and its opaque owner
                                                                             // (beside `owner`, which stays the admission design's exact-key record)
  export:      { state: none | exported | refused | partial | stranded,      // set only as section 8's answer table says
                 n,                                                       // u64: the highest attempt opened; id = export:<incarnation>:<n>
                 attempts: [{ n, operation_id, window_start, quiesced_at, captured_at, at, deadline, evidence,
                              answer: in_flight | exported | refused | partial | spent_receipt | spent_error
                                      | in_doubt | not_called,
                              reason }],        // the last D (policy); older ones are the ids 1..=n-D, none while n <= D
                                                // reason: a request-level refusal, window_spent, step-timeout, clock-step,
                                                // clock-bound (the CLI's pre-store at-outside-clock-bound), escaped-writer
                                                // (with the holders' pids), client-timeout
                 asks: { refusal: { reason, count, raised }, spent: { windows, raised } },   // counters live here, not in the attempts
                 receipts: [{ name, sha256, ref, operation_id }],          // a set keyed by (name, sha256); only grows
                 rescue: present | empty | missing,
                 left_behind: [{ path, bytes }], remaining: [{ name, reason }] },   // node
  export_reconciliation: { channel_holds: all | some | nothing | unread,    // coordinator, after gone
                           settled, read_at, settle_at, journal_as_of, best_operation,
                           objects: [{ name, sha256, destination, expiry, operation_id }],
                           missing: [{ name, sha256, reason }], at },       // provisional while settled is false
  teardown:    { disk: not-started | pending-delete | deleted-unverified | deleted-verified, proof },

  lease:    { ours, guaranteed_until, effective, revision,
              margin: { quiesce, export, delete, verify, skew }, renewal_rule },
  contract: { boundary, hash_chain, chain_anchor, reaper: { armed, next_fire, last_fire } },
  policy:   { path, digest },
  plans:    { egress: EgressPlan, build_pin, base_commit, dirty },

  allocations: [{
      reservation_id, pool_id, kind, category, path,        // pool_id and identity are absent at intent
      identity: { device, fs_uuid, inode, mount_id, subvolume_id },  // where they exist
      state: reserved | live | pending-delete | released,   // released: verified deleted
      face_bytes, ceiling_bytes, limit_bytes,               // Bytes | Gap | null
      allocated, referenced, exclusive,                     // Bytes | Gap
      adopted, enforcement, backing: { class, image },
      attribution: provable | inferred | unattributed }],

  observation: { node_revision, node_reported_at, observed_at, age_limit },
  recorded_at, tombstoned_at, extensions: {} }
```

**Two occupancies, not one.** The row yields two derived figures and never a stored total.
*Disk occupancy* is the sum of counted bytes over allocations, under the named `rule_version`:

```text
counted(a) = 0                                         if a.state == released
           = max over the PRESENT figures of
               { face, last known referenced, limit }  otherwise
```

`face` is always present and is the floor: it is `requested_bytes` at intent, before any
node-local `pool_id` or identity exists. A `Gap` referenced contributes its last known value,
or nothing if none was ever read; a null `limit` contributes nothing; a gap never reads as zero.
This is the admission design's rule (a sidecar counts at face as a floor, more when its qgroup
references or allows more) with its delete filter stated: a root whose deletion was verified is
`released` and counts nothing, while the `contract` allocation keeps counting until the row is
gone, since receipts live there and the coordinator may read them days later. Exclusive is kept,
labelled the predicted return of a deletion, and is never charged: charging it would re-sell
shared and reflinked bytes. *Reservation occupancy* is one cap slot per held **or unknown**
platform reservation, from the moment it exists until it is `gone`, whatever the disk reads.
Each consumer judges one: the **platform cap** (`OverCap`) judges reservation occupancy;
**node-local pool admission** judges disk occupancy on its own pool; **local pools judge
neither**, since node bytes were never local bytes. The census reports both. Reservation
occupancy is why a reservation stays counted after a verified delete, and why an `exclusive` of
zero at reserve or after delete never means free.

- **A gap is not zero.** Every measured figure is `Bytes(n)` or `Gap(reason)`: unreachable node,
  no qgroup, unreadable tree, platform or node observation error, unreadable holders (counted the
  way the cleaner counts them), or a reading older than `age_limit` (stale). An unreachable node
  keeps counting at its last known figures with the gap showing; this covers `ObserveOnly`, where
  `limit` is null and the pool is never backed.
- **Platform and node are two answers.** `observe_platform` and `observe_node` fail
  independently, so `reservation` and `node` are separate axes and each has its own gap.
- **Live** keeps the admission design's meaning: the subvolume is present, its id matches and its
  limit equals the sidecar's. `delivered_at` records the brief separately, because a slot can be
  live on disk while no lane ever started.
- **Axes coexist.** A reservation is `held` from the moment it exists, so `held` plus
  `deleted-verified` plus an unknown node observation is an ordinary row; `stranded` sits beside
  `held`. The old linear states have homes: late-ready is `placement.late_ready` on a `refused`
  row; a lane that was unwound and verified is `refused` with `deleted-verified`; `stranded`
  reaching `confirm_gone` is a tombstone with its loss report.
- **Intent first.** The row is written, carrying the establish operation id, before the backend
  reserve call. A definitive refusal that proves nothing was created tombstones it; an ambiguous
  outcome, or a refusal learned after the backend created something, leaves it standing. The
  census counts active rows.
- **Gone is a tombstone.** The row gets `tombstoned_at` and the census stops counting it. It moves
  to `census/tombstones/`, a directory of its own, and is kept for the census owner's retention. A
  tombstone whose `remaining` is non-empty, or whose reconciliation shows the channel holds less than
  was declared, is never pruned without an explicit acknowledgement, because the loss report
  outlives the machine.
- **Attribution** keeps antlir's meanings and gains evidence. Provable needs the declaration and
  manifest read back with the target identity matching; inferred is a likely owner; unattributed
  names a path and a pool only. Undeclared bytes found on a node get their own row, keyed by machine
  id and path (a reboot must not duplicate it), and are never filed inside a lane's incarnation. The
  reaper deletes only what its manifest proves, adopted checkout included. `left_behind` is
  different: bytes under a slot the lane owns that its outputs did not declare; they die with the
  slot and are listed with sizes.
- **Identity.** `owner` is the exact-key record the admission and outputs designs are agreeing;
  `purpose` lets a refusal name holders in words. The establish operation id doubles as the bundle
  id across pools; each export attempt has an id of its own (`export:<incarnation>:<n>`), separate
  from it. Platform reservation and session ids are
  recorded outright.
- **Observations are ordered by revision, not by clock.** `node_revision` is monotonic on the node,
  and an observation is accepted only with a revision greater than the stored one, so a skewed clock
  or a replayed report cannot win. Timestamps are advisory.
- **Who refreshes.** The coordinator-side census pass pulls both observations each cycle; the node
  never pushes, since it holds no coordinator credential. A reading older than `age_limit` (two
  passes) is a stale gap, not current.
- **Provenance.** The row records how its numbers were judged: the margin budgets, skew, renewal
  rule, lease revision, policy path and digest, the egress plan, build pin and base commit. A
  changed policy does not silently re-read an old lease.
- **Receipts** hold references and digests into the outputs channel, never bodies; `left_behind` and
  `remaining` name bytes beside path and reason.

**Incarnation and machine identity.** The incarnation id is generated at `establish`, as lowercase letters, digits
and hyphens only, non-empty, at most 64 bytes, never a colon (an export id and its listing prefix depend on that, section 8), and written to
the reservation, declaration, lease, manifest, node files and the row. The reaper refuses a lease
whose incarnation differs from its declaration's. A machine is identified by reservation id plus
machine id, which survive a reboot; the boot id is an observation. A reboot counts in
`machine.reboots` and is checked by the next fire of the scheduler, which survived it (section 5);
only a machine id reused under a different reservation id is a different machine that inherits
nothing. A row's `deleted-verified` is true of its incarnation only. A reservation is single-use and
bound to one incarnation.

**Limits.** The platform cap is the platform's to enforce: two registries on two hosts each see only
their own rows, so our reservation count is advisory and the backend's `OverCap` refusal is the
backstop. The adapter does not coordinate a cap across registries.

## 10. Egress

Cut to what can be stated honestly. The judgement is a pure function of the repo class and the
backend, made at preflight, before anything is reserved. In slice 1 there is exactly one acceptable
plan: an internal checkout provided by the envspec and listed in the policy's envspec table, adopted
(section 4) and then **probed on the node**: the checkout is present, clean, at the planned base and
within the slot's requested bytes. That probe, not the policy entry, is the proof, and it runs at
`Probe`, before any input. Anything else is refused by name (`PublicRepoNoEgress`) before a machine
is reserved. A vendored tree copied in, an internal mirror, a builder, multi-repository lanes and
the size of a copy channel are open questions for a later slice and are not designed here. If the
node cannot produce what the plan promised, the refusal is `EgressPlanWrong`: a decision error, not a
retry. This slice does not mark a plan suspect: no per-repo record exists to hold the mark, and a
repeated mistake is the policy owner's to catch from the refusals.

## 11. Identity stays the owner's

The design needs no credential, and no lane should go looking for one or probe whether one works.
What the owner would have to open, in two parts. **For the coordinator-side identity** (a named
service or loop identity, not a personal credential borrowed by a lane): list environments and
envspecs, start an environment agent, reserve, exec and copy, status, and halt, on the envspecs and
nodes the owner holds, with a cap sized for lanes. **For the node**: a narrow per-incarnation outputs
credential, not a general exec credential (section 5).

The design also needs three **reads** that the verbs alone do not give: (1) the platform expiry
reported with its kind, guaranteed or not-later-than, and whether a ceiling exists; (2) a reservation
lookup by reservation id that survives the session, and a statement of what "not found" means after a
halt or an archive; (3) node-level reads at `ready` (free bytes, boot id, clock, checkout facts). In
`agentcloudctl` terms the gap is the node exec and file verbs of section 3 and the lookup in (2).
Whether the platform grants this, or the owner provisions under their own identity (which works but
does not give parity), is the owner's decision. If the existing cloud path refuses our identity, that
refusal text is the receipt for the ask.

## 12. Failure walk

For each case: what counts the bytes, who may retry, what a human sees.

| Case | Counted by | Who may retry | A human sees |
|---|---|---|---|
| Preflight refuses (expiry unreported or ceiling-only, no fence, no node credential, no headroom, scheduler not persistent) | nothing reserved | owner policy only | "refused at preflight: <reason>" |
| Crash after the backend reserved, before the row recorded it | the intent row written first | recovery inspects by incarnation title, not the lane | `reservation: unknown`, then adopted or one ask |
| Reserve outcome ambiguous (timeout) | the intent row; unknown counts against the cap | nobody retries blind (section 6) | `reservation: unknown`; reconciled each census pass; one ask after the doubt budget |
| Grant learned too short, or without an expiry, after create | the row, kept; reservation occupancy | only a new start | "refused at reserve: LeaseTooShort (granted G, needs M); reservation held, guaranteed until G; no contract, no brief" |
| Provisioning never becomes ready | the row from intent, allocations at face | only a new start | "refused at ready: machine not ready; reservation held" |
| Machine ready after the coordinator gave up | same row; a census pass sets `late_ready` | nobody reuses it | row note, never briefed |
| Reboot of a living node | the row; `machine.reboots` | the persistent scheduler fires again | observation count; one ask if the reaper stays disarmed |
| Half-created slot (crash in `CreateSlot`) | the row plus the node manifest | the sweep after `sweep_after`, or the reaper on `refuse` | "refused at create_slot ... left behind: paths"; `deleted-unverified` if verify cannot prove zero |
| Reaper will not start | the row; no slot exists | new start | "refused at start_reaper; contract kept" |
| Build pin mismatch | the row (held) | new start | "refused at pin_build: expected X, node runs Y" |
| Egress plan wrong on the node, or checkout larger than the slot | the row (held) | not the same plan | "refused at probe: <evidence>" |
| Coordinator dies after the brief landed, before any later mark | the row; `begun_at` was written before the first input | nobody: the sweep no longer applies | a normal lease to a quiesced, exported teardown |
| Brief delivery ambiguous, or a goal landed and its orientation failed | the row; lane live | the failed input with its own key | `delivered_at` and a per-input line |
| Lease expires mid-turn | node timer, then the row | nobody: the design working | warn 30 min before; quiesce, export, delete; `status` shows lease and phase |
| Renewal during an armed timer | node row `lease.revision` | only before teardown; the node rechecks at apply | acknowledged when the revision reads back, or the rejection reason |
| Lease expires, coordinator disconnected | node row authoritative for its sections | the node timer acts alone; a census pass reads the node row back by revision | row age from `observation.node_reported_at` |
| Clock step or skew between node and coordinator | the skew allowance | a larger step: a lease revision moving `E` earlier | `machine.clock_offset` in the row |
| Lane tampers with its lease or timer | contract boundary | `OtherUid` refuses; `AccidentOnly` flags | `contract-tamper` ask, never a silent repair |
| Escaped writer outside the lane cgroup | the row | the reaper retries quiesce | `EscapedWriter` with pids named; ask after the doubt budget |
| `stop` while the node is reachable | the row | the reaper does teardown; `stop` waits `stop_wait` | a typed outcome; the session halts only after export finished |
| `stop` while the node is unreachable | the row | the node timer acts at `<E>`, the scheduled expiry | `NodeUnreachable`: the session was NOT halted |
| Session halted after export, node lives on | the row stays live | the reaper deletes anyway | `HaltedDiskPending` |
| Export refused or partial | the slot stays | the reaper, every fire until `H`, each time under a fresh attempt id | `ExportIncomplete`; at `H` the row goes `stranded` |
| Reaper dies between W1 and its call, or mid-call, or before W2 | the row: that attempt is `in_doubt` (a leftover `in_flight` becomes `in_doubt` at W0, the next tick's step (1)) | the next window, under `n + 1`; the id is never called again | `ExportIncomplete`; the attempt list shows the in-doubt id |
| A row write fails inside a tick (W1, W1b or W2) | the row as it was | the next tick, which starts from the file and opens a new window | `RowWriteFailed`; nothing was sent for a failed W1b, and a recorded answer is never persisted by step (6) |
| The channel says the id is spent (a counter restored from an older row) | the row: the attempt is `spent_receipt` or `spent_error`, the export state unchanged | a continuation in the same window (W1b, same instants, a new `at`), at most `export_calls_per_window` calls and never past the deadline | nothing, until `spent_ask_after` windows in a row end spent: one ask naming the counter |
| A call, re-quiesce or capture outlives its limit | the row: `in_doubt` after a call's client timeout, `not_called` (reason `step-timeout`) otherwise | the next window | `ExportIncomplete`; the lock was released at the limit |
| The window is spent before the call (rescue building ate it), or the wall clock stepped back | the row: `not_called`, reason `window_spent` or `clock-step` | the next window | `ExportIncomplete` |
| The same refusal, window after window (an expired node credential; or the CLI's pre-store `at-outside-clock-bound`, which we map to `not_called`, reason `clock-bound`, and which never reaches the listing) | the row | the reaper, every window | one ask after `refusal_ask_after`; the retries go on |
| Reconciliation after `gone` | the row, plus what the channel holds under every attempt id | the coordinator, once per census pass until `settled` (after `settle_at`) | `channel_holds`, the objects and where they are, and what is missing; a provisional or unread reading says so |
| An attempt's re-quiesce fails (an escaped writer) | the row: the attempt is `not_called`, its number stays spent | the reaper, every fire | `EscapedWriter` with pids named; nothing was sent to the channel |
| Clean lane, nothing unpushed | the row | none needed | a receipt with an empty rescue record |
| Delete unverified, a holder remains | the row stays `deleted-unverified` | the next reaper fire | the path and holder named |
| Platform says held, node unreachable | the row: `reservation: held`, `node: unreachable` | the census pass each cycle | two answers, two gaps |
| Observation fails at teardown | the row; `unknown` | the census pass each cycle | doubt clock, then one ask after `doubt_budget` |
| Platform answers "expired" early | the row | none | `gone` at that observation; the channel is asked what it holds |
| Cap exceeded at start | none (nothing reserved) | after another lane ends | "refused at reserve: OverCap" |

## 13. The fake backend, and the proof plan

A fake node is a directory tree under a test root with its **own clock, separate from the
coordinator's**, a fake free-space figure, programmable faults and crash points, and a lane handle
that can write only under the slot root (plus an escaped-process handle that can write while
outside the lane cgroup). It implements `Backend` completely. The node reaper under test is the
real `placement::reaper` state machine, run against a node store that is **rebuilt from the node's
files before every tick**, advancing the node clock to each returned `next_fire`, so a test proves
the state was serialized, shares no in-memory type with the coordinator, and holds only the narrow
credential. Dropping every coordinator object first is part of the expiry test, not a substitute for
the rebuild. The fake makes no network call, spawns nothing, and is compiled only under
`#[cfg(test)]`.

**Crash points are inside steps.** Each backend verb exposes sub-points (before its effect, after its
effect and before its acknowledgement, mid-way through a multi-part effect) and the harness injects a
crash at each, for every verb. This is what exercises reserve ambiguity, a half-created slot, a
mid-export crash and a mid-delete crash, which crashing only between steps skips.

**Checks and faults are different, and so is their proof.** A *Check* is a refusal the adapter makes
itself: preflight, the grant's `LeaseTooShort`, build and checkout comparisons, bound and slot-size
checks, node admission arithmetic, `NotBound`. Each guarded by one named `Check`; a test build can
disable exactly one, and a meta-test iterates over all of them: with check `c` disabled, the scenario
for `c` must no longer end in its refusal. That shows each test can fail for the reason it names. A
*Fault* is something the backend does that the adapter can only handle: `IdentityDenied`, `OverCap`,
`NotReady`, `NodeWriteFailed`, a timeout, an escaped process, a vanished node. The fake programs each
fault, and the test asserts the adapter's handling; disabling a check cannot make a refusing fake
succeed, so faults are not in the meta-test.

| Group | Tests (each named for what it proves) |
|---|---|
| Preflight (checks) | `preflight_refuses_unreported_expiry`, `preflight_refuses_ceiling_only_expiry`, `preflight_refuses_without_fence`, `preflight_refuses_process_group_fence`, `preflight_refuses_without_node_credential`, `preflight_refuses_without_contract_headroom`, `preflight_refuses_nonpersistent_scheduler`, `preflight_refuses_public_repo_without_egress`, `preflight_refuses_a_channel_without_the_listing` |
| Reserve (faults and checks) | `identity_denied_tombstones_the_intent_row`, `over_cap_refuses_with_nothing_reserved`, `short_grant_after_create_keeps_the_row_and_the_cap_slot`, `grant_without_expiry_after_create_keeps_the_row`, `unknown_reservation_counts_against_the_cap`, `unknown_reservation_is_reconciled_each_pass`, `ceiling_absent_starts_doubt_at_the_guarantee` |
| Establish (checks and faults) | `refuses_when_never_ready`, `refuses_build_mismatch`, `refuses_wrong_checkout_at_probe`, `refuses_checkout_larger_than_the_slot`, `refuses_when_reaper_absent_before_any_slot`, `refuses_unbound_working_directory`, `refuses_a_request_the_pool_cannot_fit_with_arithmetic`, `unproven_pool_is_ledger_only`, `observe_only_without_a_reason_fails_to_load` |
| Ordering | `no_input_precedes_the_contract` (the delivery plan's inputs are absent on every failure and ordered on success), `session_is_created_with_no_prompt`, `no_lane_created_bytes_before_the_timer`, `oversize_adopted_checkout_is_recorded_on_the_refused_held_row_and_raises_counted_above_face`, `adopted_checkout_is_in_the_manifest` |
| Delivery plan | `goal_landed_orientation_failed_is_represented`, `orientation_waits_for_the_input_it_follows`, `goal_is_confirmed_by_state_not_history`, `retry_uses_the_same_key` |
| Crash inside steps | `crash_inside_each_verb_leaves_no_uncounted_bytes` (actual bytes never exceed counted, and counted falls after verified delete), `crash_during_reserve_leaves_intent_row_counted`, `crash_mid_slot_creation_deletes_by_manifest`, `crash_mid_export_never_reuses_an_id_and_the_next_window_exports_again`, `crash_in_unwind_window_is_swept`, `never_live_slot_is_swept_without_quiesce_or_export` |
| Node alone | `expiry_with_no_coordinator_alive` (node rebuilt from files, separate clock), `tick_returns_next_fire_and_the_inbox_is_polled`, `early_stop_runs_the_same_timeline`, `renewal_is_read_by_the_next_fire_and_acknowledged`, `renewal_is_rechecked_at_apply`, `renewal_after_teardown_is_refused`, `clock_step_beyond_the_allowance_moves_effective_by_revision`, `early_disappearance_reconciles_the_channel`, `reboot_keeps_identity_and_the_scheduler_fires_again` |
| Single driver | `stop_writes_a_request_and_waits_a_bounded_time`, `coordinator_never_writes_node_sections`, `teardown_starts_once_when_timer_and_stop_race`, `unwind_after_arming_is_the_reapers_work`, `contract_and_node_row_survive_until_gone` |
| Sweep and begin | `begin_marker_ends_sweep_eligibility`, `sweep_is_terminal_against_late_establish_verbs`, `crash_between_a_landed_brief_and_any_mark_is_not_swept`, `slow_coordinator_crossing_sweep_after_sees_refusal_not_orphan_bytes` |
| Cadence and credential | `scheduler_fires_up_to_a_poll_interval_late_inside_the_margin`, `skew_includes_one_poll_interval_and_a_margin_without_it_is_refused`, `ticks_are_single_flight_and_a_crashed_holder_does_not_wedge_the_next`, `node_verbs_hold_the_incarnation_lock_for_their_whole_run`, `sweep_interleaved_inside_create_slot_cannot_leave_bytes`, `begin_without_acknowledgement_sends_no_input_and_the_lease_runs`, `begin_retry_is_idempotent`, `swept_incarnation_keeps_converging_to_zero`, `credential_outlives_the_horizon_and_the_fake_enforces_its_expiry`, `every_attempts_deadline_is_its_own_window_start_plus_the_quiesce_and_export_budgets`, `not_sent_is_never_retried_before_its_prerequisite`, `goal_landed_orientation_failed_is_a_live_lane`, `worst_case_lateness_step_and_full_budgets_end_by_the_horizon`, `a_tick_does_every_due_phase_before_it_releases_the_lock`, `next_fire_is_always_in_the_future` (hard cases: a blocked export that ends past the next boundary, and a stranded export after `H` with no boundary left), `swept_or_refused_runs_only_manifest_convergence`, `stop_for_a_never_begun_incarnation_is_a_refuse`, `begin_beside_a_due_teardown_is_rejected_with_teardown_due`, `begin_then_stop_in_one_inbox_is_not_accepted_for_delivery`, `inbox_applies_in_sequence_order_not_directory_order`, `warning_is_written_in_the_phase_step`, `begin_applied_before_the_sweep_decision_saves_the_lane`, `begin_after_swept_is_rejected_with_a_typed_reason_and_ends_establish_at_once`, `renewal_applied_in_a_tick_governs_that_ticks_expiry_decision` |
| Boundary | `lane_cannot_write_the_contract_under_other_uid`, `accident_boundary_flags_tamper_against_the_anchor`, `a_full_lane_pool_cannot_block_the_reapers_writes` (the fake bounds the lane pool and shows the node's own writes still land; preallocation itself is not modelled) |
| Quiesce | `quiesce_freezes_the_lane_cgroup_and_accepts_frozen_holders`, `escaped_writer_blocks_export_and_is_named`, `halt_never_precedes_export`, `unreachable_node_stop_does_not_halt` |
| Lease | `lease_arithmetic_properties` (`effective <= min(O,G) - M`; phases fit inside `H`), `timeline_matches_the_worked_example` (the only test that may hard-code policy numbers) |
| Outputs | `export_three_answers`, `retry_is_a_fresh_attempt_that_carries_its_own_rescue`, `every_retry_uses_a_fresh_operation_id`, `the_attempt_is_written_before_the_requiesce_and_the_call` (W1; a failed row write sends nothing), `a_leftover_in_flight_becomes_in_doubt_at_the_next_ticks_first_act` (W0), `a_crash_at_each_point_between_w1_and_w2_opens_the_next_n`, `exported_is_durable_before_delete_starts_and_a_crash_after_it_resumes_delete_without_exporting` (and no retry ever meets a missing slot), `a_reused_id_is_spent_whatever_the_first_attempt_answered` (the fake spends ids as the owner's channel does, including an attempt that never returned), `a_spent_receipt_and_a_spent_error_are_recorded_apart_and_neither_changes_the_export_state`, `a_spent_continuation_writes_w1b_with_the_windows_instants_and_a_new_at_and_never_past_the_deadline`, `a_counter_k_behind_catches_up_in_ceil_k_over_calls_windows_and_asks_after_spent_ask_after`, `each_window_quiesces_again_and_captures_after_its_own_window_start_and_a_continuation_does_not`, `a_proof_quiesced_before_the_windows_start_is_refused_by_the_fake` (and one captured before its quiesce, and one past the deadline), `a_staged_bundle_is_presented_again_only_when_the_whole_evidence_digest_matches` (a changed untracked file beside the same commit rebuilds it), `a_failed_requiesce_calls_nothing_and_closes_the_attempt_not_called`, `a_window_with_too_little_left_calls_nothing_and_closes_not_called`, `a_call_past_the_deadline_is_abandoned_by_the_client_timeout_and_releases_the_lock`, `the_operation_id_fits_the_owners_bound_and_the_prefix_matches_only_its_incarnation` (92 bytes at the longest incarnation id, colon-terminated, a longer incarnation stays out), `receipts_only_grow_and_a_refusal_after_a_partial_keeps_them`, `exported_needs_receipts_for_the_whole_manifest_or_it_is_a_partial` (a deduplicated object attributed to an earlier operation counts), `the_same_refusal_window_after_window_asks_once_and_keeps_retrying`, `attempt_detail_is_bounded_to_the_policy_number_and_older_ids_derive_from_n`, `stranded_retries_follow_the_policy_cadence_measured_from_the_persisted_window_start_and_a_fire_between_them_writes_nothing`, `a_call_that_crosses_h_is_recorded_exported_or_stranded_as_its_answer_says`, `reconciliation_lists_by_prefix_and_is_exact`, `the_journal_is_copied_out_at_each_w2_before_delete_and_the_listing_reads_the_copy_as_of_the_last_harvest`, `a_node_lost_before_its_first_harvest_leaves_the_reading_unread`, `a_node_lost_after_a_harvest_leaves_later_attempts_unseen_and_the_row_says_as_of`, `an_empty_listing_is_nothing_with_the_declared_outputs_missing_as_never_framed`, `identical_bytes_under_two_names_both_appear_in_objects`, `best_operation_is_the_frame_covering_the_most_names_with_ties_to_the_later`, `a_reading_before_settle_at_is_provisional_and_read_again`, `listing_entries_map_from_the_owners_json`, `receipts_carry_names_and_a_receipt_mismatch_makes_a_partial`, `evidence_is_source_material_and_ignores_stash_time_and_artifact_hashes`, `a_hung_requiesce_or_capture_is_abandoned_at_its_limit_and_the_child_is_killed`, `a_continuation_rechecks_min_export_window`, `the_wall_clock_stepping_back_cannot_stretch_the_lock_hold`, `a_failed_write_ends_the_tick_before_step_6_and_exported_is_never_persisted_by_it`, `a_continuation_dies_with_its_tick`, `w0_runs_in_step_1_before_the_inbox`, `the_phase_becomes_exporting_at_w1b`, `a_fire_between_stranded_windows_still_writes_the_row_and_sets_stranded_at_h`, `answer_kinds_set_export_state_as_the_table_says`, `ask_counters_live_in_the_row_and_survive_the_attempt_detail`, `policy_validation_refuses_a_min_export_window_not_below_the_budgets_and_counts_under_one`, `declared_outputs_are_validated_and_an_absent_output_is_recorded_absent`, `at_exactly_300_seconds_from_the_channels_clock_is_accepted_and_beyond_it_closes_the_attempt_not_called_with_the_id_unspent_and_absent_from_the_listing`, `the_clock_check_precedes_the_spent_id_check`, `clock_bound_counts_toward_refusal_ask_after_and_persists_across_restarts`, `the_empty_rescue_proof_is_judged_against_at_and_the_deadline_and_a_bundle_is_not`, `a_clock_step_inside_the_window_that_breaks_captured_at_le_at_le_deadline_abandons_it_before_the_call`, `the_call_sends_at_as_a_node_stamp_bounded_to_300_seconds_of_the_channels_clock_and_arrival_is_not_independently_timed`, `a_spent_retry_resends_the_same_request_under_a_new_id_with_a_new_at`, `evidence_stays_in_the_row_and_is_never_sent`,  `all_covers_one_frames_manifest_by_hash_across_operations_but_never_across_frames`, `reconciliation_persists_objects_best_operation_and_missing`, `a_listing_error_leaves_the_row_unsettled_and_never_settles_nothing`, `a_channel_pin_without_the_listing_is_refused_at_preflight`, `rescue_object_is_required_or_proven_empty`, `rescue_touches_no_branch`, `clean_lane_exports_an_empty_rescue_record`, `undeclared_bytes_stay_behind`, `partial_export_retries_until_the_horizon_then_strands`, `stranded_outputs_are_not_deleted` |
| Teardown and stop | `stop_outcomes_are_typed_and_never_claim_release`, `delete_unverified_names_the_holder` |
| Gone and doubt | `confirm_gone_needs_positive_evidence_at_any_time`, `observation_error_is_unknown`, `platform_held_node_unreachable_has_two_answers`, `doubt_becomes_one_ask`, `gone_is_a_tombstone`, `gone_is_a_tombstone_and_a_loss_report_is_never_pruned` |
| Census | `reflinked_fake_charges_the_larger_figure`, `released_allocation_counts_zero_and_contract_counts_until_the_row_is_gone`, `contract_counts_until_the_row_is_gone`, `a_gap_never_reads_as_zero`, `intent_row_counts_face_before_any_pool_exists`, `stale_reading_is_a_gap`, `axes_coexist`, `two_occupancies_are_separate`, `unattributed_tree_gets_its_own_row_keyed_without_boot`, `stale_node_revision_is_refused`, `census_row_loads_fail_closed`, `incarnation_isolation`, `reaper_refuses_foreign_incarnation` |

The fake cannot prove kernel quota enforcement, the platform's real behaviour under our identity,
readiness timing on a real node, whether node exec and file verbs work for a provisioned node, that a
cgroup can be set up for a session, or that the real `placement-reaper` survives on a real scheduler.
The design says so. Acceptance on a real backend belongs to the owner's identity opening and is not
claimed here.

Acceptance for the first slice: one fake lane reserves a promptless session in a lane cgroup,
becomes ready, adopts its checkout, gets a contract and an armed timer, then a slot, is bound, and
receives its delivery plan last. The node clock passes `effective` with no coordinator object alive;
the reaper ticks at each `next_fire`, quiesces the lane, exports (including the rescue), deletes only
on `Exported`, and verifies zero bytes under the lane roots. The row reads `held`, `deleted-verified`,
`exported`, and becomes a tombstone when an observation positively reports the reservation gone. A
second lane started the same way needs no new procedure.

## 14. Coupling to the sibling designs

#3484 is filed with this note. #3485 to #3487 are the sibling designs' numbers; their issue files live
with their owners, so this note cites each by number and slug. Every interface below is a **proposal
awaiting its owner**, except the export attempt rule and the listing, which #3486 has settled.

- **Admission (#3485 backed-production-admission).** Reserve, commit, release and expire follow its
  sidecar lifecycle: the reservation is written before the allocation may exist, a retry with the same
  operation id returns the existing one, and expiry is not deletion. The node's own sidecars stay
  authoritative for node admission; the coordinator's row mirrors them and adds observations, and the
  census derives its rows from it. Remote is an attribute of the reservation, not a pool. Bytes spend on
  a concrete node-local pool: each node filesystem or image that sells reservations gets its own `pool_id`
  and ledger (backed only if bounded and provable, otherwise ledger-only), and every reservation carries
  `pool_id` and `incarnation_id`. Local admission excludes these rows. An aggregate cap on remote lanes,
  if the owner wants one, is a ledger-only pool with its own sidecars. Node-local slot admission refuses
  by the admission design's names and fields, with placement, node and incarnation as extra fields; this
  design uses a new name only for a genuinely new condition.
- **Exported outputs (#3486 exported-output-channel).** The call and `status` in section 8, including the
  required-or-proven-empty rescue charged to a separate salvage quota, and one operation id per
  attempt (`export:<incarnation>:<n>`): the owner's contract since its own cold review, not our
  proposal. The quota it charges and the surviving owner identity belong to the ledger owner record.
  Settled by the owner, at minibeads `47ed3e4` and `9b88d71` (agent-utils pin `cb7e531233`): an
  export id covers one attempt; the freshness window slides (each proof is judged against that
  attempt's own window); a sent `--at` must sit within 300 s of the CLI's clock or the CLI raises
  `at-outside-clock-bound` before touching the store, and a supplied `at` becomes the time of every
  event the export writes; the door checks `captured_at <= at <= window + budgets` for the proof of
  an empty rescue only; one request may be resent under a new id inside its window; the channel
  computes no digest over a capture, only a hash of each object it lands; and the listing
  `export-operations ASSIGNMENT --op-prefix export:<incarnation>:` returns every framed
  operation. Keys: `assignment_id` and an opaque `owner`. The door runs node-local, beside the
  slot. Still open with the owner: the durable home of the store and journal (today a checkout,
  which will not outlive a node), and the ledger shape.
- **Census (#3487 antlir-output-routing and the census it builds on).** The row in section 9, reshaped by
  that owner's review. It keeps antlir's provable, inferred and unattributed meanings and its allocated,
  referenced and exclusive numbers.

## 15. Slices and versions

1. **Fake-backend slice**, after the cold re-read: the `placement` module under `#[cfg(test)]`: lease
   arithmetic and timeline, the census row and counting rule, the `reaper` state machine with its
   `next_fire`, the outputs channel trait with a fake, the fake backend, and the tests above. No CLI
   flag, no record field, no change to `start`. It changes no shipped behaviour, so it carries
   `No-Version-Bump: agentctl test-only module`.
2. `--placement`, a `placement` field in the agent record, `--slot` accepted for placed cloud lanes,
   `status` fields and the `stop` outcomes; a minor bump, with the harness support matrix updated in the
   same commit. The existing refusal stays for unplaced cloud lanes.
3. A real backend, after the owner opens the identity and the three reads.

## 16. Limits, stated plainly

This design settles the contract and the fake that enforces it. It does not know the platform's real
expiry kind, cap or readiness latency; it does not know whether node exec and file verbs, a node
credential, a contract boundary, a lane cgroup or a persistent scheduler are open to us; its budgets, 24 h
lane lease, 60 s poll, 15 min sweep, 60 minute minimum and 6 h doubt window are proposals without
measurement; the owner record's exact keys, the outputs call and the census row wait on their owners; and
it does not cover containment beyond the lane cgroup, materialized checkouts (vendored trees, mirrors),
multi-repository lanes or a cap enforced across registries. Under an accident-only contract boundary, I8
holds for cooperative lanes only. Three limits follow from the channel and from one id per export attempt. The door is node-local and its journal has no durable home yet, so after a node is lost the coordinator reads the last harvested copy and the reading says "as of" it; attempts since are unseen. The 300 s clock bound is the node against itself, so only a clock step between two reads can meet it. The coordinator's reconciliation reads
whatever the harvested listing returns, so it is as exact as that journal copy and no better, and a listing
that errors leaves the row unsettled rather than settled on a guess. And `n` is bounded by the 60 s poll, the
cadence rules and the horizon only while the lease ends: a node that lives on after `G` with nothing ending it keeps
opening a window every `stranded_retry`, so `n` grows by about 24 a day. The row stays bounded by keeping D
attempts' detail, but the listing grows with `n`, and the design leaves its pagination to the owner's CLI; the first
slice's fake lists everything. The numbers (eight for D, three, six, one hour) are proposals without measurement.

## 17. Non-goals

No pilot, no provisioning, no credential probing, no new release verb, no change to local `start`, and no
attempt to make `stop` release a machine.
