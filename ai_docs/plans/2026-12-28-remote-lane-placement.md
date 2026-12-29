# remote-lane-placement: a cloud lane carries the local disk contract (slot, lease, census, teardown)

Status: design, revision 17, after fifteen cold reviews and two sibling answers. Revision 8 reused one export id
per incarnation; the outputs owner's own cold review made an export id cover **one attempt** and then spent
(section 8). Revisions 9 to 11 followed that through the write sequence, the freshness proof and the
reconciliation, and revision 12 rewrites section 8 against the channel's real shapes (minibeads `9b88d71`,
agent-utils pin `cb7e531233`), which earlier revisions had specified from its README and, in places, invented.
The first build is a fake backend, compiled only into tests, with no provisioning, no credential, no dispatch
and no network. Issue: #3484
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
  quiesces, exports and frees, provided: the node-side credentials exist (the
  channel's own, and a create-only one for the journal harvest), the scheduler
  survives a reboot, and the lane runs in the node cgroup. Where the contract
  boundary is only an accident boundary, the credentials' secrecy and the
  contract's integrity carry that condition in words (section 5).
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
    pub node_credential: bool,        // the channel's own narrow per-incarnation credential can be minted (it writes, reads back and re-reads destinations, section 5)
    pub contract_pool: ContractPool,  // Bounded | None: a bounded pool for the contract allocation
    pub can_release: bool,            // false for every real backend we know of
    pub can_extend: bool,             // false likewise
    pub expiry: ExpiryKind,           // Guaranteed | NotLaterThan | Unreported
    pub outputs_listing: bool,        // the pinned outputs channel has the operation listing (section 8); required
    pub outputs_destination_off_node: bool, // this backend's ACTUAL channel configuration lands every kind a remote
                                            // declaration permits, and the harvest, at a `manifold` store (a configured
                                            // bucket AND a Manifold client that does not refuse cold objects); required
    pub journal_harvest: bool,        // a SEPARATE create-only harvest credential, scoped to the incarnation's journal prefix at the destination, can be minted (sections 5 and 8); required
}

pub struct ChannelConfig {            // the outputs channel's configuration, read by the adapter and handed to preflight: what preflight judges and no more
                                      // (`config_digest`, section 8, is the sha256 of its canonical serialization; the store's partition, outputs tree and quotas are the policy's `store_seed`)
    pub cold_home: ColdHome,          // the channel's single cold home (its own OutputsConfig names exactly one)
    pub manifold_client: bool,        // a client that lands cold objects, not one that refuses them by name
}
pub enum ColdHome {
    Local    { cold_root: Path },                  // objects stay on the node
    Manifold { bucket: String, prefix: String },   // objects at <bucket>/<prefix>/<sha256>; the prefix has no trailing slash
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
`NoFence`, `NoNodeCredential`, `NoContractHeadroom`, `ReaperNotPersistent`, `OutputsListingMissing`, `OutputsDestinationOnNode`, `JournalHarvestMissing`, `DeclarationInvalid`,
`ReaperAbsent`, `NotBound`, `RowWriteFailed`, `NodeWriteFailed`, `DeliveryFailed`, `BeginUnacknowledged`, `Swept`, `Refused`, `TeardownDue` and the `outputs-stranded` outcome. `Refusal { step, reason, detail }` always carries
the step, so a user reads "refused at create_slot: reservation-budget-exceeded, pool
cache needs 40 GiB, node can back 31 GiB; left behind: contract files (kept for the
timer); reservation held, guaranteed until 09:00 ET". `reason` is a closed enum; tests
match it, not text.

### Declaration

```text
Declaration { incarnation, owner, assignment_id, owner_record, purpose, git_identity,
              incarnation_root,                 // absolute: the directory that holds the checkout and the outputs allocation as siblings (Roots, below)
              actor,                            // { registry, lane, generation_digest }: the reaper's identity at the channel, a coordinator lane the store declares (section 8)
              handoff,                          // the output_id of the declared handoff output, one of `outputs`
              outputs: [{ output_id, path, kind }],  // what the export collects: the channel's own OutputKind. A remote declaration
                                                // permits only `large-evidence` and exactly one `rescue-bundle`: the door refuses
                                                // `small-text`, and `coordination-text` goes to the tree, which is on the node. output_ids
                                                // and paths are unique; every path is relative to `incarnation_root` and lies strictly under
                                                // the `outputs` prefix that preflight derives (Geometry, below), so nothing written there
                                                // changes the checkout; `handoff` names a `large-evidence` output. Any violation is
                                                // `DeclarationInvalid` at preflight. An output absent at capture is refused by the door
                                                // as `output-missing`.
              allocations: [Allocation] }
Allocation  { category: slot | state | cache | outputs | eden | contract,
              path, pool_id, requested_bytes, adopted: bool,
              enforcement: Quota | Image | ObserveOnly{reason, expires},
              backing: { class judged at admission, image identity } }
```

**Roots, named once.** Three words name three different directories, and no rule below uses one for another.
The **checkout** is the `slot` allocation's `path`: the harness's working directory (`Bind`, `--workspace`) and
the adopted repository. Earlier drafts called it the slot root; the name now survives only in the channel's own
`slot_root` argument, which this design fills with the incarnation root. The **lane roots** are the paths of the
lane's own allocations (`slot`, `state`, `cache`, `outputs` and `eden`): quiesce verifies holders of any open file
under any of them, the lane handle writes under them and nowhere else, and delete works over them (section 8).
The `outputs` allocation is a lane root, because the lane writes its declared outputs there, so an escaped writer
holding an outputs file blocks the export like any other holder. The **incarnation root** is
`declaration.incarnation_root`, the absolute directory that contains the checkout and the `outputs` allocation as
siblings. It is what the channel is given as `slot_root`, it is not itself a lane root, and delete never removes
it. The `contract` allocation is not a lane root and, by the disjointness rule below, lies under none.

**Geometry, judged by preflight in one basis.** `incarnation_root` and every allocation `path` are absolute (the
leading `/` is the absolute marker, not an empty segment) and obey the lexical rule: no empty, `.` or `..`
segment, no backslash and no control character. **The allocation paths are pairwise disjoint** by whole
components: no two are equal and none contains another. That one rule keeps the `contract` allocation, which
holds both credentials, out of every lane root (no lane write reaches it by path, and deleting a lane root can
never remove it), keeps one lane root's delete from removing another's bytes, and keeps census and delete
attribution unambiguous: a `state` inside a `cache`, a `cache` inside the checkout, or a `contract` under
`outputs` is refused, not tolerated. Exactly one `slot` allocation and exactly one `outputs` allocation exist, and
only those two must also lie strictly under `incarnation_root` by whole components (the other allocations may sit
anywhere the disjointness rule allows, under the root or elsewhere); preflight strips `incarnation_root` from
both to derive `slot_prefix` and `outputs_prefix`, and the declaration is invalid if either strip fails
(disjointness already makes the two siblings). Every output `path`, which is relative to `incarnation_root`, is
then compared with `outputs_prefix` by whole components: it must be `outputs_prefix/<one or more segments>`,
never `outputs_prefix` itself and never a path that merely begins with the same characters (`outputs-extra/x`
does not lie under `outputs`). All of it is `DeclarationInvalid` at preflight; no geometry fact is discovered
later.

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
it, then verifies that every process holding an open file under any lane root (the checkout and
the outputs allocation among them, section 3) is inside the frozen set. A frozen process keeps its descriptors, so "no holder at all" would fail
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
store: it reads the node's own files, the node clock and its two narrow credentials, and returns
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
lock**: it applies the inbox, then runs quiesce, export, delete and verify in sequence (and then the harvest, section 8), each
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
(the node's sections of the census row), `inbox/`, `receipts/` and the two credentials (`node.credential`, `harvest.credential`).

| Section of the row | Writer |
|---|---|
| `platform`, `reservation`, `node` (reachability), `owner`, `purpose`, `plans`, `policy`, `placement.establish`, `placement.arming_started` (before the `StartReaper` verb, never cleared), `delivered_at`, `bound`, `late_ready`, `export_reconciliation`, `contract.chain_anchor`, and the **initial** `lease`, `contract.hash_chain` and intent-stage `allocations` at face, written at contract-write time before any node writes | coordinator |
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
| **W0** | step (1), after reading the row and before step (2) applies the inbox: it finds an attempt `in_flight` or a window open (the incarnation lock is released only by finishing or dying, so its holder is gone) | first kills the call scope `placement-export-<incarnation>`; then only an `in_flight` attempt becomes `in_doubt`, and an open window closes as its last attempt's kind (section 8; behind a durable `spent_*` answer it closes `spent`, W0 never rewrites a durable answer), ask counters updated | the rest of the tick |
| **W1** | a window opens (section 8): entering `quiescing` for attempt 1, the start of a later window | `n`, `window_start`, `in_flight`, the `window` record, and for the first window `export.expires_at`; `teardown_phase = quiescing` for attempt 1 | the re-quiesce |
| **W1b** | before every call: a window's first attempt after its quiesce, capture and chain check, or a continuation | first attempt: `quiesced_at`, `captured_at`, `evidence`, `at` (the reading the chain check used), `teardown_phase = exporting`, `calls = 1`. Continuation: a new `n`, a new `in_flight` entry copying the window's instants, the `at` its own check read, `calls + 1` | the call |
| **W2w** | a continuation fails its checks before any attempt is written | the window closes (`closed_as`), ask counters updated | any later window |
| **W2** | the answer comes back, or the call is abandoned, or the attempt closes unsent | the answer, its `reason`, `export.state`, receipts, `remaining`, `rescue` and `undeclared` as section 8's answer table says; after a spent answer, whether a continuation is allowed (calls below the limit); when the window ends, `closed_as` and the ask counters in the same write; for an `exported` answer that passes the receipt check, also `teardown_phase = deleting` | delete, a continuation, any later window |
| **W3** | delete finishes, then verify finishes | the existing `teardown.disk` and `teardown_phase` steps | verify, then `torn-down` |
| **W4** | a harvest is acknowledged, or fails | `export.harvest.acked`, or `export.harvest.error` | nothing: a pending harvest is retried every fire |

`export.harvest.covers` is set by exactly two writes: W0 and W2 each set it to their own new `node_revision`, in the same atomic
replace (the store can differ from the last harvest only after a call, or after W0 killed one); W1, W1b, W2w, W3, W4 and step (6) do
not advance it, so the retry condition is simply `acked < covers`.

**A failed write ends the tick.** Any failed durable write returns `RowWriteFailed` at once and runs
no later step of that tick, step (6) included, and the tick discards what it held in memory, so a
recorded `Exported` is never persisted by step (6) after a failed W2. The lock is released and the
next tick starts from the file, where W0 and the due rule decide what happens (after `H` a new window
may not be due for up to `stranded_retry`). A continuation lives only inside the tick that opened its
window: if a tick dies after a spent W2, the next tick's W0 closes that window and a fresh window is
opened only when the due rule says so, with its own quiesce.

A crash is therefore always one of: before W1 (nothing happened); after W1 and before W1b, or after
W1b and before the call (the id never reached the channel; the attempt is `in_doubt` and its id is
never called); mid-call or before W2 (`in_doubt`; W0 kills the call scope, and the next harvest
frames whatever the channel journaled and shows what is held, which is the loss report working); after W2
`Exported` and before or during delete (the row says `exported` and `deleting`, so the next fire
resumes delete from the manifest and never exports again, and no retry ever meets a missing slot);
after delete (verify resumes); after W2 and before the harvest (`harvest.acked < covers`, so the next
fire harvests; delete never waits for it). `Exported` is never recorded after the slot started to go,
because delete starts only after W2 returns. Whatever a tick does under the lock is bounded: the
window by its deadline, delete and verify by their budgets, the harvest by `policy.harvest_budget`.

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

**The credentials.** The reaper calls two things off the node, and they get two identities. The **node
credential** is the channel's own: the identity its export runs under. It is per incarnation, scoped to that
incarnation's salvage quota and object prefix, and it is *not* write-only, because the channel writes objects,
reads them back, deduplicates against what is already held and re-reads every destination when it lists. The
**harvest credential** is separate and narrower: create-only under the incarnation's journal prefix
(`journal.prefix`, section 8), with no read, list or delete, so the raw journal put can reach no object and
nothing the node holds can overwrite or remove a copy. Both are minted at `WriteContract` and delivered into two
files readable only by the reaper (`node.credential` and `harvest.credential`, in the contract directory,
outside the hash chain and never in the manifest). Both expire at `C` where one is reported and otherwise at `G`
plus the doubt budget: the reaper keeps retrying an export after `H` and a harvest after `torn-down`, so each
must outlive the horizon. An expired node credential is a `channel-error` for the attempt (section 8); an
expired harvest credential fails the harvest with `harvest.error` `credential-expired`, retried every fire like
any failed harvest and visible in the row until the node is gone, and a node that outlives both leaves exactly
the last acknowledged copy (section 16). The fake enforces both expiries, enforces the harvest credential's prefix
scope (a put anywhere else is refused) and its create-if-absent rule (a put onto a key that exists is answered
`already-exists` and changes nothing), and refuses a read, list or delete under it. The design asks for no
general exec credential on the node, because that would be a credential the lane could go looking for. A backend
that cannot mint the node credential is refused at preflight (`NoNodeCredential`, from
`Capabilities.node_credential`), and one that cannot mint a harvest credential with that scope is refused too
(`JournalHarvestMissing`, from `Capabilities.journal_harvest`); the lane is not placed.

**The boundary, and what it honestly gives.** A lane that can rewrite its lease or disable
its timer has no clock. The contract directory therefore sits outside the lane's writable
set: owned by another uid, or in a read-only bind (`OtherUid`, `ReadOnlyBind`); section 3's disjointness rule is what keeps the contract allocation out of every lane root, so no lane write reaches it by path and no delete of a lane root removes it. Where the
node offers neither (`AccidentOnly`), the lane and the reaper share a uid, and the design
says so in words: the credentials are readable by the lane, and their narrowness is their only
protection (the harvest credential can only create objects under this incarnation's journal prefix, so a lane
that read it could add a copy there, and reconciliation does not authenticate a copy); the contract can be edited by the lane, and the hash chain is tamper-evidence,
not a barrier. The chain proves nothing unless something the lane cannot write anchors it,
so the coordinator stores the chain head in the row (`contract.chain_anchor`) at every
observation and compares at the next one; a break is `contract-tamper`, one ask, never a
silent repair. Under `AccidentOnly`, I8 holds for cooperative lanes only, which is the
threat model the master plan already states for cgroup-only lanes. The fake models both
boundaries: its lane handle can write only under the lane roots (section 3), a write to the contract is
refused under `OtherUid`, and flagged under `AccidentOnly`.

**What the pin installs.** `pin_build` installs or verifies the pinned agentctl build
(version and commit id named in the declaration), which carries the reaper. Those bytes
exist before the clock; they are charged to the `contract` allocation, measured, and bounded by policy.

## 6. The sequence and its refusals

`establish()` runs the steps in order and stops at the first refusal. The declaration,
lease and timer precede the slot because a coordinator that dies between "create slot"
and "start reaper" would leave slot bytes with no clock.

**Preflight** is pure and runs before the intent row and before any backend call. It
judges only what the backend's `Capabilities`, the policy, the declaration's static shape and the channel's
`ChannelConfig` already say: the egress plan
(section 10), the expiry kind (`PlatformExpiryUnreported` when `Unreported`,
`PlatformExpiryNotGuaranteed` when `NotLaterThan` without a policy haircut), `NoFence` (for a
`ProcessGroup` or `None` fence),
`NoNodeCredential`, `NoContractHeadroom`, `ReaperNotPersistent`, `OutputsListingMissing` (the pinned outputs channel
has no operation listing), `OutputsDestinationOnNode` (exported objects would stay on the node) and
`JournalHarvestMissing` (no separate create-only harvest credential, scoped to the incarnation's journal prefix, can be minted) and `DeclarationInvalid` (a declaration that is statically
wrong: duplicate output ids, not exactly one `rescue-bundle`, a kind other than `large-evidence` and the bundle, a `handoff` that is not a declared `large-evidence` output, duplicate paths, an `actor` missing a field, or any geometry or lexical violation of section 3: not exactly one `slot` and one `outputs` allocation, a root or allocation path that is not absolute, a `slot` or `outputs` path that is not a strict descendant of `incarnation_root`, two allocation paths that are equal or nested (the `contract` allocation under a lane root included), an output path not strictly under the outputs prefix, an empty, `.` or `..` segment, a backslash or a control character), all section 8 and section 3. A refusal here means
nothing was reserved, so there is nothing to keep.

| Step | What proves it | Refusal reasons | Unwind if a later step fails |
|---|---|---|---|
| Preflight | the capabilities, the policy, the declaration's static shape and the channel's configuration already allow a placement | `PublicRepoNoEgress`, `PlatformExpiryUnreported`, `PlatformExpiryNotGuaranteed`, `NoFence`, `NoNodeCredential`, `NoContractHeadroom`, `ReaperNotPersistent`, `OutputsListingMissing`, `OutputsDestinationOnNode`, `JournalHarvestMissing`, `DeclarationInvalid` | nothing |
| Intent | the intent row with the establish operation id is durable before the backend is called | `RowWriteFailed` (nothing reserved) | tombstone the row |
| Reserve | a promptless session in a lane cgroup, a Reservation id, and the granted expiry; the row moves from intent to reserved | `IdentityDenied` or `OverCap` when the backend answers that nothing was created (tombstone). **Any refusal learned after the backend created something keeps the row**: a grant with no expiry, or `LeaseTooShort` against the `G` actually granted, leaves a held reservation and a cap slot: no contract, no brief, the row kept until `gone`, and the human told why | none possible: the reservation stays held |
| Ready | a Node with id, boot id, clock offset, free bytes and checkout facts | `NotReady` (a session id is not a machine), pause-by-doubt | same |
| PinBuild | the node reports the pinned build id | `BuildMismatch` (expected and actual) | same |
| Probe | the plan's promise holds on the node: the adopted checkout is clean at its base, within the slot's requested bytes | `EgressPlanWrong`, `reservation-budget-exceeded` | same |
| WriteContract | declaration, lease, manifest (including the adopted checkout), node row and both credentials exist, are preallocated and read back, incarnation matching; the node-local assignment store is seeded from the declaration and read back (section 8) | `NodeWriteFailed` | none: the contract stays, counted, until the reservation is gone |
| StartReaper | the coordinator first writes `placement.arming_started` (intent-first; a failed write refuses and the verb is never called, since calling it anyway is the crash window the field exists to close); then the timer is armed, its period is at most `poll_interval`, and it reads the contract | `RowWriteFailed` (the intent write), `ReaperAbsent` | none: nothing to disarm; the contract stays |
| CreateSlot | node admission against the node's pool; the manifest precedes the first directory | `reservation-budget-exceeded`, pause-by-doubt | send `refuse`; the armed reaper deletes by manifest, verifies and records the proof |
| Bind | the harness's working directory is the checkout (section 3); its cgroup is recorded | `NotBound`, `NoFence` | same |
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
M          = quiesce + export + delete + verify + harvest + skew      the harvest margin, fixed per lease revision
E          = H - M                           effective: teardown starts here
```

Budgets are policy proposals, unmeasured: quiesce 5 min, export 20 min, delete 10 min,
verify 5 min, harvest 1 min, skew 5 min, so `M` = 46 min. One timeline, stated once, in offsets from a
teardown start `T0` (`E` for expiry, `now` for an early stop):

| Phase | Window | Deadline carried to |
|---|---|---|
| warn | `T0 - 30 min`, only for expiry | `EXPIRING` written to the declared handoff path |
| quiesce | `T0` to `T0 + 5` | the fence and its holders are verified |
| export | `T0 + 5` to `T0 + 25` | nominal window for the first attempt; every attempt has its own `window_start` and its deadline is that instant plus the quiesce and export budgets, and that is the only deadline rule (section 8) |
| delete | `T0 + 25` to `T0 + 35`, only on `Exported` | |
| verify | `T0 + 35` to `T0 + 40` | |
| harvest | `T0 + 40` to `T0 + 41` | the journal copy (section 8), `harvest_budget` |
| skew | `T0 + 41` to `T0 + 46` | spare; ends at `H` |

Worked example: ours 24 h, platform guarantee 24 h granted at 09:00, so `H` is 09:00 next
day and `E` is 08:14. Warn 07:44; quiesce 08:14 to 08:19; export to 08:39; delete to 08:49;
verify to 08:54; harvest to 08:55; skew to 09:00. Early stop at 14:00 runs the same table from 14:00. The table is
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
checkout roots and repo classes, observation age limit, the unguaranteed haircut, and the export
numbers: `export_calls_per_window` (proposal 3), `export_attempt_detail` (8), `min_export_window` (60 s),
`stranded_retry` (one hour after `H`), `spent_ask_after` (3), `refusal_ask_after` (6), `salvage_retention`
(30 days, the pinned `expires_at` offset), `export_store_bytes` (64 MiB, in the contract headroom check),
`harvest_budget` (60 s), `harvest_grace` (5 minutes, in the coordinator's clock), `journal_prefix` (`journal/`),
`journal_retention` (90 days, a requirement on the destination's lifecycle, not enforced by the node) and `store_seed` (the
store's partition, outputs tree and quotas, which the channel's `init` requires and this design does not judge)) are a
`placement` table in the one machine-readable pool file the admission design proposes,
read at establish and recorded in the row by path and digest. Validation refuses a policy where
`min_export_window` is not below the export budget (capture's limit is the window less the quiesce it used and
`min_export_window`, and must stay positive), where `export_calls_per_window`, `export_attempt_detail`,
`refusal_ask_after` or `spent_ask_after` is under 1, where `stranded_retry` is below `poll_interval`, or
where `harvest_budget`, `harvest_grace` or `journal_retention` is zero, or where `journal_prefix` is empty, absolute, contains `..`, lacks a
trailing `/`, or whose key space overlaps the objects' (`<prefix>/<sha256>` from a `Manifold` cold home, compared as
`/`-separated path segments, because the Manifold prefix has no trailing slash and the journal prefix must; a `Local` home has no such key
space, so the overlap check does not apply to it, and that home is refused on its own at preflight, `OutputsDestinationOnNode`, which keeps
policy validation total). Until that file exists, the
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
   the first step of every export window below, not a one-time step: attempt 1's quiesce is the
   `quiescing` phase, and each later window quiesces again inside `exporting`.
2. **Export.** One synchronous export-then-verify call to the exported-outputs channel per attempt.
   The channel is `mb assignment export` (minibeads `9b88d71`, carried by agent-utils pin
   `cb7e531233`). It runs **on the node**, beside the slot it collects from, and the shapes below are
   its own, read from its code; the first slice's fake builds these and nothing more.

   ```text
   export(assignment_id, ExportRequest {
       op,                // ONE ATTEMPT: export:<incarnation>:<n>
       slot_root,         // the incarnation root (section 3), not the checkout: the outputs allocation is its sibling
       commit,            // the commit the lane produced, read after THIS window's quiesce
       owner_record,      // the opaque name the lane's quota rides on; the same for every export of the lane
       expires_at,        // required; ONE value for the whole incarnation (below)
       rescue,            // the channel's RescueRequirement; teardown always sets the required value
       empty_rescue,      // Option<EmptyRescue { head, upstream, ahead, behind, porcelain_status,
                          //   unpushed_refs, stash_entries, quiesced_at, captured_at }>: the proof of a clean lane
       t0, quiesce_seconds, export_seconds,   // the window: deadline = t0 + quiesce_seconds + export_seconds
       at,                // node clock; the CLI refuses |at - its own clock| > 300 s before touching the store
       actor,             // { registry, lane, generation_digest }: the declaration's, passed explicitly on every call; the CLI's
                          //   MB_ASSIGNMENT_* environment defaults are never relied on
       expected_claim_generation,   // always omitted by the reaper (a coordinator may omit it), so its field of the fingerprint is constant
   }) -> ExportReceipt    // or an error (below); refused and partial exit 3 with the receipt printed
   ExportReceipt { assignment_id, operation_id, status: exported | refused | partial, teardown_allowed,
                   exported: [{ output_id, kind, commit, sha256, bytes, destination, expires_at, owner }],
                   refused:  [{ output_id?, name, detail }],
                   empty_rescue?, deadline?, undeclared: string, cold_storage: string }
   export_status(op) -> ExportStatusReport    // { operation_id, assignment_id?, status, teardown_allowed,
                                                              //   exported, remaining: [{ output_id?, name, detail }],
                                                              //   empty_rescue?, cold_storage }; an id never seen reads refused, nothing held
   export_operations(assignment_id, op_prefix: "export:<incarnation>:")
       -> { assignment_id, op_prefix, operations: [ExportStatusReport] }   // one locked snapshot, journal order
   ```

   (`op`, `at`, `actor` and `expected_claim_generation` ride the channel's mutation beside the rest of the request; they are listed
   together here.) Only `exported` allows teardown to delete. The request carries **no declared outputs**: the channel
   judges the operation against the assignment's own declarations, so our declaration (section 3)
   carries them for our own manifest, and they are part of the spent-id fingerprint. What can go wrong
   other than a receipt is an error: the general spent-operation error, `at-outside-clock-bound`, an
   unknown assignment. `refused[].name` includes `export-operation-spent`, `slot-root-missing`,
   `rescue-missing`, `rescue-bundle-malformed`, `output-expiry-shorter-than-requested` and
   `output-missing` (a declared output absent at capture, which the door refuses and we do not model
   separately); a name we do not know is an ordinary refused entry.

   The channel collects declared outputs only. **The rescue** is a declared output the export cannot
   skip: local teardown rescues unpushed work before deleting anything, and a remote lane gets no
   weaker contract. The reaper makes it after quiesce without rewriting any branch, and it covers
   **one set**: every local ref's commits that the upstream lacks, every stash entry, and the working
   tree's tracked and untracked changes. That is exactly what the empty-rescue proof asserts empty
   (`unpushed_refs`, `stash_entries`, a clean porcelain status), so a clean lane proves no more than a
   rescued one carries. How stash entries and working-tree changes enter a bundle (in a scratch clone
   with temporary refs, never in the slot's own repository) is the code step's to decide; the bundle
   is a declared rescue output the declaration names, and the reaper runs `git bundle verify` before the
   call. A clean lane sends `empty_rescue` instead of a bundle, and a bundle that arrives wins over the
   record. An export with neither is refused `rescue-missing`. The bundle is charged to a separate
   salvage quota, not the evidence bound, so a lane that filled its evidence quota cannot lose commits
   to arithmetic. Other undeclared bytes stay behind and die with the slot; the receipt says so in its
   `undeclared` sentence and does not inventory them, and neither does the reaper (a walk under the
   channel's lock needs a budget nobody has granted; the census already counts the slot's bytes until
   delete). Teardown happens once per incarnation, so an id needs no lease revision, and a renewal
   cannot straddle a retry: renewals are refused once teardown has begun.

   **One id per attempt.** An export id covers one attempt, whatever it answered and even if it never
   returned (no outcome event lets the channel tell a crash from a partial). The channel frames an
   operation by `commit`, owner record, expiry, `rescue`, slot root (the incarnation root we pass) and the assignment's declarations, and
   its shared fingerprint adds the assignment, the actor's registry, lane and generation digest, and the
   expected claim generation. It does **not** frame `t0`, `at` or the deadline. A reused id with the same
   frame answers the receipt refusal `export-operation-spent`; a reused id whose frame differs fails earlier
   as the general spent-operation error. We therefore pin the frame:
   `expires_at` is computed once, when the first window opens, as `T0 + policy.salvage_retention`
   (proposal 30 days), stored in the row (`export.expires_at`) and sent unchanged by every attempt
   (bytes already held under a shorter expiry refuse as `output-expiry-shorter-than-requested`, and a
   recomputed expiry would turn every spent answer into the general error); the commit is frozen by
   the quiesce; the owner record and the declaration do not change after the contract is written; and the **actor**
   is fixed: a fresh assignment has no holder, and the export authorizes the holder or a coordinator lane the
   store's configuration declares, so the reaper acts as such a declared lane, its registry, lane and
   generation digest sit in the declaration and in the row (`export.actor`) and ride every call, and a reboot cannot change the
   digest and turn an ordinary spent receipt into the general error; the expected claim generation is always omitted, so its field of the
   fingerprint is constant. So a
   spent answer is the receipt refusal, and the general error means one of those fields changed, an
   anomaly we record as `spent_error` and name in the report. What follows for us:

   - **The id.** `export:<incarnation>:<n>`, `n` a u64 counted from 1. An incarnation id is non-empty,
     lowercase letters, digits and hyphens, at most 64 bytes, with no colon (section 9), so the longest
     attempt id is `export:` + 64 + `:` + 20 digits = 92 bytes, far inside the channel's bound (an
     opaque id of at most 512 bytes, no control characters). The closing colon makes the prefix
     `export:<incarnation>:` match this incarnation's attempts only. A test pins the longest id, the
     charset and the prefix.
   - **A window and its attempts.** A **window** is one pass of re-quiesce, capture and call, bounded by
     one `deadline`; its `t0` is the window's start (the row's `window_start`), and section 7's `T0` is
     the teardown start, which the first window's `t0` follows closely. A window holds its first
     attempt and, after a spent answer, **continuations**. Every window opens with a fresh `t0`, so the
     first attempt of every window (attempt 1 of the teardown included) quiesces again and captures
     after that quiesce; a continuation does not, and reuses the window's instants. A window's first
     attempt runs: (1) **Open**: W1 records `n`, `window_start` and `in_flight` (and `quiescing` for
     attempt 1). (2) **Quiesce**: re-freeze the lane cgroup and verify every holder. (3) **Capture**, all
     after (2): write the handoff stub if the declared handoff file is absent; read the commit; compute `evidence` (it covers the
     declared outputs, the stub included); build or reuse the rescue; read the declared outputs' manifest.
     (4) **Check**, on one reading `at` of the node clock:
     `window_start <= quiesced_at <= captured_at <= at <= deadline`, and `deadline - at >=
     min_export_window`; on failure the attempt closes `not_called` (W2, reason `clock-step` or
     `window_spent`). (5) **Pre-call write** W1b records `quiesced_at`, `captured_at`, `evidence`, that
     same `at`, `calls = 1` and the phase `exporting`. (6) **Call** the channel under the client
     timeout. (7) **Record**: W2. A continuation, which W2 allows after a spent answer while calls
     are fewer than the limit, runs the same check on a fresh `at` read immediately before its W1b (a
     failure writes no attempt; W2w records `closed_as = spent`), then W1b (a new `n`, the window's
     instants copied, that `at`, `calls + 1`), the call and W2. The reaper never calls the channel twice under one id. If it
     dies anywhere from W1 until W2 has returned, or the call returns nothing, the attempt is
     `in_doubt` (W0 turns a leftover `in_flight` into that), and the next window opens `n + 1`.
   - **Freshness and the clock.** The channel's owner confirms the window slides: each proof is judged
     against that attempt's own window, so a retry long after the first teardown's timeline is not
     trapped by it, and a proof carried over from an earlier attempt is refused. For the **proof of
     an empty rescue** the door checks `captured_at <= at <= t0 + quiesce_seconds + export_seconds`,
     so a stale proof or one sent past the window refuses. For a **present bundle** it checks neither:
     the deadline rides in the receipt and refuses nothing, and the bytes are verified by hash. So the
     deadline for a bundle is ours alone, which is why step (4) checks the whole chain, quiesce to
     deadline, itself, before every call, and why the client timeout is the only judge of how long a
     copy runs. A sent `at` is a **node stamp**, not independent arrival: the CLI requires
     `|at - its own now| <= 300 s` once, when it builds the mutation, and the supplied instant becomes
     the time of every event the export writes. With the door on the node, that is the node against
     itself, so the bound is met only by a node-clock step, or a **stall** (a suspended node, a slow
     fsync, a slow spawn or store load), between our reading `at` and the CLI building its mutation.
     The fake can step the clock and park the CLI's run in that gap. We send `at` anyway so the instant
     the proof is compared with is the one we chose and recorded. The CLI's refusal is
     `at-outside-clock-bound`, raised before the store is touched, so the id is **not spent**, no frame
     lands and the attempt is absent from the listing, and the check precedes the spent-id check. Our
     mapping: the attempt closes `not_called` with reason `clock-bound` (its number stays spent so `n`
     never goes backwards) and the next window retries. Nothing in preflight judges a clock for the
     channel: preflight is pure over `Capabilities`, the policy, the declaration and `ChannelConfig`, none of which carries a clock. A node-clock step is shown to
     the coordinator by a later observation, which may send a lease revision (section 7); a
     disconnected coordinator sends nothing, and then the CLI's refusal is the only evidence.
   - **Evidence is ours, and it is source material.** Nothing in the request binds the channel's
     collection to the frozen slot: what binds them is the frozen cgroup (the quiesce proof) plus our
     receipt check against the manifest read after the quiesce. `evidence` is the reuse check for
     staged rescue parts and stays in the attempt's row entry; it is never sent. It is a sha256 over
     the **source** material for the one set above, never over the artifacts built from it: for every
     local ref the name and commit id (`git for-each-ref`) and the upstream's; every stash entry's
     commit id; `git diff HEAD --binary --full-index`, computed in place (a `git stash create` commit
     carries a creation time and writes an object); the untracked files as sorted (path, mode,
     content sha256), hashed in place; the bytes of `git status --porcelain=v2 -z`; and the declared
     outputs' (output_id, path, kind, sha256 or `absent`) **except the rescue bundle, which is excluded from this list too**. The declared rescue bundle's path is excluded from
     the set everywhere (the untracked-file hash and the status read skip it), because the bundle is built
     from this set and a staged one would otherwise change its own digest. An output absent at capture is
     marked `absent` in our manifest only, and the call still goes so the door refuses it `output-missing`;
     a clean lane's rescue path is absent by design. Computing it builds nothing. A staged bundle records the
     digest it was built from and is presented again iff the digest recomputed after THIS window's
     quiesce equals it; otherwise it is rebuilt.
   - **Every step is bounded by the deadline.** Re-quiesce, capture and call share one window. The
     re-quiesce gets the quiesce budget, capture the rest less `policy.min_export_window`, and the
     call what remains; the reaper abandons a step at its limit (killing the child it spawned, `git`
     or `mb`), closes the attempt `not_called` (reason `step-timeout`) and releases the lock. The call
     carries a **client timeout** of `deadline - now`: at expiry the reaper kills the `mb` child,
     records `in_doubt` and releases the lock. The call runs in a named scope,
     `placement-export-<incarnation>`, that W0 also kills, so a reaper that died mid-call leaves no
     `mb` writing the store. The window's lock hold is at most `deadline - window_start` plus one
     write, measured on a **monotonic** clock so a backward step of the wall clock cannot stretch it.
     Delete and verify, which run under the same tick after an `Exported` window, are bounded by their
     own budgets (section 7): a step abandoned at its budget leaves the existing blocked retry
     (a delete leaves `pending-delete` and is resumed on the next fire; a verify leaves `deleted-unverified`), never a held lock. The harvest below has its own budget.
   - **Spent answers.** On `export-operation-spent` (or the general error) the attempt closes
     `spent_receipt` or `spent_error`, `export.state` stays as it was, and W2 allows a **continuation**
     inside the same window while the calls so far are fewer than `policy.export_calls_per_window`
     (proposal 3, at least 1); otherwise the same W2 closes the window. The time and chain checks do not
     happen at W2: they run immediately before the continuation's W1b, on the `at` it writes, so a
     failed check creates no attempt. The continuation's W1b writes `n` as one past the highest id in
     the row and re-presents the window's instants and evidence with that `at`; the owner confirms the
     door frames ids and not requests, and dedupe re-reads sources and destinations, though the proof
     has to sit inside the window. The counter can only be behind the channel after a node row restored from
     an older copy, which also resurrects that copy's phase, receipts and attempt list, and this design
     does not repair that: a `node_revision` that goes backwards is refused as stale (section 9) and is
     the real alarm. A counter k ids behind needs k spent calls and one that lands, so
     `ceil((k + 1) / export_calls_per_window)` windows, and after `H` a window opens only every
     `stranded_retry`; the design tolerates being a few ids behind, not hundreds.
   - **Window close, and the ask counters.** A window closes in the W2 that ends it, in W2w (a
     continuation that failed its checks before any attempt existed), or, for a window found open
     after a crash, in W0. `closed_as` comes from the window's last attempt: `exported` (an exported
     answer that passed the check), `partial` (a partial answer, or an exported answer that failed the
     check), `refused`, `spent` (the last attempt is spent, however the window ended: the call limit,
     the time or the clock chain), `in_doubt` (a call that returned nothing, or W0 finding an
     `in_flight` attempt), or `not_called`. `window.calls` is 0 when W1 opens the window, 1 at its
     first W1b and one more at each continuation's W1b. The same write updates `export.asks` once per
     window, never per call. The `spent` counter adds a window only when the window closed `spent`,
     and any other close resets it. The `refusal` counter is decided by `closed_as` first. A window that closed `spent`, `exported`,
     `in_doubt` for a call that merely returned nothing, or `not_called` for a reason that is not a
     clock or a stub failure resets it. Otherwise it takes a **reason** from the last attempt's stored
     `answer` and `reason` (a receipt answer stores the first request-level entry in `reason`, its `name` as `kind` and its own `detail` string as `detail`, or null):
     the code of the first `refused` entry that has no `output_id` (a **request-level refusal**, which a
     `partial` carrying one beside per-object entries also counts, though for a valid remote declaration the channel can produce none
     in a partial answer, so the rule is defensive and the fake exercises it only when a test injects one; `export-operation-spent` is such an
     entry but belongs to the `spent` counter only), or `clock` for a `not_called` of reason `clock-bound`
     or `clock-step`, or `stub` for `stub-write`, or `channel-error` for an `in_doubt` of that reason. The
     same reason as the stored one adds 1, a different one starts at 1, and any other close resets it to 0.
     W2w and W0 read the last attempt's `answer` and `reason` as stored. Reaching `policy.spent_ask_after`
     (3) or `policy.refusal_ask_after` (6) raises one ask and sets `raised`; a reset clears it. The
     asks never stop the retries.
   - **Errors that are not receipts.** A call that exits non-zero without a parseable receipt (exit 3
     with a receipt is an answer) is mapped by what it says. `at-outside-clock-bound` closes the attempt
     `not_called` (reason `clock-bound`; the store was not touched and the id is unspent). The general
     spent-operation error closes it `spent_error`. Anything else (an unknown assignment, an unreadable
     store, an expired credential, an unrecognised failure) closes it `in_doubt` with reason
     `channel-error` and the error's first line as `detail`, because the door may have framed the
     operation before failing and we cannot tell; the id stays spent and the next window opens `n + 1`.
   - **Cadence, and one due rule.** The due rule applies only while teardown has begun and the
     incarnation is neither swept nor refused (a swept or refused incarnation runs only its manifest
     convergence and never opens a window or sets `stranded`). A window is **due** when no window has
     opened yet; on every fire while `now < H`; and at or after `H` when `now - window_start(last
     window opened) >= policy.stranded_retry`, the instant persisted in the row. At most one window
     opens per fire. The last answer never decides *whether* a window opens, only what it finds. A fire
     with no window due does no export work, but step (6) still writes the row as it always does
     (`next_fire`, `last_fire`), and it is where `stranded` is set: at the first tick at or after `H`,
     on a begun, unswept, unrefused incarnation whose `export.state` is not `exported` (from `none`
     too); `stranded` stays until `exported` replaces it. A stranded export still wakes every
     `poll_interval`.
   - **What an answer does to the row, and the receipt check.** The receipt check looks at the
     **current answer alone**, never at earlier receipts (a destination pruned since an earlier attempt
     must not authorize delete; a deduplicated object lands in the current receipt too). One check
     serves both rescue shapes. Every declared output **except the rescue bundle**, by `output_id`,
     appears in `exported` with the manifest's sha256 and an off-node destination. A destination is a
     tagged value `{ store, locator }` (its label form is `tree:...`), and `store` is one of `tree`, `cold`
     (legacy, never minted now), `local-only` and `manifold`; only `manifold` leaves the node, and a
     `tree` destination counts as local, which the receipt's `cold_storage` sentence would not say. The
     check reads `store` by exact match against that closed set, so an unknown, missing or malformed
     `store` fails closed as on-node and no substring of a locator can pass. The set is a fact about the
     pinned channel, **not policy**: widening it would authorize deletes the channel cannot back. The
     channel produces `tree` for coordination text, and for large evidence and the rescue bundle
     `manifold` when a bucket is configured and a Manifold client lands it, `local-only` when no
     bucket is configured, and a named refusal (no destination) when a configured bucket cannot be
     reached; the fake emits exactly these. And the rescue: a bundle lane has the declared bundle
     in `exported` the same way (hash, off-node); a clean lane's receipt carries `empty_rescue` and no
     `exported` entry for the rescue (the receipt leaves the declared rescue output in neither list). The
     check runs **per declared output, on every non-spent receipt, over every declared output except a bundle an `empty_rescue`
     settles** (the receipt leaves that bundle in neither list; `receipt-missing` is purely defensive, because for a valid
     remote declaration the channel places every declared output in `exported` or `refused`): an output in `exported` whose hash
     matches and whose destination is off-node passes and is added to the receipts; an output in
     `exported` whose hash differs is entered in `remaining` as (`output_id`, `receipt-mismatch`) and not
     added; one on the node as (`output_id`, `destination-on-node`) and not added (this code wins when an entry has both faults); an output in the
     receipt's own `refused` keeps that entry and its code; an output in neither list is entered as
     (`output_id`, `receipt-missing`). `remaining` is the receipt's `refused` entries plus the check's
     failures, never two for one output (the receipt's own entry wins). In `remaining` and `missing` the
     **name is always a code** and `output_id` the output it concerns (null for a request-level code), as
     in the channel's own `refused` entries. The table below summarizes that one rule and adds nothing:

     | Answer | `export.state` after W2 | `receipts` | `remaining` | `rescue`, `undeclared` |
     |---|---|---|---|---|
     | `exported`, no check failure | `exported`, and phase `deleting` | the passed outputs | cleared | `present` if the bundle passed, `empty` if the receipt carries `empty_rescue`; `undeclared` = the receipt's sentence |
     | `exported`, any check failure | `partial` | the passed outputs | the check's failures | `present` only if the bundle itself passed, `empty` if the receipt carries `empty_rescue`, else unchanged |
     | `partial` | `partial` | the passed outputs | the receipt's `refused` entries plus the check's failures | as the previous row; `undeclared` updated |
     | `refused` | `refused` | the passed outputs, if the receipt lists any | the receipt's `refused` entries plus the check's failures | `missing` if an entry is `rescue-missing`, else unchanged |
     | spent (either kind), `in_doubt`, `not_called` | unchanged (`none` until a real answer) | unchanged | unchanged | unchanged |

     `receipts` is informational: a list of (output_id, sha256, destination, expires_at, operation_id)
     that only grows, and delete never rests on it. Once `stranded`, `refused` and `partial` answers
     leave the label alone and only `exported` replaces it. A call that crosses `H` follows the table
     like any other; step (6) sets `stranded` as above.
   - **The row stays bounded.** The row keeps `n` and the detail of the last D attempts, D =
     `policy.export_attempt_detail` (proposal 8, at least 1); older attempts are the ids `1..=n-D`
     (none while `n <= D`), enough because an id is derived from `n`. Everything a counter or a
     reconciliation needs beyond that lives in `export.asks`, `export.window` and the receipts. Before the
     first window the section holds `state: none`, `expires_at: null`, `n: 0`, `window: null`, `attempts: []`,
     `asks: { refusal: { reason: null, count: 0, raised: false }, spent: { windows: 0, raised: false } }`,
     `receipts: []`, `rescue: null`, `undeclared: null`, `remaining: []`, `actor` (the declaration's), `journal: { destination, prefix, config_digest }` (recorded at establish, never null) and `harvest: {
     covers: null, acked: null, error: null }`; `export_reconciliation` is null until `gone`.

   **What a fire does with the export.** One precedence: (1) `export.state = exported`: no window,
   delete resumes (a restart after delete began never exports again). (2) Otherwise W0 has already made
   any leftover `in_flight` an `in_doubt` and closed any window found open. (3) Otherwise, if a window
   is due, open `n + 1`: a first attempt for the first window, and for every later one whatever the
   previous attempt left (`in_doubt`, `not_called`, refused, partial, spent, or a stranded export). (4)
   Otherwise do no export work. The harvest (below) runs after all of this, and step (6) then sets
   `stranded` as above. The answer table says what each answer does to the state, and nothing else
   decides it.

   **The journal, its harvest, and the reconciliation.** Three things that revision 11 ran together
   are separate.

   - **One incarnation root.** Section 3 names the three roots and the geometry preflight judges: the checkout, the lane
     roots, and `incarnation_root`, the absolute directory that contains the checkout and the `outputs` allocation as siblings. The
     channel's `slot_root` argument is the incarnation root: the channel canonicalizes each declared file and refuses
     `output-escapes-slot` unless it lies under that root, and it does not follow links, so a link from the checkout out to the outputs
     allocation is refused and the outputs allocation is a real directory. Every other rule keeps its own root: `Bind` proves the
     harness's working directory is the checkout; quiesce verifies holders of any open file under any lane root, the outputs allocation
     included, and delete works over the lane roots; the lane handle writes under the lane roots and nowhere else; and preflight
     judges the geometry in one basis, relative to `incarnation_root`. The channel does not need that root to be a repository.
   - **The object destination** decides whether delete is safe. Bytes that stayed on the node die with
     it, whatever a journal says, so delete is authorized only when the answer passes the check
     above, whose destinations must be off-node by `store`. Preflight requires **both** `Capabilities.outputs_destination_off_node` and a `ColdHome::Manifold` with
     `manifold_client`; either failing is `OutputsDestinationOnNode`, so a `Local` cold home, the common case,
     is refused. A backend whose configuration cannot provide
     that is refused at preflight (`OutputsDestinationOnNode`, from
     `Capabilities.outputs_destination_off_node`, which means what it says: every kind a remote
     declaration permits, and the harvest, land at `manifold` under this backend's actual configuration,
     judged from that configuration and never from the mere presence of a bucket). **No real Manifold
     client ships in the channel yet**: a configured bucket refuses its cold objects by name and a
     missing one keeps them `local-only`, so `manifold` cannot occur against a real backend today and
     every real backend is refused at preflight. The fake models `manifold`; the client's absence is
     what stands between slice 1 and a real backend (sections 14 and 16). Kind decides destination: the
     channel keeps **coordination text in the tree**, which is on the node, so a receipt holding such an
     output can never authorize deleting a node. A remote declaration therefore declares no
     `coordination-text` or `small-text` output (preflight refuses both under `DeclarationInvalid`), and
     a lane's handoff for a remote slot is declared as `large-evidence`; where a remote lane's
     coordination text should go is an open question to the outputs owner. The handoff counts
     against the evidence bound and carries the incarnation's `expires_at`. The declaration names the handoff
     (`handoff`, an `output_id`). Because the warning writes it only on expiry, **the reaper writes a stub
     for it in each window's capture (step (3)), after the quiesce verifies and before `evidence` is computed and the manifest read, if the
     file is absent** (naming the reason, expiry or stop). It is written after the freeze, so it cannot
     race the lane or an escaped writer, and it lands under the `outputs` allocation, a sibling of the
     checkout, so it is never an untracked file in the repository and a clean lane stays clean and can
     still prove an empty rescue. A stub write that fails closes the attempt `not_called` (reason
     `stub-write`), and an absent handoff therefore never meets `output-missing` and strands a node whose
     rescue succeeded.
   - **The store** is what a listing needs: the channel judges each operation against the assignment's
     own declarations, so a copied journal file alone cannot answer `export-operations` later. It lives
     on the node, in a directory of the contract allocation (sized by `policy.export_store_bytes`,
     proposal 64 MiB, in the headroom check), and it grows by a few events per attempt. **Something has to
     put the assignment in it.** `WriteContract` seeds the store on the node: `mb init`, then `mb assignment init`
     (the store's configuration: the partition, outputs tree and quotas from the policy's `store_seed`; the cold home from
     `ChannelConfig`; and a coordinator lane for the actor's **registry and lane**, because the store's coordinator list holds those two and
     never looks at the generation digest, which travels with every call instead), then `mb assignment create` for `assignment_id` with
     `declaration.json`'s outputs, then reads the assignment back and compares its declared outputs (output_id,
     kind, path) with `declaration.json`; a mismatch fails `WriteContract` (`NodeWriteFailed`, detail
     `store-declaration-mismatch`) before the reaper is armed, so the declarations the spent fingerprint
     covers and the manifest we check against are one list. `owner_record` is not a creation field; it exists
     only on the export request. The store's own `init` judges what it is given (for one, the outputs tree must resolve under an
     `ignored/experiments/` pair of whole components) and its refusal fails `WriteContract` (`NodeWriteFailed`, detail `store-init-refused`);
     this design judges none of it, and the fake's seeding stub records the seed and validates only the three things the design relies on
     and tests: the cold home equals `ChannelConfig.cold_home`, the actor's registry and lane are a declared coordinator lane, and the
     read-back declarations match. The exact arguments of `init` and `create` belong to the outputs owner; the fake
     models them. With the store seeded, `unknown-assignment` can only mean the store was lost or the id mistyped.
   - **The harvest** is the node running `mb --readonly --json assignment export-operations
     <assignment_id> --op-prefix export:<incarnation>:` itself and writing that JSON, a locked snapshot
     taken through `mb`, to one object per revision under a reserved prefix in the incarnation's off-node destination
     (`<journal.prefix><node_revision>.json`), with the **harvest credential** (section 5): create-only under that prefix, and not the node
     credential the channel's own export runs under, which reads back and re-reads destinations.
     **The address is pinned at establish**: the destination is the bucket of `ChannelConfig.cold_home` (a
     `Local` home is refused at preflight)
     and the prefix is `policy.journal_prefix` (default `journal/`) followed by the **incarnation id**
     and a `/`, so an object key `<journal.prefix><node_revision>.json` is unique to the incarnation even
     in a shared bucket. The pair is copied into the intent row at `Intent` (with the `ChannelConfig`'s
     digest, so it exists before any reservation does), into the contract and into the row
     (`export.journal: { destination, prefix, config_digest }`); the harvest credential is minted scoped to that
     prefix and is create-only, and the put is **create-if-absent, with "already exists" counting as an
     acknowledgement**, so a lost acknowledgement, a retry after a timeout and a harvest after `torn-down` all
     converge and no put can overwrite a copy. That is a **snapshot rule, stated as one**: the first copy to land for a `covers` is
     the copy of record, and it is not necessarily the copy a second harvest would have taken, because the channel re-reads every
     destination when it lists, so a Manifold read that failed transiently at that moment reports an object under `remaining` that the
     next harvest would find `exported`. Such a copy only ever under-reports (it can leave an object in `missing` that the destination
     holds, never count one it does not), a later `covers` supersedes it, and the coordinator labels what it used as of that revision. The
     coordinator reconciles from the recorded pair, never from a later policy. The journal objects are raw puts outside the
     channel's quotas (they spend no salvage quota); there is one per `covers` revision, so a stranded lane
     adds on the order of a couple of dozen a day; the harvest credential cannot delete and the coordinator
     never does, so their retention is a lifecycle requirement on that prefix (`journal_retention`), an open
     question to the destination's owner. The outputs owner
     confirmed that a raw put under that reserved prefix is within a write-only credential's scope; this design therefore gives the
     harvest a credential of its own and keeps the export's, which reads, out of it, and whether a create-only credential can be scoped to a
     prefix at the destination is `Capabilities.journal_harvest`, a question to the destination's owner. The owner also confirmed that making the
     harvest a declared output would be circular, since the snapshot includes the export being made.
     The object is `{ node_revision, taken_at (node clock), result }`, `result` being the listing, or
     `{ error: unknown-assignment | other, detail }` when `mb` exits non-zero. `unknown-assignment` is recognized by the
     channel's invalid-argument text, which is templated with the id (`no assignment <id> in this store;` with more text after it), so the
     pinned constant is a **pattern**: the text before the id and the text after it, matched with the harvest's own assignment id between
     them, and a test pins both halves against the pinned channel source. Any other non-zero exit is `other`, carrying the first line as
     `detail`; there is no third variant, because the only distinction the design needs is between a store that lost its seed and one that
     cannot say (`unreadable-copy` below is a harvested object that does not parse, which is a different thing). The harvest runs `mb`
     with the Manifold client configuration the export used, since a listing taken without it reports manifold objects in `remaining`, not
     `exported`. So a store that lost its seed reads differently from an empty listing (the assignment exists and framed nothing)
     and from an unreadable copy. A backend whose
     capabilities say the harvest credential cannot be minted is refused at preflight (`JournalHarvestMissing`,
     from `Capabilities.journal_harvest`). The harvest is **not part of the export call**.

   **The harvest is in the write sequence and outlives the export.** After a tick's window, and
   after delete and verify when it ran them, and before step (6), the reaper harvests if `acked < covers` (a null `covers` means nothing to harvest; a null `acked` below a non-null
   `covers` is due; a successful harvest clears `error`):
   row fields `export.harvest: { covers, acked, error }` hold the `node_revision` the last W0 or W2
   covered and the last acknowledged one, the object a harvest writes is named by the `covers` it covers,
   and the write that records `acked` is W4. A failed or timed-out harvest (its own budget,
   `policy.harvest_budget`, proposal 60 s, spent after the window and outside
   `min_export_window`'s arithmetic) leaves `acked < covers` and is **retried on every fire**, `torn-down`
   included, until acknowledged or the node is gone. Delete is **not** gated on the harvest: once the
   answer has passed the check the bytes are off the node, and a dead harvest destination must not
   strand a delete. Before any harvest W0 has killed the call scope, so the snapshot never races a
   writer: it can frame an operation whose objects never landed (it says what is held when taken) and
   that is the loss report working. A node lost before its first acknowledged harvest is the
   `no-harvest` case below.

   **Reconciliation after `gone`** turns on what the coordinator can actually know, because teardown,
   `swept` and the node's `refused` flag are node-written and a disconnected coordinator is the case
   the harvest exists for. A row whose `placement.arming_started` is false (the coordinator writes it before the `StartReaper` verb,
   so a crash between the verb taking effect and the row learning of it still reads true) provably never armed a
   reaper: it has nothing to reconcile: `channel_holds: not_applicable`, `source: null`, `journal_as_of: null`,
   `read_at` the coordinator's clock, `final: true`, `best_operation: null`, `objects: []`, `missing: []`,
   `newer_unreadable: null`. Every other row is read: the presence of a copy is itself proof that
   teardown began. If no parseable copy exists the reading is `unread`, and the one ask follows one precedence: (1) if
   any copy exists, readable or not, teardown demonstrably began, so the ask is raised; (2) otherwise a row last
   observed `swept` or `refused` raises none (a swept incarnation never exports); (3) otherwise the ask is
   raised iff the coordinator observed a `teardown_phase` other than `none` or its own clock is past `E` through
   the measured offset; (4) otherwise none. The harvested objects in the destination are read
   in order of the `node_revision` they cover and never of a clock (a node clock that stepped back must
   not make an older copy win), and the reading takes the **newest one that parses to a listing**: an unreadable or
   node-error copy on top does not discard an older readable one, it is recorded (`newer_unreadable`)
   and the reading is labelled as of the older copy. The coordinator reads once at `gone` and once more
   after `policy.harvest_grace` (proposal 5 minutes, in the **coordinator's** clock, measured from the
   `gone` observation), and settles on the newer of the two: the grace exists for a put that was in
   flight when the node died, and for nothing else. After that, a read is final. Readings are kept apart in
   `export_reconciliation.source`: `harvested` (a copy parsed), `no-harvest` (no copy ever arrived),
   `unreadable-copy` (copies are there and none parses) and `node-error` (the newest copy carries the
   node's own `mb` error and no older one parses). The row is a tombstone after `gone` and its loss
   report is never pruned (section 9).

   Over a harvested listing's `operations` (each an `ExportStatusReport`):

   - **Off-node only.** Reconciliation applies the same predicate as the receipt check: an `exported`
     entry counts only if its `destination.store` is `manifold`. An entry on the node (`tree`,
     `local-only`, `cold`, or an unknown store) died with it, so it is never counted, and it is listed
     in `missing` with name `lost-with-node` and the entry's `output_id`.
   - **`all`**: some operation reads `status = exported` **and every one of its `exported` entries is
     off-node** (the channel defines `exported` as every declaration held now, destinations re-read,
     with the rescue present or proven empty). A deduplicated object gets its own record under the
     later operation, so that operation holds it; nothing is stitched across operations.
   - **`some`**: no operation qualifies for `all`, but at least one holds an off-node object in
     `exported`, or an accepted `empty_rescue` (the proof lives in the journal and counts as something
     the channel holds). **`nothing`**: neither, which includes an empty listing.
   - **`best_operation`**: the operation that qualifies for `all` (the latest in journal order), else the
     one holding the most off-node objects (plus one for an accepted empty rescue), ties to the later;
     null when the listing is empty.
   - **`objects`**: every off-node `exported` entry, keyed by (output_id, sha256, destination), with its
     expiry and operation id. **`missing`**: the best operation's `remaining` as (output_id, name, detail),
     plus its `lost-with-node` entries; for an empty
     listing, every declared output by `output_id` (the rescue bundle's included) with name
     `never-framed`; the rescue is the row's `rescue` field, never a second entry.
     `rescue` on the row says `present`, `empty` or `missing` from the best operation.
   - **`no-harvest`, `unreadable-copy`, `node-error`**: `channel_holds: unread`, and the coordinator does
     not discard what the node last reported. The last observed node row still holds the attempts, the
     receipts and `remaining`; they are presented as `objects` and `missing` **labelled node-reported**
     (`objects[].confirmed = false`). `missing` is built by one rule, once per declared output with the rescue bundle included, taking the
     first case that applies: (a) the output has an entry in the node row's `remaining`: that entry, whatever its code, listed nowhere
     else (a bundle refused, or entered `destination-on-node`, is covered here); (b) it has a node-reported receipt: it is an object
     and not missing; (c) it is the bundle and the row said `rescue: present` or `empty`: omitted, since the rescue is settled; (d) it is the
     bundle and the row said `rescue: missing`: `{ output_id, name: rescue-missing, detail }`; (e) otherwise `{ output_id, name:
     journal-not-harvested, detail }`, which is also what a bundle the row never judged (`rescue: null`) gets. No output is listed twice. The
     ask follows the precedence above, and the reading is final after the grace, not re-read forever. `newer_unreadable` records the
     `node_revision` of the newest copy that did not parse, a node-error copy included, when it is newer than the copy the reading uses.
     With no copy that parses it is the newest unreadable copy's revision (and `journal_as_of` is null); with no copy at all
     (`no-harvest`) there is nothing to name and it is null.
   - **The best operation's `rescue`**: `present` iff the bundle is in its off-node `exported`; `empty`
     iff its `empty_rescue` is present; otherwise `missing`, so a bundle sitting `local-only` reads
     `missing`.

   The lane's **`assignment_id`** is the channel's key (an assignment id, with `owner_record` the opaque
   owner name); both are coordinator-written row fields beside `owner`, not inside that exact-key
   record, whose keys wait on the admission and ledger owners; they are also in the declaration the node
   reads. The ledger shape is not agreed between the outputs and ledger owners, so nothing here builds on
   more than those names.
3. **Delete,** only after an `exported` answer that passed the receipt check (destinations off the node): first kill what is left in the frozen lane cgroup, because a frozen
   process keeps its descriptors and a process holding a deleted file keeps its bytes; then the lane roots (slot, including an adopted checkout, state,
   cache, outputs, eden) with bytes before and after. The contract directory and the node row are exempt: they survive until the node is gone.
4. **Verify.** Bytes under the lane roots are zero; anything left names its path and holder. A
   verify that cannot prove zero is `deleted-unverified`, never verified.
5. **Halt**, by the coordinator, only after the row says the export finished. **Confirm
   gone**, a separate later check.

`Refused` and `Partial` keep the slot and the row standing, and the reaper retries every fire,
each window under a fresh attempt id, until the horizon `H`. Only when `H` arrives with the answer still not `Exported` does the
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
                 arming_started,                  // coordinator: written BEFORE the StartReaper verb and never cleared
                 teardown_phase: none | quiescing | exporting | deleting | verifying | torn-down,  // node
                 delivered_at, bound, late_ready,
                 begun_at, swept, refused },   // begun_at, swept and refused are node-written
  reservation: { state: held | gone | unknown, last_inspect, doubt_since },   // the platform's answer
  node:        { reachable: yes | no | unknown, last_seen },                 // the node's answer
  assignment_id, owner_record,                                               // coordinator; the channel's key and its opaque owner name,
                                                                            // beside `owner` (the admission design's exact-key record)
  export:      { state: none | exported | refused | partial | stranded,     // set only as section 8's answer table says
                 expires_at,                                                // pinned when the first window opens
                 actor,                                                     // { registry, lane, generation_digest }, fixed in the declaration (section 8)
                 n,                                                         // u64: the highest attempt opened
                 window: { first_n, last_n, calls, closed_as },             // closed_as: null while open, else
                                                                            // exported | refused | partial | spent | in_doubt | not_called
                 attempts: [{ n, operation_id, window_start, quiesced_at, captured_at, at, deadline, evidence,
                              answer: in_flight | exported | refused | partial | spent_receipt | spent_error
                                      | in_doubt | not_called,
                              reason: { kind, detail } | null }],           // kind: the request-level code or the reason name; detail: a string, { pids: [u32] } for escaped-writer, or null (for a receipt answer, the request-level entry's `name` and its own `detail` string); a window with only per-object entries stores a null reason and resets the refusal counter; the last D; older ones are the ids 1..=n-D, none while n <= D;
                                                                            // quiesced_at, captured_at, at and evidence are null until W1b;
                                                                            // detail: a string, { pids: [u32] } for escaped-writer, or null
                 asks: { refusal: { reason, count, raised }, spent: { windows, raised } },
                 receipts: [{ output_id, sha256, destination, expires_at, operation_id }],   // informational; only grows
                 rescue: null | present | empty | missing,
                 undeclared: string | null,                                        // the receipt's own sentence, no inventory
                 remaining: [{ output_id, name, detail }],           // name is always a code; output_id null for a request-level code
                 journal: { destination, prefix, config_digest },                          // pinned at establish; the harvest address
                 harvest: { covers, acked, error } },                       // node_revisions last written / last acknowledged; last error or null
  export_reconciliation: { channel_holds: all | some | nothing | unread | not_applicable,   // coordinator, after gone; null before
                           source: null | harvested | no-harvest | unreadable-copy | node-error,   // null only for not_applicable
                           journal_as_of,                                   // the node_revision the copy covers; null unless harvested
                           read_at, final,                                  // coordinator clock; final is true after harvest_grace
                           best_operation,                                  // null when there is none
                           objects: [{ output_id, sha256, destination, expires_at, operation_id, confirmed }],
                           missing: [{ output_id, name, detail }],           // objects are node-reported (confirmed false) when unread
                           newer_unreadable },                              // node_revision of a newer copy that did not parse, else null
  teardown:    { disk: not-started | pending-delete | deleted-unverified | deleted-verified, proof },

  lease:    { ours, guaranteed_until, effective, revision,
              margin: { quiesce, export, delete, verify, harvest, skew }, renewal_rule },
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
  reaper deletes only what its manifest proves, adopted checkout included. The
  channel's `undeclared` sentence is different: bytes under a slot the lane owns that its outputs did not
  declare; they die with the slot and the receipt says so without inventorying them.
- **Identity.** `owner` is the admission design's exact-key record (the outputs channel's own `owner_record` is a separate opaque name);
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
- **Receipts** hold references and digests into the outputs channel, never bodies; `undeclared` is the
  channel's own sentence, and `remaining` is (name, detail).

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
nodes the owner holds, with a cap sized for lanes. **For the node**: two narrow per-incarnation
credentials, the channel's own outputs credential and a create-only harvest credential for the journal prefix, and no general exec
credential (section 5).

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
| Preflight refuses (expiry unreported or ceiling-only, no fence, no node credential, no harvest credential, no headroom, scheduler not persistent) | nothing reserved | owner policy only | "refused at preflight: <reason>" |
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
| Reaper dies between W1 and its call, or mid-call, or before W2 | the row: that attempt is `in_doubt` and its window closes (W0, the next tick's step (1), after killing the call scope) | the next window under `n + 1` when the due rule says so; the id is never called again | `ExportIncomplete`; the attempt list shows the in-doubt id |
| A row write fails inside a tick (W0, W1, W1b, W2, W2w, W3 or W4) | the row as it was | the next tick, which starts from the file; W0 and the due rule decide | `RowWriteFailed`; nothing was sent for a failed W1b, and a recorded answer is never persisted by step (6) |
| The channel says the id is spent | the row: the attempt is `spent_receipt` (the normal case) or `spent_error` (a frame field changed: an anomaly), the export state unchanged | a continuation in the same window if W2 allowed one and its own check passes just before its W1b (otherwise W2w closes the window); the window closes in that W2 when no continuation is allowed | nothing, until `spent_ask_after` windows in a row close spent: one ask |
| A call, re-quiesce or capture outlives its limit | the row: `in_doubt` after a call's client timeout (the `mb` child is killed), `not_called` (reason `step-timeout`) otherwise | the next window | `ExportIncomplete`; the lock was released at the limit |
| The window is spent before the call, the clock chain breaks, or the CLI refuses `at-outside-clock-bound` | the row: `not_called`, reason `window_spent`, `clock-step` or `clock-bound` | the next window | `ExportIncomplete`; `clock-bound` and `clock-step` both feed the refusal counter as reason `clock` |
| The same request-level refusal, window after window, or `clock-bound`, `stub-write` or `channel-error` (an expired credential is a `channel-error`) | the row: `refused`, or `not_called`, or `in_doubt` as mapped | the reaper, every window | one ask after `refusal_ask_after`; the retries go on |
| Delete outlives its budget | the row: `pending-delete` stays (W3 records only a finished delete) | the next fire resumes delete | `ExportIncomplete` is not shown: the row says deleting |
| Verify outlives its budget, or cannot prove zero | the row: `deleted-unverified` | the next fire verifies again | the path and holder named |
| Crash after a spent W2 that allowed a continuation, or a failed continuation W1b | the row: the window is open behind a durable `spent_*` | the next tick's W0 closes it `spent`; a new window only if due | nothing |
| An `mb` error with no receipt (unknown assignment, unreadable store, expired credential) | the row: `in_doubt`, reason `channel-error` | the next window under `n + 1` | one ask after `refusal_ask_after`; the retries go on |
| A harvest fails, times out or finds its credential expired | the row: `harvest.acked < covers`, `harvest.error` (`credential-expired` for the last) | every fire, `torn-down` included, until acknowledged or the node is gone | nothing; delete is not gated on it |
| A node lost before its first acknowledged harvest | the row's last node-reported export section | none | `unread`, `journal-not-harvested`, one ask by the stated precedence; final after `harvest_grace` |
| Reconciliation after `gone` | the harvested copy with the highest `node_revision`, read at `gone` and once more after `harvest_grace` | the coordinator, twice, then final | `channel_holds`, `source`, the objects and where they are, what is missing |
| An attempt's re-quiesce fails (an escaped writer) | the row: the attempt is `not_called`, its number stays spent | the reaper, every fire | `EscapedWriter` with pids named; nothing was sent to the channel |
| Clean lane, nothing unpushed | the row | none needed | a receipt with an empty rescue record |
| Delete unverified, a holder remains | the row stays `deleted-unverified` | the next reaper fire | the path and holder named |
| Platform says held, node unreachable | the row: `reservation: held`, `node: unreachable` | the census pass each cycle | two answers, two gaps |
| Observation fails at teardown | the row; `unknown` | the census pass each cycle | doubt clock, then one ask after `doubt_budget` |
| Platform answers "expired" early | the row | none | `gone` at that observation; the harvested journal is read at that observation and once more after `harvest_grace` |
| Cap exceeded at start | none (nothing reserved) | after another lane ends | "refused at reserve: OverCap" |

## 13. The fake backend, and the proof plan

A fake node is a directory tree under a test root with its **own clock, separate from the
coordinator's**, a fake free-space figure, programmable faults and crash points, and a lane handle
that can write only under the lane roots, the checkout and the outputs allocation among them (plus an escaped-process handle that can write while
outside the lane cgroup). It implements `Backend` completely. The node reaper under test is the
real `placement::reaper` state machine, run against a node store that is **rebuilt from the node's
files before every tick**, advancing the node clock to each returned `next_fire`, so a test proves
the state was serialized, shares no in-memory type with the coordinator, and holds only the two narrow
credentials. Dropping every coordinator object first is part of the expiry test, not a substitute for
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
| Preflight (checks) | `preflight_refuses_unreported_expiry`, `preflight_refuses_ceiling_only_expiry`, `preflight_refuses_without_fence`, `preflight_refuses_process_group_fence`, `preflight_refuses_without_node_credential`, `preflight_refuses_without_contract_headroom`, `preflight_refuses_nonpersistent_scheduler`, `preflight_refuses_public_repo_without_egress`, `preflight_refuses_a_channel_without_the_listing`, `preflight_refuses_a_destination_on_the_node`, `preflight_refuses_without_a_journal_harvest` |
| Reserve (faults and checks) | `identity_denied_tombstones_the_intent_row`, `over_cap_refuses_with_nothing_reserved`, `short_grant_after_create_keeps_the_row_and_the_cap_slot`, `grant_without_expiry_after_create_keeps_the_row`, `unknown_reservation_counts_against_the_cap`, `unknown_reservation_is_reconciled_each_pass`, `ceiling_absent_starts_doubt_at_the_guarantee` |
| Establish (checks and faults) | `refuses_when_never_ready`, `refuses_build_mismatch`, `refuses_wrong_checkout_at_probe`, `refuses_checkout_larger_than_the_slot`, `refuses_when_reaper_absent_before_any_slot`, `refuses_unbound_working_directory`, `refuses_a_request_the_pool_cannot_fit_with_arithmetic`, `unproven_pool_is_ledger_only`, `observe_only_without_a_reason_fails_to_load` |
| Ordering | `no_input_precedes_the_contract` (the delivery plan's inputs are absent on every failure and ordered on success), `session_is_created_with_no_prompt`, `no_lane_created_bytes_before_the_timer`, `oversize_adopted_checkout_is_recorded_on_the_refused_held_row_and_raises_counted_above_face`, `adopted_checkout_is_in_the_manifest` |
| Delivery plan | `goal_landed_orientation_failed_is_represented`, `orientation_waits_for_the_input_it_follows`, `goal_is_confirmed_by_state_not_history`, `retry_uses_the_same_key` |
| Crash inside steps | `crash_inside_each_verb_leaves_no_uncounted_bytes` (actual bytes never exceed counted, and counted falls after verified delete), `crash_during_reserve_leaves_intent_row_counted`, `crash_mid_slot_creation_deletes_by_manifest`, `crash_mid_export_never_reuses_an_id_and_the_next_window_exports_again`, `crash_in_unwind_window_is_swept`, `never_live_slot_is_swept_without_quiesce_or_export` |
| Node alone | `expiry_with_no_coordinator_alive` (node rebuilt from files, separate clock), `tick_returns_next_fire_and_the_inbox_is_polled`, `early_stop_runs_the_same_timeline`, `renewal_is_read_by_the_next_fire_and_acknowledged`, `renewal_is_rechecked_at_apply`, `renewal_after_teardown_is_refused`, `clock_step_beyond_the_allowance_moves_effective_by_revision`, `early_disappearance_reconciles_the_channel`, `reboot_keeps_identity_and_the_scheduler_fires_again` |
| Single driver | `stop_writes_a_request_and_waits_a_bounded_time`, `coordinator_never_writes_node_sections`, `teardown_starts_once_when_timer_and_stop_race`, `unwind_after_arming_is_the_reapers_work`, `contract_and_node_row_survive_until_gone` |
| Sweep and begin | `begin_marker_ends_sweep_eligibility`, `sweep_is_terminal_against_late_establish_verbs`, `crash_between_a_landed_brief_and_any_mark_is_not_swept`, `slow_coordinator_crossing_sweep_after_sees_refusal_not_orphan_bytes` |
| Cadence and credential | `scheduler_fires_up_to_a_poll_interval_late_inside_the_margin`, `skew_includes_one_poll_interval_and_a_margin_without_it_is_refused`, `ticks_are_single_flight_and_a_crashed_holder_does_not_wedge_the_next`, `node_verbs_hold_the_incarnation_lock_for_their_whole_run`, `sweep_interleaved_inside_create_slot_cannot_leave_bytes`, `begin_without_acknowledgement_sends_no_input_and_the_lease_runs`, `begin_retry_is_idempotent`, `swept_incarnation_keeps_converging_to_zero`, `both_credentials_outlive_the_horizon_and_the_fake_enforces_their_expiry`, `every_attempts_deadline_is_its_own_window_start_plus_the_quiesce_and_export_budgets`, `not_sent_is_never_retried_before_its_prerequisite`, `goal_landed_orientation_failed_is_a_live_lane`, `worst_case_lateness_step_and_full_budgets_end_by_the_horizon`, `a_tick_does_every_due_phase_before_it_releases_the_lock`, `next_fire_is_always_in_the_future` (hard cases: a blocked export that ends past the next boundary, and a stranded export after `H` with no boundary left), `swept_or_refused_runs_only_manifest_convergence`, `stop_for_a_never_begun_incarnation_is_a_refuse`, `begin_beside_a_due_teardown_is_rejected_with_teardown_due`, `begin_then_stop_in_one_inbox_is_not_accepted_for_delivery`, `inbox_applies_in_sequence_order_not_directory_order`, `warning_is_written_in_the_phase_step`, `begin_applied_before_the_sweep_decision_saves_the_lane`, `begin_after_swept_is_rejected_with_a_typed_reason_and_ends_establish_at_once`, `renewal_applied_in_a_tick_governs_that_ticks_expiry_decision` |
| Boundary | `lane_cannot_write_the_contract_under_other_uid`, `accident_boundary_flags_tamper_against_the_anchor`, `a_full_lane_pool_cannot_block_the_reapers_writes` (the fake bounds the lane pool and shows the node's own writes still land; preallocation itself is not modelled) |
| Quiesce | `quiesce_freezes_the_lane_cgroup_and_accepts_frozen_holders`, `escaped_writer_blocks_export_and_is_named`, `halt_never_precedes_export`, `unreachable_node_stop_does_not_halt` |
| Lease | `lease_arithmetic_properties` (`effective <= min(O,G) - M`; phases fit inside `H`), `timeline_matches_the_worked_example` (the only test that may hard-code policy numbers) |
| Outputs | `export_three_answers`, `retry_is_a_fresh_window_that_carries_its_own_rescue`, `every_attempt_uses_a_fresh_operation_id`, `the_attempt_is_written_before_the_requiesce_and_the_call`, `a_leftover_in_flight_becomes_in_doubt_at_w0_and_the_call_scope_is_killed`, `a_crash_at_each_point_between_w1_and_w2_opens_the_next_n`, `exported_is_durable_before_delete_starts_and_a_crash_after_it_resumes_delete_without_exporting`, `a_failed_write_ends_the_tick_before_step_6`, `the_phase_becomes_exporting_at_w1b`, `a_reused_id_is_spent_whatever_the_first_attempt_answered`, `the_spent_fingerprint_ignores_t0_at_and_deadline_and_covers_commit_owner_expiry_rescue_slot_root_declarations_assignment_actor_and_claim_generation`, `expires_at_is_pinned_for_the_incarnation_and_a_recomputed_one_turns_spent_into_the_general_error`, `a_spent_receipt_and_a_spent_error_are_recorded_apart`, `a_continuation_is_allowed_by_the_spent_w2_and_checked_just_before_its_w1b_on_the_at_it_writes`, `a_continuation_that_fails_its_checks_closes_the_window_in_w2w_with_no_attempt`, `a_counter_k_behind_needs_ceil_k_plus_1_over_calls_windows`, `each_window_quiesces_again_and_captures_after_its_own_t0_and_a_continuation_does_not`, `a_proof_quiesced_before_t0_is_refused_by_the_fake_and_so_is_one_captured_after_at_or_past_the_deadline`, `a_bundle_past_the_deadline_is_not_refused_by_the_door_and_the_reaper_checks_the_whole_chain_itself`, `a_staged_bundle_is_presented_again_only_when_the_whole_evidence_digest_matches` (a stash entry or another local ref changes it), `the_rescue_and_the_evidence_cover_every_local_ref_and_the_stash`, `a_failed_requiesce_calls_nothing_and_closes_the_attempt_not_called`, `a_window_with_too_little_left_calls_nothing`, `a_hung_requiesce_capture_or_call_is_abandoned_at_its_limit_the_child_is_killed_and_the_lock_released`, `a_hung_delete_or_verify_is_abandoned_at_its_budget_and_retried`, `the_wall_clock_stepping_back_cannot_stretch_the_lock_hold`, `the_operation_id_fits_the_owners_bound_and_the_prefix_matches_only_its_incarnation`, `at_exactly_300_seconds_is_accepted_and_beyond_it_closes_the_attempt_not_called_with_the_id_unspent_and_absent_from_the_listing`, `the_clock_check_precedes_the_spent_id_check`, `a_stall_parked_between_reading_at_and_the_cli_run_meets_the_bound_without_a_step`, `the_receipt_check_uses_the_current_answer_alone`, `a_clean_lane_exports_with_an_empty_rescue_and_needs_no_receipt_for_it`, `a_destination_on_the_node_is_a_partial_and_never_authorizes_delete` (a clean lane included), `a_declared_name_is_the_channels_output_id_and_remaining_keeps_the_code_beside_it`, `the_store_is_seeded_at_write_contract_and_a_declaration_mismatch_fails_it`, `an_mb_error_without_a_receipt_maps_as_the_taxonomy_says`, `w0_never_rewrites_a_durable_spent_answer_and_closes_the_window_spent`, `a_crash_between_a_spent_w2_and_its_continuation_leaves_a_window_w0_closes`, `window_calls_starts_at_zero_and_counts_each_w1b`, `a_request_level_refusal_is_a_refused_entry_with_no_output_id`, `covers_is_set_only_by_w0_and_w2_and_a_crash_between_w2_and_the_harvest_leaves_acked_below_covers`, `reconciliation_falls_back_to_the_newest_readable_copy_and_records_the_newer_unreadable_one`,  `harvest_budget_is_in_the_margin_and_the_worked_example_ends_at_h`, `the_evidence_excludes_the_rescue_path_and_marks_an_absent_output`, `only_a_manifold_destination_is_off_the_node_and_a_tree_destination_counts_as_local`, `the_store_tag_is_read_by_exact_match_and_an_unknown_or_missing_store_fails_closed`, `reconciliation_never_counts_an_on_node_entry_as_held_and_lists_it_lost_with_node`, `a_clean_lane_with_a_local_only_output_is_a_partial_and_never_deletes`, `a_partial_answers_on_node_entry_is_never_added_to_receipts`, `the_capability_is_derived_from_the_configuration_not_from_a_bucket_being_named`, `the_journal_address_is_pinned_at_establish_and_a_changed_policy_does_not_redirect_the_read` (the test changes the configuration between the harvest and the read), `the_journal_key_includes_the_incarnation_and_the_harvest_credential_is_separate_create_only_prefix_scoped_and_can_neither_read_list_nor_delete`, `preflight_takes_the_channel_configuration_as_an_input`, `reconciliation_applies_to_every_row_that_may_have_armed_a_reaper_and_a_copy_proves_teardown_began`, `the_incarnation_root_contains_the_checkout_and_the_outputs_allocation_and_a_link_out_is_refused`, `the_harvest_put_is_create_if_absent_and_already_exists_counts_as_acknowledged`, `a_lost_acknowledgement_converges_even_after_torn_down`, `the_actor_is_fixed_and_a_changed_generation_digest_would_be_the_general_error`, `the_export_call_carries_the_declared_actor_and_never_an_expected_claim_generation`, `the_seed_declares_the_actors_registry_and_lane_and_the_digest_travels_with_every_call`, `the_contract_allocation_is_disjoint_from_every_lane_root_so_no_lane_write_or_delete_reaches_the_credentials`, `declaration_geometry_is_judged_in_one_basis_from_incarnation_root` (exactly one slot and one outputs allocation; a non-absolute path; a slot or outputs path not strictly under the root; equal or nested allocation paths, with the contract under outputs, a state inside a cache and a state equal to the root as cases; an output path equal to the outputs prefix or merely sharing its leading characters; a control character; and a cache or contract elsewhere, disjoint from everything, that passes), `an_escaped_writer_holding_an_outputs_file_blocks_the_export`, `the_lane_handle_writes_its_declared_outputs_and_handoff_under_the_outputs_root_and_nowhere_outside_the_lane_roots`, `a_failed_arming_started_write_refuses_row_write_failed_and_never_calls_the_verb`, `the_first_copy_for_a_covers_is_the_copy_of_record_and_a_transient_read_failure_only_under_reports`, `the_receipts_reason_detail_is_the_entrys_own_detail`, `newer_unreadable_is_null_when_no_copy_exists`, `the_two_credentials_are_separate_files_delivered_at_write_contract_and_outside_the_hash_chain`, `an_expired_harvest_credential_fails_the_harvest_with_credential_expired_and_retries`, `store_init_refusal_fails_write_contract`, `a_local_cold_home_is_refused_at_preflight_and_either_the_capability_or_the_configuration_failing_refuses`, `journal_prefix_overlap_is_compared_by_path_segment_and_is_not_judged_for_a_local_home`, `declared_paths_obey_the_channels_lexical_rule`, `the_unknown_assignment_text_is_pinned_as_a_template_matched_with_the_assignment_id`, `an_exported_entry_with_a_wrong_hash_and_a_local_destination_gets_the_destination_code`, `no_copy_asks_only_where_teardown_was_known_or_due`, `a_row_with_arming_started_false_is_not_applicable_with_every_field_set_and_a_row_that_may_have_armed_is_read`, `arming_started_is_written_before_the_start_reaper_verb`, `the_ask_precedence_for_an_unread_reading`, `the_unread_bundle_rule_for_missing_and_unjudged`, `unread_lists_every_output_once_the_bundle_included_a_remaining_entry_wins_and_a_settled_rescue_is_omitted`, `a_spent_window_feeds_the_spent_counter_and_resets_the_refusal_counter`, `the_journal_prefix_is_validated_and_disjoint_from_the_object_prefix`, `the_stub_handoff_is_written_after_the_freeze_and_before_the_evidence_digest_under_the_outputs_allocation_and_never_dirties_the_checkout`, `a_failed_stub_write_closes_the_attempt_not_called`, `the_handoff_is_a_declared_large_evidence_output`, `a_clean_lane_that_wrote_its_own_handoff_still_proves_an_empty_rescue`, `declaration_invalid_refuses_duplicate_ids_or_paths_a_missing_or_second_bundle_a_forbidden_kind_a_path_outside_the_outputs_allocation_and_a_handoff_that_is_not_large_evidence`, `the_check_reads_the_destination_scheme_and_never_the_cold_storage_sentence`, `a_remote_declaration_refuses_a_coordination_text_output`, `the_journal_prefix_comes_from_configuration_at_establish_and_the_read_uses_the_recorded_pair`, `a_missing_name_or_a_differing_hash_is_a_partial_with_its_detail`, `answer_kinds_set_export_state_rescue_and_undeclared_as_the_table_says`, `receipts_only_grow_and_delete_never_rests_on_them`, `window_close_updates_the_ask_counters_once_per_window_and_resets_as_stated`, `the_refusal_counter_changes_reason_and_clock_bound_feeds_it`, `a_swept_or_refused_incarnation_opens_no_window_and_is_never_stranded`, `a_fire_between_stranded_windows_still_writes_the_row_and_sets_stranded_at_h`, `a_call_that_crosses_h_follows_the_answer_table`, `stranded_retries_follow_the_cadence_measured_from_the_persisted_window_start`, `partial_export_keeps_retrying_through_the_horizon_and_beyond_at_the_stranded_cadence`, `attempt_detail_is_bounded_to_the_policy_number_and_older_ids_derive_from_n`, `policy_validation_refuses_min_export_window_not_below_the_export_budget_counts_under_one_stranded_retry_below_poll_and_a_zero_harvest_budget_or_grace`, `declared_outputs_are_validated_and_an_absent_output_is_refused_output_missing`, `the_harvest_runs_after_the_window_and_after_delete_and_verify_and_before_step_6`, `a_failed_harvest_is_retried_every_fire_including_after_torn_down_and_never_gates_delete`, `a_harvest_covers_a_node_revision_and_an_older_copy_never_wins_even_after_a_clock_step_back`, `an_unknown_assignment_after_seeding_reads_as_node_error_and_differs_from_an_empty_listing_and_an_unreadable_copy`, `the_harvest_is_bounded_by_its_own_budget`, `reconciliation_reads_the_newest_harvest_at_gone_and_once_after_the_grace_and_is_then_final`, `all_is_one_operation_reading_exported_and_nothing_is_stitched_across_operations`, `an_accepted_empty_rescue_counts_as_held`, `best_operation_ties_go_to_the_later_in_journal_order`, `an_empty_listing_is_nothing_with_the_declared_outputs_missing_as_never_framed`, `identical_bytes_under_two_names_both_appear_in_objects`, `unread_keeps_the_nodes_last_report_labelled_node_reported_and_asks_once`, `a_backend_without_a_listing_an_off_node_destination_or_a_journal_harvest_is_refused_at_preflight`, `rescue_object_is_required_or_proven_empty`, `rescue_touches_no_branch`, `undeclared_bytes_stay_behind_and_the_receipt_says_so`, `stranded_outputs_are_not_deleted` |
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
- **Exported outputs (#3486 exported-output-channel).** The call, `export_status` and `export_operations`
  in section 8 are the channel's own shapes (minibeads `9b88d71`, agent-utils pin `cb7e531233`), which
  the fake builds and this design does not extend. Settled by the owner: an export id covers one
  attempt; the freshness window slides; the spent frame covers commit, owner record, expiry, `rescue`,
  slot root (our incarnation root) and the assignment's declarations, and the shared fingerprint adds the assignment, the actor's registry, lane and
  generation digest and the expected claim generation, never `t0`, `at` or the deadline; a sent `--at` must sit
  within 300 s of the CLI's clock or the CLI raises `at-outside-clock-bound` before the store is
  touched, and a supplied `at` becomes the time of every event the export writes; the door checks
  `captured_at <= at <= t0 + budgets` for the proof of an empty rescue only; one request may be resent
  under a new id; the channel hashes each object it lands and computes no digest over a capture; the
  listing returns every framed operation, one locked snapshot; the door runs node-local; keys are
  `assignment_id` and an opaque `owner_record`. Our requirements of the channel, each a capability
  preflight refuses without: the listing, an off-node object destination, and a separate create-only harvest credential scoped to the
  incarnation's journal prefix. The channel has no real Manifold client yet, so no real backend can satisfy the off-node requirement today: that, not the design, is what stands between slice 1 and a real backend. Settled by the owner on this note's questions: the
  structured destination scheme says where bytes are (`tree:` and `cold:` and `local-only:` are on
  the node, `manifold:` is not), the raw journal put under a reserved, configured prefix is within a
  write-only credential's scope (which is why the harvest has a create-only credential of its own and the export's, which reads, stays out of it;
  whether such a credential can be scoped to a prefix at the destination is `Capabilities.journal_harvest`, a question to the destination's owner),
  and a pinned `expires_at` matches the spent fingerprint exactly. Still open
  with the owner: the exact `init` and `create` arguments that seed the node-local store, the coordinator lane the reaper acts as and where its generation digest comes from;
  whether a SIGKILLed `mb` mid-journal-write leaves every frame whole or absent; where a remote lane's coordination text goes, since the channel keeps it in the
  tree; the durable home of the store beyond the harvest (today a checkout that will not outlive a
  node); and the ledger shape.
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
expiry kind, cap or readiness latency; it does not know whether node exec and file verbs, the two node
credentials, a contract boundary, a lane cgroup or a persistent scheduler are open to us; its budgets, 24 h
lane lease, 60 s poll, 15 min sweep, 60 minute minimum and 6 h doubt window are proposals without
measurement; the owner record's exact keys, the outputs call and the census row wait on their owners; and
it does not cover containment beyond the lane cgroup, materialized checkouts (vendored trees, mirrors),
multi-repository lanes or a cap enforced across registries. Under an accident-only contract boundary, I8
holds for cooperative lanes only. Three limits follow from the channel and from one id per export attempt, and a fourth gates everything real: the channel has no Manifold client yet, so every real backend is refused at preflight until one lands. The door and its store are
node-local and the journal has no durable home beyond the harvest, so after a node is lost the coordinator reads
the newest harvested copy: it is exact for what that copy frames and blind to anything after it, and a node
lost before its first acknowledged harvest leaves only what the node last reported, labelled node-reported. The
300 s clock bound is the node against itself, met only by a clock step or a stall between two reads. And `n`
is bounded by the 60 s poll, the cadence rules and the horizon only while the lease ends: a node that lives on
after `G` with nothing ending it keeps opening a window every `stranded_retry`, so `n` grows by about 24 a day.
The row stays bounded by keeping D attempts' detail, but the listing grows with `n`, and the design leaves its
pagination to the owner's CLI; the first slice's fake lists everything. Both credentials expire at `G` plus the doubt budget where no ceiling is reported, so a node that
outlives them can neither export nor harvest: every window is a `channel-error` and every harvest `credential-expired`, the asks say so, and
nothing is deleted. The numbers (eight for D, three, six,
sixty seconds, one hour, five minutes) are proposals without measurement.

## 17. Non-goals

No pilot, no provisioning, no credential probing, no new release verb, no change to local `start`, and no
attempt to make `stop` release a machine.
