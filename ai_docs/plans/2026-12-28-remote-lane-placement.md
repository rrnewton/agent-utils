# remote-lane-placement: a cloud lane carries the local disk contract (slot, lease, census, teardown)

Status: design, revision 3, after a cold review and two sibling answers. The
first build is a fake backend, compiled only into tests, with no provisioning, no
credential, no dispatch and no network. Issue: #3484 remote-lane-placement
(number reserved, not yet filed). This note stays on its branch and does not land
in `ai_docs/plans/` ahead of the issue that cites it; the interfaces it shares
with the admission, outputs and census designs (#3485, #3486, #3487) are
proposals awaiting those owners and say so where they appear.

Scope, stated once: this is the **disk half** of the local `--slot` contract: a
bounded, declared, leased, counted, torn-down working area. A local `--slot` is
also a boxed launch with containment and a judged working directory. Containment
is not in this design; section 4 binds the lane's working directory to the slot
and nothing more. The harness support matrix changes in the slice that adds the
flag.

## 1. What is wrong today

`agentctl start --harness agentcloud` creates a cloud session in one command and
gives that lane none of the disk contract a local lane has. All of it is in code:

1. `--slot` is refused for the cloud harness (`rs/agentctl/src/subagents.rs`,
   "--slot does not apply to harness agentcloud"). No slot, build directory,
   declared writable set, lease or teardown exists for the lane.
2. `agentcloudctl create` creates a session and provisions in one call, and the
   brief rides that same call as `--prompt` (`start_cloud`,
   `rs/agentctl/src/subagents/cloud.rs`); a leading `/goal` is refused there and
   goes through `send`, and its orientation follows as its own send. Creation
   returns at session existence while provisioning continues server-side, so a
   session ID is not proof of a machine or a checkout.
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
- **I2, the brief is the last write.** The session is created with no prompt, and
  the brief is delivered only after every contract step has succeeded, so a lane
  never works in a slot nobody bounded.
- **I3, no contract, no lane.** A lane whose contract cannot be established
  refuses, naming the step and what was left behind. What a failed attempt cannot
  release (the reservation) is recorded, not hidden.
- **I4, no slot bytes without a clock.** The node timer and the lease exist
  before any slot does. This is the claim, and no more: the platform's own
  provisioning, the pinned build and the small contract files exist before the
  clock, and the row counts and bounds them (section 9).
- **I5, one clock.** The lease runs to the earlier of ours and the platform's
  guaranteed time, minus a harvest margin. Renewal is allowed only when the
  platform covers it and teardown has not begun.
- **I6, teardown is one decision.** The lane is quiesced; its outputs, including a
  rescue of unpushed work, leave through the outputs channel; then agentctl deletes
  the slot and cache and verifies the bytes went; the row stays until the machine is
  confirmed gone.
- **I7, stop is not release.** `stop` reports a typed outcome and never claims the
  reservation was released.
- **I8, the node owns its clock.** After a successful start the coordinator may be
  asleep, disconnected or dead, and expiry still quiesces, exports and frees,
  provided a node-side credential exists (section 5). Without one the lane is not
  placed.
- **I9, one lane, one lease, one row, per incarnation.** Every record carries an
  incarnation id; a reused lane name or node inherits nothing (section 9).
- **I10, the fake is the contract.** A real backend may add verbs. It may not weaken
  a refusal the fake proves.
- **I11, count before you ask.** A row naming the establish operation exists before
  the backend reserve call.

## 3. The adapter surface

A new module `rs/agentctl/src/placement/` (`mod`, `lease`, `census`, `reaper`,
`outputs`, `fake`, `tests`). In the first slice the whole module is `#[cfg(test)]`:
nothing in it is reachable from a shipped binary, so "the fake is the contract"
cannot be selected by accident. It spawns nothing and opens no connection.

### Verbs

The columns separate what the `agentcloudctl` CLI is known to have from what agentctl
calls today. They are not the same thing.

| Adapter verb | What it must do | In the CLI | agentctl calls today | Gap |
|---|---|---|---|---|
| `reserve` | provision a node from an envspec; report the reservation id and its expiry with a kind | `create --provision --envspec` (a session and a node in one call) | yes | returns at session existence; expiry is not reported to agentctl |
| `inspect` | the reservation line and session state | `inspect --session` | printed as a hint in `status` and `stop`, never parsed | needs a lookup by reservation id that survives the session |
| `list` | sessions and attached nodes | `list` | yes | a lagged projection, not proof |
| `ready` | prove a machine: id, boot id, clock, free bytes, checkout facts | none known | no | needs node-level reads |
| `exec` / `copy` | run and read or write files on the node | documented node exec and file verbs | no | whether they work for a provisioned node under an agent identity is the owner's question |
| `halt`, `archive` | stop the session | `halt`, `archive` | yes | session only; the node lives on |
| `deliver` | send the brief | `send-message` (attributed, from inside another session) and the ordinary journaled send with `--idempotency-key` | the journaled send | exists, with a stable key |
| `release` / `extend` | give the machine back / lengthen it | none | no | absent by platform design; the trait has no such verb |

### Types and trait

```rust
pub enum Step {
    Egress, Intent, Reserve, Ready, PinBuild, Probe, WriteContract, StartReaper,
    CreateSlot, Bind, DeliverBrief,                 // establish, in order
    Quiesce, Export, Delete, Verify, ConfirmGone,   // teardown, in order
}

pub struct Capabilities {
    pub fence: Fence,                 // Cgroup | ProcessGroup | None: how a lane is stopped on the node
    pub contract_boundary: Boundary,  // OtherUid | ReadOnlyBind | AccidentOnly
    pub reaper_survives_reboot: bool,
    pub can_release: bool,            // false for every real backend we know of
    pub can_extend: bool,             // false likewise
    pub expiry: ExpiryKind,           // Guaranteed | NotLaterThan | Unreported
    pub max_platform_lease: Duration,
}

pub trait Backend {
    fn capabilities(&self) -> Capabilities;
    fn reserve(&mut self, req: &ReserveRequest) -> Result<Reservation, Refusal>; // promptless session + node
    fn find_by_title(&mut self, incarnation: &Incarnation) -> Result<Vec<Reservation>, Unreadable>;
    fn ready(&mut self, r: &Reservation) -> Result<Node, Refusal>;
    fn pin_build(&mut self, n: &Node, pin: &BuildPin) -> Result<(), Refusal>;
    fn probe(&mut self, n: &Node, plan: &EgressPlan) -> Result<(), Refusal>;
    fn write_contract(&mut self, n: &Node, c: &Contract) -> Result<(), Refusal>;
    fn start_reaper(&mut self, n: &Node, c: &Contract) -> Result<Armed, Refusal>;
    fn create_slot(&mut self, n: &Node, d: &Declaration) -> Result<NodeSlot, Refusal>;
    fn bind(&mut self, n: &Node, s: &NodeSlot) -> Result<Bound, Refusal>;
    fn deliver(&mut self, r: &Reservation, key: &IdempotencyKey, brief: &str) -> Result<(), Refusal>;
    fn quiesce(&mut self, n: &Node, b: &Bound) -> Result<Fenced, Refusal>;
    fn export(&mut self, n: &Node, req: &ExportRequest, ch: &mut dyn OutputsChannel) -> ExportAnswer;
    fn delete(&mut self, n: &Node) -> Result<DeleteProof, Refusal>;
    fn halt(&mut self, r: &Reservation) -> Result<(), Refusal>;       // after export, never before
    fn observe(&mut self, r: &Reservation) -> Result<Observation, Unreadable>; // works when the node is gone
}
```

Refusals use the admission design's own names for admission-type conditions, not
remote synonyms: `reservation-budget-exceeded` (pool and class, arithmetic with every
encumbrance class, largest admissible request, holders) and its pause-by-doubt
refusal, which names the evidence that is missing instead of reporting a budget
problem nobody proved. Only conditions with no local analogue carry new names:
`IdentityDenied`, `OverCap`, `PlatformExpiryUnreported`, `PlatformExpiryNotGuaranteed`,
`LeaseTooShort`, `NotReady`, `BuildMismatch`, `PublicRepoNoEgress`, `EgressPlanWrong`,
`NoFence`, `NoNodeCredential`, `ReaperAbsent`, `NotBound`, `RowWriteFailed`,
`NodeWriteFailed`, `DeliveryFailed` and the `outputs-stranded` outcome.
`Refusal { step, reason, detail }` always carries the step, so a user reads
"refused at create_slot: reservation-budget-exceeded, pool cache needs 40 GiB, node
can back 31 GiB; left behind: contract files (kept for the timer); reservation held
until 09:00 ET". `reason` is a closed enum; tests match it, not text.

### Declaration

```text
Declaration { incarnation, owner, purpose, git_identity, allocations: [Allocation] }
Allocation  { category: slot | state | cache | outputs | eden | contract,
              pool_id, requested_bytes, adopted: bool,
              enforcement: Quota | Image | ObserveOnly{reason, expires},
              backing: { class judged at admission, image identity } }
```

Enforcement and backing belong to each allocation: one lane can hold a quota'd slot
beside an observe-only cache, and a quota on a sparse image is still ledger-only
backing. Categories may share one pool, so nothing may sum them as if each were a
filesystem. A lane is recorded with what the node can enforce, allocation by
allocation; where it cannot, the allocation says `ObserveOnly` with a reason and an
expiry and claims nothing beyond that. What bounds an observe-only allocation is the
census, which charges the larger of what was declared and what was observed
(`referenced`), flags the overrun, and raises one ask when the observe-only exception
expires before the lease does. Expiry of an exception is an ask, never an action.

What counts as backed, per kind: **Quota**, a read-back of the subvolume identity and
a limit equal to the sidecar on a pool the ledger judges bounded; **Image**, a
read-back of an image that is allocated rather than sparse; **ObserveOnly**, never.
Measured free bytes at `ready` are a necessary floor check and never backing on a
shared filesystem, so an unproven pool yields a ledger-only reservation or a
pause-by-doubt refusal, never a claim of backing.

## 4. The lifecycle: session, checkout, working directory, quiesce

**The session is created with no prompt.** `create --provision` is the reserve call
and carries no `--prompt`; the session sits idle while the contract is established.
Its title carries the incarnation id, which is how an ambiguous create is found
again (section 6). The working directory is bound at creation: `--workspace` is the
slot root named in the declaration, so the harness starts in the directory that will
be the slot. The brief, the orientation, a leading `/goal` and a slash brief all
travel by the ordinary journaled send after the contract stands, exactly as a `/goal`
already does today, each under its own stable idempotency key
(`placement:<incarnation>:brief`, `:orientation`), so a retry after an ambiguous send
is safe, not forbidden.

**The checkout is adopted, not materialized, in slice 1.** The envspec provides the
checkout, and its location, repository and base come from the policy's envspec table.
At `ready` the node reports the checkout's root, remote, base commit and whether it
is clean; the adapter refuses (`EgressPlanWrong`) if any differs from the plan. The
adopted checkout becomes the `slot` allocation with `adopted: true`: its bytes exist
before the clock, the row counts them from `ready` at their measured size, and
teardown deletes them like any slot (they are worth nothing after export). The git
identity from the declaration is applied to the checkout at `CreateSlot`. A repo with
no envspec checkout needs a materialize step (a vendored tree or a mirror fetch);
that is not designed here (section 10).

**The lane is quiesced before export.** `Quiesce` fences the lane's processes on the
node: freeze or stop the process group or cgroup recorded at `Bind`, then verify that
no process holds an open file under the slot root. The capability is process
containment on the node, not a platform call, because the node timer runs when the
coordinator is dead and holds no platform identity. A backend whose `fence` is `None`
is refused at establish (`NoFence`) rather than allowed to export a moving tree.
Order matters: a session `halt` is a platform call, and the platform may release a
halted session's node on its own schedule, so **`halt` never precedes export**. Under
placement `stop` runs quiesce, export, delete and verify first and halts last.

**What `stop` and expiry both do** is the same teardown from a different start time
(section 7): expiry starts it at `effective`, an early `stop` starts it now.

## 5. The node side

I8 is the design's strongest promise, so what runs on the node is stated, not implied.

**The code.** `placement::reaper` is a pure state machine over a node store: it reads
the node's own files, the node clock and a narrow credential, and returns the next
files and the actions it took. The pinned agentctl build installs it as the hidden
subcommand `agentctl placement-reaper --incarnation ID --root DIR`, and `StartReaper`
arms a node-local scheduler entry that runs it (a user timer, or a supervised loop
outside the lane's process tree, chosen by capability; one that survives reboot, or
`reaper_survives_reboot: false` is recorded and a new boot id triggers re-arm). Slice 1
builds the state machine for real and tests it against a fake node store that is
rebuilt from files before every tick.

**The state.** A node directory `placement/<incarnation>/` holds the contract:
`declaration.json`, `lease.json`, `manifest.json` (the paths creation intends, written
before the first directory exists), `row.json` (the node's section of the census row),
`inbox/` (renewal and early-stop requests), `receipts/` and the credential. Section 9
splits ownership by section: the node alone writes `lease`, the allocation readings,
`export`, `teardown`, `observation` and the reaper state, each with a monotonic
`node_revision`; the coordinator alone writes `platform`, `reservation`, `owner`,
`purpose`, `plans`, `policy` and `delivered_at`. Single writer per section means no
field-level conflict exists to settle. A renewal or early stop is a request file in
`inbox/` that the node applies and acknowledges by bumping `lease.revision`.

**The credential.** The timer must call the outputs channel, so it needs an identity
that channel accepts. This design asks the owner for a narrow, per-incarnation
outputs credential: write-only export into that incarnation's destination, scoped to
its quota, expiring at the guaranteed time, delivered at `WriteContract` into a file
readable only by the reaper. It asks for no general exec credential on the node,
because that would be a credential the lane could go looking for. Without one a real
backend refuses (`NoNodeCredential`), and the lane is not placed.

**The boundary.** A lane that can rewrite its lease or disable its timer has no clock.
The contract directory therefore sits outside the lane's writable set: owned by
another uid, or in a read-only bind (`Boundary::OtherUid`, `ReadOnlyBind`). Where the
node offers neither (`AccidentOnly`), the contract is recorded `ObserveOnly` with
that reason, as the master plan already says of cgroup-only lanes: an accident
boundary, not a barrier. The reaper then keeps a hash chain of its own files, and the
coordinator's next observation compares it; a break is `contract-tamper`, one ask,
never a silent repair. The fake models the boundary: its lane handle can write only
under the slot root, and a test shows a write to the contract refused, or flagged.

**What the pin installs.** `pin_build` installs or verifies the pinned agentctl build
(version and commit id named in the declaration), which carries the reaper. Those
bytes exist before the clock; they are the `contract` allocation, measured and bounded
by policy.

## 6. The sequence and its refusals

`establish()` runs the steps in order and stops at the first refusal. The declaration,
lease and timer precede the slot because a coordinator that dies between "create slot"
and "start reaper" would leave slot bytes with no clock.

| Step | What proves it | Refusal reasons | Unwind if a later step fails |
|---|---|---|---|
| Egress | the egress plan (section 10), pure, before anything is reserved | `PublicRepoNoEgress` | nothing |
| Intent | the intent row with the establish operation id is durable before the backend is called | `RowWriteFailed` (nothing reserved) | tombstone the row |
| Reserve | a promptless session, a Reservation id, and an expiry with its kind; the row moves from intent to reserved | `IdentityDenied`, `OverCap`, `PlatformExpiryUnreported`, `PlatformExpiryNotGuaranteed`, `LeaseTooShort` (definitive: tombstone); an ambiguous outcome leaves the row standing as `reservation: unknown` | none possible: the reservation stays held |
| Ready | a Node with id, boot id, clock offset, free bytes and checkout facts | `NotReady` (a session id is not a machine), pause-by-doubt | same |
| PinBuild | the node reports the pinned build id | `BuildMismatch` (expected and actual) | same |
| Probe | the plan's promise holds on the node: the adopted checkout is clean at its base | `EgressPlanWrong` | same; the plan is marked suspect for that repo |
| WriteContract | declaration, lease, manifest, node row and credential exist and read back, incarnation matching | `NodeWriteFailed`, `NoNodeCredential` | mark the node row `refused`, delete the files |
| StartReaper | the timer is armed, its next fire is before the lease end, and it reads the contract | `ReaperAbsent` | disarm, then delete the contract (below) |
| CreateSlot | node admission against the node's pool; the manifest precedes the first directory | `reservation-budget-exceeded`, pause-by-doubt | mark `refused`, delete by manifest, verify |
| Bind | the harness's working directory is the slot root; the fence handle is recorded | `NotBound`, `NoFence` | same |
| DeliverBrief | only after all of the above, by journaled send under a stable key | `DeliveryFailed` (retry with the same key; ambiguity is resolved, not resent blind) | the lane stays; the lease runs |

**Unwind order.** When `CreateSlot` or `Bind` fails after the timer is armed: first write
`phase: refused` to the node row, so a timer that fires sees it and exits without
exporting a slot that never existed; then delete by manifest and verify; then disarm the
timer; contract files go last. Every step is idempotent. A crash inside this window
leaves the half-made slot until the timer's next fire, which after a `refused` marker is
a short sweep, and before the marker is `effective`; the design states that trade
instead of implying the unwind happened.

**The backend may not honour our operation id.** The establish operation id makes our
own retries idempotent, but nothing known about `create` says it accepts an idempotency
key, so a retried create after an ambiguous outcome could provision a second machine.
The adapter never retries a create blind. It keeps today's rule (the record is written
before `create`; exit 0 with no session ID means a session may exist), records
`reservation: unknown`, runs `find_by_title` for the incarnation id, adopts a match, and
otherwise raises one ask. That lookup is unverified against the real tool.

## 7. Lease arithmetic and the timeline

`O` is our lease expiry. The platform reports an expiry of one of two kinds. `G` is a
**guaranteed-until** time and is the only platform time the timeline relies on. `C` is
a **not-later-than** ceiling: the machine is gone by `C` and may vanish earlier. A
backend that reports neither is refused (`PlatformExpiryUnreported`); one that reports
only a ceiling is refused too (`PlatformExpiryNotGuaranteed`) unless the owner's policy
allows it with an explicit haircut, in which case `G = C - haircut` and early loss is
expected rather than exceptional.

```text
H          = min(O, G)                       the horizon
M          = quiesce + export + delete + verify + skew      the harvest margin
E          = H - M                           effective: teardown starts here
```

Budgets are policy proposals, unmeasured: quiesce 5 min, export 20 min, delete 10 min,
verify 5 min, skew 5 min, so `M` = 45 min. One timeline, stated once, in offsets from
a teardown start `T0` (`E` for expiry, `now` for an early stop):

| Phase | Window | Deadline carried to |
|---|---|---|
| warn | `T0 - 30 min`, only for expiry | `EXPIRING` written to the declared handoff path |
| quiesce | `T0` to `T0 + 5` | the fence is verified |
| export | `T0 + 5` to `T0 + 25` | the hook's deadline is `T0 + 25` |
| delete | `T0 + 25` to `T0 + 35`, only on `Exported` | |
| verify | `T0 + 35` to `T0 + 40` | |
| skew | `T0 + 40` to `T0 + 45` | spare; ends at `H` |

Worked example: ours 24 h, platform guarantee 24 h granted at 09:00, so `H` is 09:00 next
day and `E` is 08:15. Warn 07:45; quiesce 08:15 to 08:20; export to 08:40; delete to 08:50;
verify to 08:55; skew to 09:00. Early stop at 14:00 runs the same table from 14:00.

| Number | Source |
|---|---|
| `G`, `C` | reported by the backend at `reserve` with their kind; never assumed |
| `O` | a **new** lane-lease policy value, default 24 h from start. It is not the wrkslots ladder, which tears down three days past a heartbeat expiry after warn, alarm and stop rungs; remote lanes are for work that outgrew local disk and are bounded per day, and renewal needs evidence of work |
| budgets | proposals in the policy table below; a real backend measures them before they are trusted |
| `skew` | `max(5 min, 2 x abs(node clock - coordinator clock))`, re-measured at every observation, not only at `ready` |
| minimum useful lane time, 60 min | proposal: admission refuses a lease whose `E - now` is under it (`LeaseTooShort`, naming `O`, `G`, `C`, `M`) |

**The policy.** The placement numbers (lane lease, budgets, minimum useful time, doubt
budget, envspec table with checkout roots and repo classes, observation limits, the
unguaranteed haircut) are a `placement` table in the one machine-readable pool file the
admission design proposes, read at establish and recorded in the row by path and digest.
Until that file exists, the fake reads a `PlacementPolicy` struct with the same fields,
and the row records the digest of its canonical serialization.

**Renewal.** `O` to `O'` is accepted only if `O' <= G`, the node has not begun
teardown (`now < E`), and `E' - now >= minimum useful time`. It reaches an armed timer as
a request in `inbox/`; the node applies it, bumps `lease.revision` and re-arms; the
acknowledgement is the coordinator reading back that revision and the timer's next fire.
Until then the old lease governs, and the node never relies on a lease it has not
durably received. Renewal evidence is evidence of work (transcript progress, a running
gate ticket, CPU movement), never a heartbeat nobody sends; can't-tell renews nothing.
Nothing extends `G`.

**Clock domains.** The lease file holds instants in the node's clock, and the timer reads
only the node clock. `G` is translated into node time with the offset measured at the
latest observation. A forward clock step on the node runs phases early (the safe
direction); a backward step delays them by at most the step, which `skew` must cover. The
fake has two clocks, coordinator and node, each steppable and drifting on demand.

Time in code comes from an injected clock. No test sleeps or reads wall time.

## 8. Teardown, outputs, and "confirmed gone"

1. **Quiesce** (section 4), then verify nothing holds a file under the slot root.
2. **Export.** One synchronous export-then-verify call to the exported-outputs channel.
   This interface is a **proposal awaiting its owner**:

   ```text
   export_and_verify(ExportRequest {
       operation_id,      // stable per incarnation: there is one export per incarnation
       lane, owner,       // owner identity that survives the machine
       slot_root, commit, // the commit the lane produced, read after quiesce
       rescue: Required,  // unpushed commits and uncommitted changes of the checkout
       deadline,          // T0 + 25 min
   }) -> ExportAnswer
   enum ExportAnswer {
       Exported { objects: [{ name, sha256, destination, expiry }], left_behind: [..] },
       Refused  { objects: [{ name, reason }] },
       Partial  { exported: [..], remaining: [{ name, reason }] },
       Lost,      // the node vanished before the export could finish
   }
   ```

   The channel collects declared outputs only. The checkout's rescue is a declared
   output the export cannot skip: local teardown rescues unpushed work to a dated ref
   or bundle before deleting anything, and a remote lane gets no weaker contract. The
   rescue travels as a bundle into the channel (private cold storage), never as a ref
   pushed to a public remote. An export without it is `Refused` (`rescue-missing`).
   Other undeclared bytes stay behind, named with sizes in `left_behind`, and die with
   the slot. A crash mid-export leaves an incomplete receipt, and the retry reuses
   `operation_id`, so no object lands twice. Because teardown happens once per
   incarnation, the id needs no lease revision, and a renewal cannot straddle a retry:
   renewals are refused once teardown has begun.
3. **Delete,** only on `Exported`: the lane roots (slot, state, cache, outputs, eden)
   with bytes before and after. The contract directory is exempt until the final verify
   and census reading; it is its own `contract` allocation and is charged to the node pool
   its policy names.
4. **Verify.** Bytes under the lane roots are zero; anything left names its path and
   holder. A verify that cannot prove zero is `deleted-unverified`, never verified.
5. **Halt**, by the coordinator, after export. **Confirm gone**, a separate later check.

`Refused` and `Partial` keep the slot and the row standing, and the adapter retries the
hook and escalates. If the answer is still not `Exported` when the delete window opens,
the adapter does not delete: the machine ends at `C` whether or not we delete, so deleting
early buys nothing and destroys the only copy of whatever was not exported. The row's
export state becomes `stranded`, bytes keep counting until `confirm_gone`, and the named
objects are the loss report. This matches the admission design's rule that expiry is not
deletion. `Lost` is an export outcome too: the node disappeared first.

### Confirmed gone, and doubt

`reservation.state = gone` needs a successful `observe` whose answer is a positive
"not found" or "expired" for this reservation, **at any time**. A platform that answers
"expired" before `C` ends the row's occupancy then; the design does not hold a cap slot
because a clock says the machine should still exist. An `observe` that errors, times out
or is ambiguous is `unknown`, never gone. Before `C` an unknown costs nothing, since the
bytes are counted anyway. From `C`, the first unknown starts a doubt clock; after
`doubt_budget` (proposal: 6 h) the row becomes one ask: owner, machine, the last good
observation, what is still counted and the commands to re-observe or to close the row by
hand with a named reason. It is re-raised daily and never auto-closes.

### `stop` outcomes

`stop` returns a typed outcome, and the text is rendered from it:

```text
DeletedVerified      stopped: disk deleted and verified (7.9 GiB); reservation held until <C> (it cannot be released early)
ExportIncomplete     stopped: export refused/partial (3 objects remain: ...); the slot is kept; the node timer retries until <T>; nothing was deleted
HaltedDiskPending    stopped: session halted; disk NOT verified deleted (cache: 1.2 GiB held by pid 4242); the node timer retries
NodeUnreachable      stopped: node unreachable; session halted/not halted; the node timer acts at <E>; census row kept
StateUnknown         stopped: reservation state unknown; census row kept
```

The test asserts the typed outcome and that the renderer never *claims* a release
(`release_claimed` is always false and no rendered line says the reservation "is", "was"
or "has been" released); the clause "cannot be released early" is permitted.

## 9. The census row, and incarnation

The coordinator's record of a placed lane mirrors node facts and adds observations. It is
not the ledger (the node's own sidecars stay authoritative for node admission) and not the
census (which derives its rows from this record). Three objects stay apart in it: the
placement lifecycle, one allocation entry per node sidecar, and the observations that say
how each number was judged. Its schema is a **proposal awaiting the census and ledger
owners**; it already reflects the census owner's review.

One file per incarnation at `.agentctl/placement/census/<incarnation>.json`: a flat
directory of its own with no lane name in the path, since a lane name there only invites
reuse confusion. Exact keys, strict types and fail-closed loading, as the sidecar has
them; the only place an unknown key may live is an opaque `extensions` object.

```text
{ schema: "agentctl-remote-lane-row/v1", rule_version,
  incarnation, establish_op_id,
  owner: { kind, registry, agent, slot, run_id },     // the admission design's exact-key record
  purpose: "#3484 remote-lane-placement",
  backend,
  platform: { reservation_id, session_id, machine_id,
              expiry: { guaranteed_until, not_later_than } },
  machine:  { boot_id, reboots, clock_offset },        // observations about the machine

  // four axes, so no single enum erases history
  placement:   { phase: intent | reserved | ready | armed | slotted | live | quiescing
                        | exporting | deleting | verifying | torn-down | refused,
                 delivered_at, bound, late_ready },
  reservation: { state: held | gone | unknown, last_inspect, doubt_since },
  export:      { state: none | exported | refused | partial | stranded | lost, operation_id,
                 receipts: [{ ref, sha256 }],
                 left_behind: [{ path, bytes }], remaining: [{ path, bytes, reason }] },
  teardown:    { disk: not-started | pending-delete | deleted-unverified | deleted-verified, proof },

  lease:    { ours, guaranteed_until, effective, revision,
              margin: { quiesce, export, delete, verify, skew }, renewal_rule },
  contract: { boundary, hash_chain, reaper: { armed, next_fire, last_fire } },
  policy:   { path, digest },
  plans:    { egress: EgressPlan, build_pin, base_commit, dirty },

  allocations: [{
      reservation_id, pool_id, kind, category, path,        // pool_id is the node-local pool
      identity: { device, fs_uuid, inode, mount_id, subvolume_id },  // where they exist
      state: reserved | live | pending-delete,              // as the node sidecar has it
      face_bytes, ceiling_bytes, limit_bytes,               // Bytes | Gap
      allocated, referenced, exclusive,                     // Bytes | Gap
      adopted, enforcement, backing: { class, image },
      attribution: provable | inferred | unattributed }],

  observation: { node_revision, node_reported_at, observed_at, age_limit },
  recorded_at, tombstoned_at, extensions: {} }
```

**Two occupancies, not one.** The row yields two derived figures and never a stored
total. *Disk occupancy* is the sum of counted bytes over allocations, under the named
`rule_version`: per allocation `max(face, referenced, limit)`, the admission design's rule
(a sidecar counts at face as a floor, more when its qgroup references or allows more).
Exclusive is kept, labelled the predicted return of a deletion, and is never charged:
charging it would re-sell shared and reflinked bytes. *Reservation occupancy* is one cap
slot per held platform reservation, from the moment it exists until it is `gone`,
whatever the disk reads. Each consumer judges one: the **platform cap** (`OverCap`)
judges reservation occupancy; **node-local pool admission** judges disk occupancy on its
own pool; **local pools judge neither**, since node bytes were never local bytes. The
census reports both. Reservation occupancy is why a reservation stays counted after a
verified delete, and why an `exclusive` of zero at reserve or after delete never means
free.

- **A gap is not zero.** Every measured figure is `Bytes(n)` or `Gap(reason)`: unreachable
  node, no qgroup, unreadable tree, `observe` error, unreadable holders (counted the way
  the cleaner counts them), or a reading older than `age_limit` (stale). An unreachable node
  keeps counting at `max(face, last known)` with the gap showing; this covers `ObserveOnly`,
  where `limit` is null and the pool is never backed.
- **Live** keeps the admission design's meaning: the subvolume is present, its id matches
  and its limit equals the sidecar's. `delivered_at` records the brief separately, because a
  slot can be live on disk while no lane ever started.
- **Axes coexist.** A reservation is `held` from the moment it exists, so `held` plus
  `deleted-verified` plus an unknown observation is an ordinary row; `stranded` and `lost`
  sit beside `held`; `unknown` describes an observation, never the disk. The old linear
  states have homes: late-ready is `placement.late_ready` on a `refused` row; a lane that
  was unwound and verified is `refused` with `deleted-verified`; `stranded` reaching
  `confirm_gone` is a tombstone with its loss report.
- **Intent first.** The row is written, carrying the establish operation id, before the
  backend reserve call. A definitive refusal tombstones it; an ambiguous outcome leaves it
  standing with `reservation.state = unknown`. The census counts active rows.
- **Gone is a tombstone.** The row gets `tombstoned_at` and the census stops counting it. It
  moves to `census/tombstones/`, a directory of its own, and is kept for the census owner's
  retention. A tombstone whose `remaining` is non-empty is never pruned without an explicit
  acknowledgement, because the loss report outlives the machine.
- **Attribution** keeps antlir's meanings and gains evidence. Provable needs the declaration
  and manifest read back with the target identity matching; inferred is a likely owner;
  unattributed names a path and a pool only. Undeclared bytes found on a node get their own
  row, keyed by machine, boot and path, and are never filed inside a lane's incarnation. The
  reaper deletes only what its manifest proves. `left_behind` is different: bytes under a slot
  the lane owns that its outputs did not declare; they die with the slot and are listed with
  sizes.
- **Identity.** `owner` is the exact-key record the admission and outputs designs are
  agreeing; `purpose` lets a refusal name holders in words. The establish operation id doubles
  as the bundle id across pools; the export operation id is separate. Platform reservation and
  session ids are recorded outright.
- **Observations are ordered by revision, not by clock.** `node_revision` is monotonic on the
  node, and an observation is accepted only with a revision greater than the stored one, so a
  skewed clock or a replayed report cannot win. Timestamps are advisory.
- **Who refreshes.** The coordinator-side census pass pulls `observe` each cycle; the node
  never pushes, since it holds no coordinator credential. A reading older than `age_limit`
  (two passes) is a stale gap, not current. Section 5 gives the node-owned and coordinator-owned
  sections.
- **Provenance.** The row records how its numbers were judged: the margin budgets, skew,
  renewal rule, lease revision, policy path and digest, the egress plan, build pin and base
  commit. A changed policy does not silently re-read an old lease.
- **Receipts** hold references and digests into the outputs channel, never bodies;
  `left_behind` and `remaining` name bytes beside path and reason.

**Incarnation and machine identity.** The incarnation id is generated at `establish` and
written to the reservation, declaration, lease, manifest, node files and the row. The reaper
refuses a lease whose incarnation differs from its declaration's. A machine is identified by
reservation id plus machine id, which survive a reboot; the boot id is an observation. A
reboot counts in `machine.reboots`, triggers a check that the reaper is armed and the contract
unchanged, and inherits nothing new; only a machine id reused under a different reservation
id is a different machine that inherits nothing. A row's `deleted-verified` is true of its
incarnation only. A reservation is single-use and bound to one incarnation.

**Limits.** The platform cap is the platform's to enforce: two registries on two hosts each
see only their own rows, so our reservation count is advisory and the backend's `OverCap`
refusal is the backstop. The adapter does not coordinate a cap across registries.

## 10. Egress

Cut to what can be stated honestly. The judgement is a pure function of the repo class and
the backend, made before reserve. In slice 1 there is exactly one acceptable plan: an
internal checkout provided by the envspec and listed in the policy's envspec table, adopted
(section 4) and then **probed on the node**: the checkout is present, clean and at the planned
base. That probe, not the policy entry, is the proof, and it runs at `Probe`, before the brief.
Anything else is refused by name (`PublicRepoNoEgress`) before a machine is reserved. A
vendored tree copied in, an internal mirror, a builder, multi-repository lanes and the size of a
copy channel are open questions for a later slice and are not designed here. If the node cannot
produce what the plan promised, the refusal is `EgressPlanWrong`: a decision error, not a retry;
the lane unwinds, and the plan is marked suspect for that repo, recorded in the row and read at
the next Egress step.

## 11. Identity stays the owner's

The design needs no credential, and no lane should go looking for one or probe whether one
works. What the owner would have to open, in two parts. **For the coordinator-side identity**
(a named service or loop identity, not a personal credential borrowed by a lane): list
environments and envspecs, start an environment agent, reserve, exec and copy, status, and
halt, on the envspecs and nodes the owner holds, with a cap sized for lanes. **For the node**: a
narrow per-incarnation outputs credential, not a general exec credential (section 5).

The design also needs three **reads** that the verbs alone do not give: (1) the platform expiry
reported with its kind, guaranteed or not-later-than; (2) a reservation lookup by reservation
id that survives the session, and a statement of what "not found" means after a halt or an
archive; (3) node-level reads at `ready` (free bytes, boot id, clock, checkout facts). In
`agentcloudctl` terms the gap is the node exec and file verbs of section 3 and the lookup in
(2). Whether the platform grants this, or the owner provisions under their own identity (which
works but does not give parity), is the owner's decision. If the existing cloud path refuses our
identity, that refusal text is the receipt for the ask.

## 12. Failure walk

For each case: what counts the bytes, who may retry, what a human sees.

| Case | Counted by | Who may retry | A human sees |
|---|---|---|---|
| Crash after the backend reserved, before the row recorded it | the intent row written first, with the establish operation id | recovery inspects by incarnation title, not the lane | `reservation: unknown`, then adopted or one ask |
| Reserve outcome ambiguous (timeout) | the intent row, standing | nobody retries blind (section 6) | `reservation: unknown`; one ask if no match is found |
| Expiry not reported, or only a ceiling | nothing reserved | owner policy only | "refused at reserve: PlatformExpiryUnreported / NotGuaranteed" |
| Provisioning never becomes ready | the row from intent, allocations at face | only a new start | "refused at ready: machine not ready; reservation held until C" |
| Machine ready after the coordinator gave up | same row; a census pass sets `late_ready` | nobody reuses it | row note, never briefed |
| Reboot of a living node | the row; `machine.reboots` | the reaper re-arms itself or the census pass notes it | observation count; one ask if the reaper stays disarmed |
| Half-created slot (crash in `CreateSlot`) | the row plus the node manifest | the node timer deletes by manifest | "refused at create_slot ... left behind: paths"; `deleted-unverified` if verify cannot prove zero |
| Reaper will not start | the row; no slot exists | new start | "refused at start_reaper; contract deleted" |
| Build pin mismatch | the row (held) | new start | "refused at pin_build: expected X, node runs Y" |
| Egress plan wrong on the node | the row (held) | not the same plan | "refused at probe: egress plan for REPO was wrong: <evidence>" |
| Brief delivery ambiguous | the row; lane live | the same idempotency key | `delivered_at` empty and one line saying so |
| Lease expires mid-turn | node timer, then the row | nobody: the design working | warn 30 min before; quiesce, export, delete; `status` shows lease and phase |
| Renewal during an armed timer | node row `lease.revision` | only before teardown | acknowledged when the revision reads back |
| Lease expires, coordinator disconnected | node row authoritative; coordinator row keeps the last known | the node timer acts alone; a census pass reads the node row back by revision | row age shown by `observation.node_reported_at` |
| Clock step or skew between node and coordinator | skew term in the margin | none | `machine.clock_offset` in the row |
| Lane tampers with its lease or timer | contract boundary | `OtherUid` refuses; `AccidentOnly` flags | `contract-tamper` ask, never a silent repair |
| `halt` succeeds, node lives on | the row stays live | `stop` retries teardown through exec; the timer deletes anyway | `HaltedDiskPending` |
| Export refused or partial | the slot stays | the hook retries under the same operation id | `ExportIncomplete`; at the delete window the row goes `stranded` |
| Delete unverified, a holder remains | the row stays `deleted-unverified` | the next reaper fire | the path and holder named |
| Observation fails at teardown | the row; `unknown` | the census pass each cycle | doubt clock, then one ask after `doubt_budget` |
| Platform answers "expired" early | the row | none | `gone` at that observation; `export: lost` if export had not finished |
| Cap exceeded at start | none (nothing reserved) | after another lane ends | "refused at reserve: OverCap" |

## 13. The fake backend, and the proof plan

A fake node is a directory tree under a test root with its **own clock, separate from the
coordinator's**, a fake free-space figure, programmable faults and crash points, and a lane
handle that can write only under the slot root. It implements `Backend` completely. The node
reaper under test is the real `placement::reaper` state machine, run against a node store that
is **rebuilt from the node's files before every tick**, so a test proves the state was
serialized, shares no in-memory type with the coordinator, and holds only the narrow credential.
Dropping every coordinator object first is part of the expiry test, not a substitute for the
rebuild. The fake makes no network call, spawns nothing, and is compiled only under
`#[cfg(test)]`.

**Crash points are inside steps.** Each backend verb exposes sub-points (before its effect,
after its effect and before its acknowledgement, mid-way through a multi-part effect) and the
harness injects a crash at each, for every verb. This is what exercises reserve ambiguity, a
half-created slot, a mid-export crash and a mid-delete crash, which crashing only between steps
skips.

**Red first, by mutation.** Every refusal is guarded by one named `Check`. A test build can
disable exactly one check, and a meta-test iterates over all of them: with check `c` disabled,
the scenario for `c` must no longer end in its refusal. That shows each test can fail for the
reason it names, without needing an adapter that returns `Ok` where the types will not allow
one. A refusal with no mutation that turns its test red is not proven.

| Group | Tests (each named for what it proves) |
|---|---|
| Establish refusals | `refuses_when_identity_denied` (no active row; the intent row is tombstoned), `refuses_over_cap`, `refuses_unreported_expiry`, `refuses_ceiling_only_expiry`, `refuses_short_lease`, `refuses_when_never_ready`, `refuses_build_mismatch`, `refuses_wrong_egress_plan_at_probe`, `refuses_without_fence`, `refuses_without_node_credential`, `refuses_when_reaper_absent_before_any_slot`, `refuses_unbacked_reservation_with_arithmetic`, `refuses_unexplained_observe_only`, `refuses_unbound_working_directory` |
| Ordering | `brief_is_the_last_write` (on success the log orders `deliver` last; on every failure `deliver` is absent), `session_is_created_with_no_prompt`, `no_slot_bytes_before_the_timer`, `contract_bytes_before_the_clock_are_counted` |
| Crash inside steps | `crash_inside_each_verb_leaves_no_uncounted_bytes` (actual bytes never exceed counted, and counted falls after delete instead of staying at face), `crash_during_reserve_leaves_intent_row_counted`, `crash_mid_slot_creation_deletes_by_manifest`, `crash_mid_export_retries_idempotently`, `crash_in_unwind_window_is_swept` |
| Node alone | `expiry_with_no_coordinator_alive` (node rebuilt from files, separate clock), `early_stop_runs_the_same_timeline`, `renewal_rearms_the_timer_and_is_acknowledged`, `renewal_after_teardown_is_refused`, `clock_step_and_skew_stay_inside_the_margin`, `early_disappearance_is_gone_and_export_lost`, `reboot_keeps_identity_and_rearms` |
| Boundary | `lane_cannot_write_the_contract_under_other_uid`, `accident_boundary_flags_tamper_and_asks` |
| Lease | `lease_arithmetic_properties` (`effective <= min(O,G) - M`; phases fit inside `H`), `timeline_matches_the_worked_example` |
| Outputs | `export_three_answers_plus_lost`, `rescue_object_is_required`, `undeclared_bytes_stay_behind`, `stranded_outputs_are_not_deleted` |
| Teardown | `quiesce_fences_a_writing_lane_before_export`, `halt_never_precedes_export`, `stop_outcomes_are_typed_and_never_claim_release`, `delete_unverified_names_the_holder` |
| Gone and doubt | `confirm_gone_needs_positive_evidence_at_any_time`, `observation_error_is_unknown`, `doubt_becomes_one_ask`, `gone_is_a_tombstone`, `tombstone_with_remaining_is_not_pruned` |
| Census | `reflinked_fake_charges_the_larger_figure`, `a_gap_never_reads_as_zero`, `stale_reading_is_a_gap`, `axes_coexist`, `two_occupancies_are_separate`, `sparse_quota_pool_is_ledger_only`, `unattributed_tree_gets_its_own_row`, `stale_node_revision_is_refused`, `census_row_loads_fail_closed`, `incarnation_isolation`, `reaper_refuses_foreign_incarnation` |

The fake cannot prove kernel quota enforcement, the platform's real behaviour under our identity,
readiness timing on a real node, whether node exec and file verbs work for a provisioned node, or
that the real `placement-reaper` survives on a real scheduler. The design says so. Acceptance on
a real backend belongs to the owner's identity opening and is not claimed here.

Acceptance for the first slice: one fake lane reserves a promptless session, becomes ready,
adopts its checkout, gets a contract and an armed timer, then a slot, is bound, and receives its
brief last. The clock passes `effective` with no coordinator object alive; the node timer
quiesces the lane, exports (including the rescue), deletes only on `Exported`, and verifies zero
bytes under the lane roots. The row reads `held`, `deleted-verified`, `exported`, and becomes a
tombstone when an observation positively reports the reservation gone. A second lane started the
same way needs no new procedure.

## 14. Coupling to the sibling designs

None of #3484 to #3487 is filed. Every interface below is a **proposal awaiting its owner**.

- **Admission (#3485 backed-production-admission).** Reserve, commit, release and expire follow
  its sidecar lifecycle: the reservation is written before the allocation may exist, a retry with
  the same operation id returns the existing one, and expiry is not deletion. The node's own
  sidecars stay authoritative for node admission; the coordinator's row mirrors them and adds
  observations, and the census derives its rows from it. Remote is an attribute of the
  reservation, not a pool. Bytes spend on a concrete node-local pool: each node filesystem or
  image that sells reservations gets its own `pool_id` and ledger (backed only if bounded and
  provable, otherwise ledger-only), and every reservation carries `pool_id` and `incarnation_id`.
  Local admission excludes these rows. An aggregate cap on remote lanes, if the owner wants one,
  is a ledger-only pool with its own sidecars. Node-local slot admission refuses by the
  admission design's names and fields, with placement, node and incarnation as extra fields; this
  design uses a new name only for a genuinely new condition.
- **Exported outputs (#3486 exported-output-channel).** The call in section 8, including the
  required rescue object, `Lost`, and one operation id per incarnation. The quota it charges and
  the surviving owner identity belong to the ledger owner record.
- **Census (#3487 antlir-output-routing and the census it builds on).** The row in section 9,
  reshaped by that owner's review. It keeps antlir's provable, inferred and unattributed
  meanings and its allocated, referenced and exclusive numbers.

## 15. Slices and versions

1. **Fake-backend slice**, after the cold re-read: the `placement` module under
   `#[cfg(test)]`: lease arithmetic and timeline, the census row and counting rule, the
   `reaper` state machine, the outputs channel trait with a fake, the fake backend, and the
   tests above. No CLI flag, no record field, no change to `start`. It changes no shipped
   behaviour, so it carries `No-Version-Bump: agentctl test-only module`.
2. `--placement`, a `placement` field in the agent record, `--slot` accepted for placed cloud
   lanes, `status` fields and the `stop` outcomes; a minor bump, with the harness support matrix
   updated in the same commit. The existing refusal stays for unplaced cloud lanes.
3. A real backend, after the owner opens the identity and the three reads.

Landing: the note lands in `ai_docs/plans/` in the commit that files #3484, not before.

## 16. Limits, stated plainly

This design settles the contract and the fake that enforces it. It does not know the platform's
real expiry kind, cap or readiness latency; it does not know whether node exec and file verbs,
a node credential, or a contract boundary are open to us; its 5, 20, 10, 5 and 5 minute budgets,
24 h lane lease, 60 minute minimum and 6 h doubt window are proposals without measurement; the
owner record's exact keys, the outputs call and the census row wait on their owners; and it does
not cover containment, materialized checkouts (vendored trees, mirrors), multi-repository lanes
or a cap enforced across registries.

## 17. Non-goals

No pilot, no provisioning, no credential probing, no new release verb, no change to local
`start`, and no attempt to make `stop` release a machine.
