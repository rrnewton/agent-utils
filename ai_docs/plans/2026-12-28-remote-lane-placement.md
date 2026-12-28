# remote-lane-placement: a cloud lane carries the same slot, lease, census and teardown contract as a local one

Status: design for cold review. Nothing here is built. The first build, if
granted, is a fake backend only: no provisioning, no credentials, no dispatch,
no network. Issue: #3484 remote-lane-placement (number reserved, not yet filed).

## 1. What is wrong today

`agentctl start --harness agentcloud` creates a cloud session in one command
and gives that lane none of the disk contract a local lane has:

1. `--slot` is refused for the cloud harness (`rs/agentctl/src/subagents.rs`,
   "--slot does not apply to harness agentcloud"). A cloud lane has no slot, no
   build directory, no declared writable set, no lease and no teardown.
2. Creation returns once the session exists while provisioning continues on the
   server (`start_cloud` in `rs/agentctl/src/subagents/cloud.rs`). A session ID
   is not proof of a machine, let alone of a checkout.
3. `stop` halts and archives the session but does not release the node
   reservation; its help and its own output say the platform releases it on its
   own schedule (`cli.rs`, `cloud.rs`). No platform verb extends or releases a
   machine, so nothing agentctl does makes the reservation end early.

The owner asked for parity: a remote lane as easy to start as a local one and
as transient in its disk. While remote lanes escape slots, leases, census and
teardown, disk pressure on a local host cannot shed work to fresh machines.

## 2. Invariants

- **I1, one command.** Placement is a start option (profile or flag). Name,
  brief, effort, `send`, `read`, `status` and `stop` do not change. The
  coordinator never learns the provisioning tool, picks nodes, or writes disk
  manners into a brief.
- **I2, the prompt is the last write.** The brief is delivered only after every
  contract step has succeeded, so a lane never works in a slot nobody bounded.
- **I3, no contract, no lane.** A lane whose contract cannot be established
  refuses, naming the step and what was left behind. What a failed attempt
  cannot release (the reservation) is recorded, not hidden.
- **I4, no bytes without a clock.** The node-local timer and the lease exist
  before any slot does (section 4 reorders the plan's sequence for this).
- **I5, one clock.** The lease runs to the earlier of ours and the platform's,
  minus a harvest margin. Renewal is allowed only when the platform covers it.
- **I6, teardown is one decision.** Outputs leave first through the outputs
  channel; then agentctl deletes the slot and cache and verifies the bytes went;
  the census row stays until the machine is confirmed gone.
- **I7, stop is not release.** `stop` reports disk deleted and the reservation
  held until a named time, or "unknown". No code path prints "released".
- **I8, the node owns its clock.** After a successful start the coordinator may
  be asleep, disconnected or dead and expiry still exports and frees.
- **I9, one lane, one lease, one row, per incarnation.** Every record carries an
  incarnation id, so a reused lane name or node cannot inherit another lane's
  disk or its clean bill (section 7).
- **I10, the fake is the contract.** A real backend may add verbs. It may not
  weaken a refusal the fake proves.
- **I11, count before you ask.** A row naming the establish operation exists
  before the backend reserve call, so there is no window in which bytes exist
  that nobody counts.

## 3. The adapter surface

New module `rs/agentctl/src/placement/` (mod, `fake`, `lease`, `census`,
`tests`). It spawns nothing and opens no connection; a real backend is a later
implementation of the same trait.

### Verbs, and what `agentcloudctl` has today

| Adapter verb | What it must do | In `agentcloudctl` and used by agentctl today | Gap |
|---|---|---|---|
| `reserve` | provision a node from an envspec, return reservation id and platform expiry | `create --provision --envspec` creates a session and provisions in one call | it returns at session existence and reports no platform expiry |
| `ready` | prove a machine with measured free bytes and a boot id | `list` shows a session's attached nodes and running flag | no node-level readiness, no free bytes, no boot id |
| `exec` / `copy` | run and read/write files on the node (declaration, lease, timer, slot, export, delete, verify) | none used. The CLI is documented to offer node exec and file write/read verbs; agentctl calls none of them | unverified whether they work for a provisioned node under an agent identity |
| `inspect` | node and reservation state, for `confirm_gone` and the census | `list` (sessions) | no reservation or node lookup that survives the session |
| `halt` | stop the session | `halt`, `archive` | session only; the node lives on |
| `deliver` | send the brief | `send-message`, or `--prompt` at create | exists |
| `confirm_gone` | positive evidence the machine no longer exists | none | needs `inspect` to answer "not found" or "expired" |
| `release` / `extend` | give the machine back / lengthen it | none, anywhere | absent by platform design; the trait has no such verb |

So the code path agentctl has today covers `deliver` and `halt`. Everything on
the node (declaration, lease, timer, slot, export, delete, verify) needs an
exec/copy channel that agentctl does not use yet, and whether one is open to our
identity is the owner's question, not a lane's to probe (section 9).

### Types and trait

```rust
pub enum Step {
    Egress, Intent, Reserve, Ready, PinBuild, WriteDeclaration,
    WriteLease, StartReaper, CreateSlot, DeliverBrief,   // establish, in order
    Export, Delete, Verify, ConfirmGone,             // teardown, in order
}

pub struct Capabilities {
    pub quota: Enforcement,        // Quota | Image | ObserveOnly
    pub can_release: bool,         // false for every real backend we know of
    pub can_extend: bool,          // false likewise
    pub egress: Egress,            // None | Internal | Public
    pub max_platform_lease: Duration,
}

pub trait Backend {
    fn capabilities(&self) -> Capabilities;
    fn reserve(&mut self, req: &ReserveRequest) -> Result<Reservation, Refusal>;
    fn ready(&mut self, r: &Reservation) -> Result<Node, Refusal>;
    fn pin_build(&mut self, n: &Node, pin: &BuildPin) -> Result<(), Refusal>;
    fn write_declaration(&mut self, n: &Node, d: &Declaration) -> Result<(), Refusal>;
    fn write_lease(&mut self, n: &Node, l: &Lease) -> Result<(), Refusal>;
    fn start_reaper(&mut self, n: &Node, l: &Lease) -> Result<(), Refusal>;
    fn create_slot(&mut self, n: &Node, d: &Declaration) -> Result<NodeSlot, Refusal>;
    fn deliver(&mut self, n: &Node, brief: &str) -> Result<(), Refusal>;
    fn slot_root(&self, n: &Node) -> NodeRoot;
    fn delete(&mut self, n: &Node) -> Result<DeleteProof, Refusal>;
    fn inspect(&mut self, r: &Reservation) -> Result<Observation, Unreadable>;
    fn census(&mut self, n: &Node) -> Result<Vec<PoolReading>, Unreadable>;
}
```

Admission-type refusals at `ready` and `create_slot` are the admission design's,
not remote synonyms: `reservation-budget-exceeded` (pool and class, arithmetic with
every encumbrance class, largest admissible request, holders) and its pause-by-doubt
refusal, which names the evidence that is missing instead of reporting a budget
problem nobody proved. Only conditions with no local analogue (`IdentityDenied`,
`LeaseTooShort`, `NotReady`, `BuildMismatch`, `ReaperAbsent`, `PublicRepoNoEgress`,
`RowWriteFailed` and the outputs-stranded outcome) carry new names.

`Refusal { step, reason, detail }` always carries the step, so the user reads
"refused at create_slot: unbacked reservation, pool cache needs 40 GiB, node can
back 31 GiB; left behind: declaration and lease files (deleted), reservation
held until 09:00 ET". `reason` is a closed enum; tests match it, not text.

### Declaration

```text
Declaration { incarnation, owner, purpose, allocations: [Allocation] }
Allocation  { category: slot | state | cache | outputs | eden,
              pool_id, requested_bytes,
              enforcement: Quota | Image | ObserveOnly{reason, expires},
              backing: { class judged at admission, image identity } }
```

Enforcement and backing belong to each allocation: one lane can hold a quota'd
slot beside an observe-only cache, and a quota on a sparse image is still
ledger-only backing. Categories may share one pool, so nothing may sum them as
if each were a filesystem. `ObserveOnly` without a recorded reason and expiry is
refused. A lane is never recorded with a writable set the node cannot enforce.

## 4. The sequence, and one deliberate reordering

The brief and the master plan list: reserve, wait ready, pin build, create the
slot, write declaration and lease, start the reaper, then brief. **This design
moves the declaration, lease and reaper before the slot.** Walking the crash
cases shows why: a coordinator that dies between "create slot" and "start
reaper" leaves a slot with bytes and no clock, which is exactly what I4 forbids.
With the clock first, a crash at any point leaves either nothing on the node or a
node whose own timer will clean it. The cost is a reaper that must treat "no
slot yet" as normal. The cold reviewer should judge this reordering.

`establish()` runs the steps in order and stops at the first refusal.

| Step | What proves it | Refusal reasons | Unwind if a later step fails |
|---|---|---|---|
| Egress | the egress plan (section 8), decided before anything is reserved | `PublicRepoNoEgress` | nothing |
| Intent | the intent row, carrying the establish operation id, is durable on disk before the backend is called | `RowWriteFailed` (nothing reserved, so nothing to count) | tombstone the row |
| Reserve | a Reservation with a platform id and expiry; the row moves from intent to reserved | `IdentityDenied`, `LeaseTooShort`, `OverCap` (definitive: the row is tombstoned); an ambiguous outcome (timeout, disconnect after the call left) leaves the row standing as `reservation: unknown` | none possible: the reservation stays held until the platform expiry |
| Ready | a Node with id, boot id, clock offset and measured free bytes | `NotReady` (a session id is not a machine), `pause-by-doubt` | same |
| PinBuild | the node reports the pinned build id | `BuildMismatch` (names expected and actual) | same |
| WriteDeclaration, WriteLease | files exist on the node and read back, incarnation matches | `NodeWriteFailed` | delete the files, verify |
| StartReaper | the node timer exists and its next fire is before the lease end | `ReaperAbsent` | delete the files, verify |
| CreateSlot | node admission: summed declaration against backed bytes; a creation manifest is written before the first directory | `reservation-budget-exceeded` (names the pool arithmetic), `pause-by-doubt` | delete by manifest, verify |
| DeliverBrief | only after all of the above | `DeliveryFailed` (ambiguous: record, never resend blind) | lane stays; lease runs |

An unwind never claims what it cannot do: past Reserve the reservation stays
held, and both the row and the refusal text say so.

**The backend may not honour our operation id.** The establish operation id makes
our own retries idempotent (the row and the node files carry it), but nothing
known about the cloud create verb says it accepts an idempotency key, so a
retried create after an ambiguous outcome could provision a second machine. The
adapter therefore never retries a create blind. It records `reservation:
unknown`, looks for the incarnation id in the session title (a start can already
set the title template, so the title can carry it), adopts a match, and
otherwise raises one ask. That lookup is unverified against the real tool.

## 5. Lease arithmetic, and where each number comes from

Let `O` be our lease expiry, `P` the platform expiry, `M` the harvest margin and
`now` the injected clock.

```text
M          = salvage_budget + delete_budget + verify_budget + skew
effective  = min(O, P) - M
```

| Number | Source |
|---|---|
| `P` | reported by the backend at `reserve`; the platform grants the longest lease it allows, so `P` is whatever it said, never assumed |
| `O` | lane lease policy, default 72 h from start (the existing worker-lane ladder tears down at three days), in the one machine-readable policy file |
| `salvage_budget` 20 min, `delete_budget` 10 min, `verify_budget` 5 min | proposals, adjustable in that file; a real backend must measure them before they are trusted |
| `skew` | `max(5 min, 2 x abs(node clock - coordinator clock))`, the offset measured at `ready` |
| `min useful lane time` 60 min | proposal; admission refuses a lease whose `effective - now` is under it |

Defaults give `M` = 40 min. Phases on the node timer:

- `warn` at `effective - 30 min` (writes `EXPIRING` into the declared handoff path);
- `salvage` at `effective`: export outputs; the hook's deadline is
  `effective + salvage_budget`; the lane is told to stop by a `STOP` marker;
- `delete` at `effective + salvage_budget`, and only on `Exported` (section 6);
- `verify` done by `min(O, P)`; `confirm_gone` runs from `P` onward.

Worked example: ours 72 h, platform 24 h granted at 09:00: `effective` = next day
08:20, warn 07:50, salvage 08:20, delete 08:40, verify by 08:50, platform expiry
09:00, and the census row stays until `confirm_gone` says yes.

Renewal (`O` to `O'`) is allowed only if `O' <= P`; otherwise
`RenewalBeyondPlatform`, naming both. Renewal evidence is evidence of work, as in
the admission design (transcript progress, a running gate ticket, CPU movement),
never a heartbeat nobody sends; can't-tell renews nothing. Nothing extends `P`.

Time comes from an injected `Clock`. No test sleeps or reads wall time.

## 6. Teardown, outputs, and "confirmed gone"

1. **Export.** One synchronous export-then-verify call to the exported-outputs
   channel, which that design owns:

   ```text
   export_and_verify(ExportRequest {
       operation_id,        // stable per incarnation and lease; a retry reuses it
       lane, owner,         // owner identity that survives the machine
       slot_root, commit,
       deadline,            // effective + salvage_budget
   }) -> ExportAnswer
   enum ExportAnswer {
       Exported { objects: [{ name, sha256, destination, expiry }], left_behind: [..] },
       Refused  { objects: [{ name, reason }] },
       Partial  { exported: [..], remaining: [{ name, reason }] },
   }
   ```

   The channel collects only declared outputs; undeclared bytes stay behind,
   named in `left_behind`, and die with the slot. A crash mid-export leaves an
   incomplete receipt and the retry reuses `operation_id`, so no object lands
   twice. The adapter matches the three shapes and never interprets prose.
2. **Delete,** only on `Exported`: slot, cache and state on the node, with bytes
   before and after.
3. **Verify.** Bytes under the lane's roots are zero; anything left names its
   path and holder. A verify that cannot prove zero is `deleted-unverified`,
   never `deleted-verified`.
4. **Confirm gone**, a separate later check.

`Refused` and `Partial` keep the slot and the row standing: deleting half a
harvest is how evidence disappears. The adapter retries the hook and escalates.

The tail needs a rule because a machine cannot be kept past `P`. If the answer is
still not `Exported` when the delete window opens, the adapter does not delete.
The machine ends at `P` whether or not we delete, so deleting early buys nothing
and destroys the only copy of whatever was not exported. The row moves to
`outputs-stranded`, bytes keep counting until `confirm_gone`, and the named
objects are the loss report. This matches the admission design's rule that expiry
is not deletion: a lease that runs out becomes an ask, not a delete.

### What "confirmed gone" requires, and how long doubt may last

`confirm_gone == Yes` requires all of: `now >= P`; a successful `inspect` call;
and that call's positive answer of "not found" or "expired" for this reservation
and boot id. An `inspect` that errors, times out or returns something ambiguous
is `Unknown`, never `Yes`: silence does not close a row. Before `P`, `Unknown`
costs nothing, since the bytes are counted anyway. From `P`, the first `Unknown`
starts a doubt clock. After `doubt_budget` (proposal: 6 h, adjustable) the row
becomes one ask: owner, lane, machine and boot id, the last good observation, the
bytes still counted, and the exact commands to re-inspect or to close the row by
hand with a named reason. It is re-raised daily and never auto-closes.

### `stop` output, always one of

```text
stopped: disk deleted and verified (7.9 GiB); reservation held until 2026-12-29 09:00 ET (cannot be released early)
stopped: session halted; disk NOT verified deleted (cache: 1.2 GiB held by pid 4242); node timer deletes at 08:40 ET
stopped: reservation state unknown; census row kept
```

## 7. The census row, and incarnation

The coordinator's record of a placed lane is a mirror of node facts plus
observations. It is not the ledger (the node's own sidecars stay authoritative
for node admission) and not the census (which derives its rows from this
record). Three objects stay apart inside it: the placement lifecycle, one
allocation entry per node sidecar, and the observations that say how each number
was judged.

One file per incarnation at `.agentctl/placement/census/<incarnation>.json`: a
flat directory of its own, with no lane name in the path, since a lane name there
only invites reuse confusion. Exact keys, strict types and fail-closed loading, as
the sidecar has them. The only place an unknown key may live is an opaque
`extensions` object, because counting depends on every other key.

```text
{ schema: "agentctl-remote-lane-row/v1", rule_version,
  incarnation, establish_op_id,
  owner: { kind, registry, agent, slot, run_id },   // the admission design's exact-key record
  purpose: "#3484 remote-lane-placement",
  backend, platform: { reservation_id, session_id, machine_id, boot_id },

  // four axes, so no single enum erases history
  placement:   { phase: intent | reserved | ready | declared | live | salvaging
                        | torn-down | refused, delivered_at },
  reservation: { state: held | gone | unknown, held_until, last_inspect, doubt_since },
  export:      { state: none | exported | refused | partial | stranded, operation_id,
                 receipts: [{ ref, sha256 }],
                 left_behind: [{ path, bytes }], remaining: [{ path, bytes, reason }] },
  teardown:    { disk: not-started | pending-delete | deleted-unverified
                       | deleted-verified, proof },

  lease:  { ours, platform, effective, revision,
            margin: { salvage, delete, verify, skew }, renewal_rule },
  policy: { path, digest },
  plans:  { egress: EgressPlan, build_pin, base_commit, dirty },

  allocations: [{
      reservation_id, pool_id, kind, category, path,       // pool_id is the node-local pool
      identity: { device, fs_uuid, inode, mount_id, subvolume_id },  // where they exist
      state: reserved | live | pending-delete,             // as the node sidecar has it
      face_bytes, ceiling_bytes, limit_bytes,              // Bytes | Gap
      allocated, referenced, exclusive,                    // Bytes | Gap
      enforcement, backing: { class, image },
      attribution: provable | inferred | unattributed }],

  observation: { node_revision, node_reported_at, observed_at },
  recorded_at, tombstoned_at, extensions: {} }
```

Rules the row keeps:

- **What is counted.** There is no stored total. A reader derives counted bytes
  per allocation under the named `rule_version`: `max(face, referenced, limit)`,
  the admission design's rule (a sidecar counts at face value as a floor, more when
  its qgroup references or allows more). Exclusive is kept, labelled the predicted
  return of a deletion, and is never charged: charging it would re-sell shared and
  reflinked bytes, the failure admission exists to prevent. There is no
  `apparent_bytes`.
- **A gap is not zero.** Every measured figure is `Bytes(n)` or `Gap(reason)`:
  unreachable node, no qgroup, unreadable tree, inspect error, or unreadable
  holders (counted the way the cleaner counts them). An unreachable node keeps
  counting at `max(face, last known)` with the gap showing. This covers
  `ObserveOnly` too, where `limit` is null and the pool is never backed.
- **Live** keeps the admission design's meaning: the subvolume is present, its id
  matches, and its limit equals the sidecar's. `delivered_at` records the brief
  separately, because a slot can be live on disk while no lane ever started.
- **Axes coexist.** A reservation is `held` from the moment it exists, so `held`
  plus `deleted-verified` plus an unknown inspect is an ordinary row. `stranded` is
  an export outcome that sits beside `held`. `unknown` describes an inspect, never
  the disk.
- **Intent first.** The row is written, carrying the establish operation id,
  before the backend reserve call. A definitive refusal tombstones it; an
  ambiguous outcome leaves it standing with `reservation.state = unknown`. The
  census counts active rows only.
- **Gone is a tombstone.** `reservation.state = gone` needs the positive evidence
  of section 6. The row gets `tombstoned_at` and the census stops counting it, but
  the file stays: receipts and the loss report outlive the machine.
- **Attribution** keeps antlir's meanings and gains evidence. Provable needs the
  declaration and creation manifest read back with the target identity matching.
  Inferred is a likely owner. Unattributed names a path and a pool only. Undeclared
  bytes found on a node get their own row, keyed by machine, boot and path, and are
  never filed inside a lane's incarnation, which would attribute them by filing
  them. The reaper deletes only what its manifest proves, so inferred and
  unattributed trees are never cleaned. `left_behind` is a different thing: bytes
  under a slot the lane owns that its outputs did not declare. They die with the
  slot and are listed with sizes.
- **Identity.** `owner` is the exact-key record the admission and outputs designs
  are agreeing, and `purpose` lets a refusal name holders in words. The establish
  operation id doubles as the bundle id across pools; the export operation id is
  separate, stable per incarnation and lease, so the two cannot collide in recovery.
  The platform reservation and session ids are recorded outright, since a machine
  id is a substitute for neither.
- **Observations are ordered by revision, not by clock.** `node_revision` is
  monotonic on the node. An observation is accepted only with a revision greater
  than the stored one, so a skewed clock or a replayed report cannot win.
  Timestamps are advisory.
- **Provenance.** The row records how its numbers were judged: the lease margin
  budgets, skew, renewal rule and lease revision, and the policy file's path and
  digest, so a changed policy does not silently re-read an old lease. It also holds
  the egress plan, the build pin and the base commit.
- **Receipts** hold references and digests into the outputs channel, never bodies.
  `left_behind` and `remaining` name bytes beside path and reason, since a loss
  report without a size is not one.

**Incarnation.** The incarnation id is generated at `establish` and written to the
reservation, declaration, lease, creation manifest, node files and the row. The
node reaper refuses to act on a lease whose incarnation differs from its
declaration's. A node is identified by machine id plus boot id: a reused machine id
with a new boot id is a new machine and inherits nothing. A row's `deleted-verified`
is true of its incarnation only, so a reused lane name never borrows a clean bill.
A reservation is single-use: it is bound to one incarnation, and a second start
needs a fresh reservation.

The census derives its rows from this record. The adapter writes the schema the
census design accepts and never invents a second report.

## 8. Egress by repo, and what proves it before provisioning

The judgement lives in the adapter's first step, as a pure function of the repo
class (from the lane's checkout remote and base commit) and the backend's
declared egress. It runs before `reserve`, because reserving costs a cap slot
that cannot be given back.

- An internal monorepo checkout needs no public egress; the proof is the envspec
  name, which the policy file lists as an internal checkout.
- Public work cannot assume a public forge from an agent identity. It needs one
  of: a vendored tree copied in (proof: the archive's manifest digest recorded in
  the plan), an internal mirror (proof: the mirror URL in the policy allowlist),
  or a builder.
- Otherwise `PublicRepoNoEgress`, naming the repo and the three options.

The result is an `EgressPlan { class, method, evidence }` written into the row
and the record, so provenance (base commit, dirty state, harness version) travels
with the lane. If the node later cannot fetch what the plan said it could
(`EgressPlanWrong`), that is a decision error, not a retry: the lane unwinds and
the plan is marked suspect for that repo until its evidence changes.

## 9. Identity stays the owner's

The design needs no credential, and no lane should go looking for one or probe
whether one works. What the owner would have to open, exactly, for a named service
or loop identity (not a personal credential borrowed by a lane): list
environments, list envspecs, start an environment agent, reserve, exec, copy and
status, on the envspecs and nodes the owner holds, with a cap sized for lanes.
In `agentcloudctl` terms, the gap is the node-level exec and file verbs of
section 3. Whether the platform grants that, or the owner provisions under their
own identity (which works but does not give parity), is the owner's decision. If
the existing cloud path refuses our identity, that refusal text is the receipt for
the ask.

## 10. Failure walk

For each case: what counts the bytes, who may retry, what a human sees.

| Case | Bytes are counted by | Who may retry | A human sees |
|---|---|---|---|
| Crash after the backend reserved, before the row recorded it | the intent row written first, carrying the establish operation id | recovery, not the lane: it inspects for that incarnation | row `reservation: unknown`, then adopted or one ask |
| Reserve outcome ambiguous (timeout) | the intent row, standing | nobody retries blind (section 4) | `reservation: unknown`; one ask if no match is found |
| Provisioning never becomes ready | the row from intent, then the allocations as reserved (declared bytes at face) until `P` | only a new start (new incarnation); the cap may refuse it | "refused at ready: machine not ready after the ready budget; reservation held until P" |
| Machine ready after the coordinator gave up | same row; a census pass records `late-ready`; the machine holds nothing of ours | nobody reuses it: the reservation is single-use | row note `late-ready`, never briefed |
| Slot creation fails halfway | the row, plus the node's creation manifest | the node timer deletes by manifest; verify decides | "refused at create_slot ... left behind: <paths>"; `deleted-unverified` if verify cannot prove zero |
| Reaper will not start | the row; no slot exists yet | new start | "refused at start_reaper; declaration and lease deleted" |
| Lease expires mid-turn | node timer, then the row | nobody: this is the design working | warn 30 min before; at expiry the outputs are exported, the slot deleted; `status` shows lease and phase |
| Lease expires, coordinator disconnected | node-local row is authoritative; the coordinator row keeps the last known state | node timer acts alone; a census pass reads the node row back, later `node_reported_at` wins; unreachable node keeps counting at last known | row age `node_reported_at` in the census |
| `halt` succeeds, node lives on | the row stays `live`/`salvaging` | `stop` retries teardown through exec; the node timer deletes anyway | "stopped: session halted; disk NOT verified deleted; node timer deletes at HH:MM ET" |
| `inspect` refuses or times out at teardown | the row stays; `Unknown` | the census pass retries each cycle | doubt clock, then one ask after `doubt_budget` |
| Build pin does not match | the row (held) | new start | "refused at pin_build: expected X, node runs Y" |
| Egress refused after provisioning | the row (held) | not the same plan: it is marked suspect | "refused: egress plan for REPO was wrong: <evidence>" |

## 11. The fake backend, and the proof plan

A fake node is a directory tree under a test root, a fake clock, a fake free-space
figure and a list of programmed faults and crash points. It implements `Backend`
completely, including a node-local reaper that reads only the node's own files
(`FakeNode::tick(now)`), so "expires while the coordinator is disconnected" is
tested by dropping every coordinator object first. It makes no network call and
spawns nothing.

**Red first.** For each refusal below, the test is written and shown failing
against an adapter that returns `Ok` at that step; the implementing change records
each red run before the fix. A refusal never shown red is not proven.

| Test | Proves |
|---|---|
| `refuses_when_identity_denied` | Reserve refuses, nothing created, no active row (the intent row is tombstoned) |
| `refuses_short_platform_lease` | `LeaseTooShort` names `O`, `P`, `M` |
| `refuses_when_never_ready` | `NotReady`, row held until `P`, no brief |
| `refuses_unbacked_reservation_with_arithmetic` | pool sum against backed bytes; missing evidence is never zero |
| `refuses_unexplained_observe_only` | `ObserveOnlyUnexplained` |
| `refuses_public_repo_without_egress_before_reserve` | no reservation exists after the refusal |
| `refuses_build_mismatch` | names expected and actual |
| `refuses_when_reaper_absent_before_any_slot` | I4: no slot directory exists |
| `brief_is_the_last_write` | the call log orders `deliver` after every step, on success and on every failure |
| `crash_after_each_step_leaves_no_uncounted_bytes` | inject a crash after each of the steps; bytes on the node never exceed bytes counted; no step leaves a slot without a timer |
| `expiry_with_no_coordinator_alive` | drop all coordinator state; tick the node clock past `effective`; outputs exported, slot deleted, zero bytes |
| `lease_arithmetic_properties` | `effective <= min(O,P) - M` for generated inputs; renewal beyond `P` refused |
| `export_three_answers` | `Exported` deletes; `Refused` and `Partial` keep the slot and the row |
| `export_retry_is_idempotent` | a crash mid-export then retry with the same `operation_id` lands each object once |
| `stranded_outputs_are_not_deleted` | still `Partial` at the delete window: no delete, row `outputs-stranded`, loss named |
| `undeclared_bytes_stay_behind` | listed in `left_behind`, never copied |
| `confirm_gone_needs_positive_evidence` | inspect error or timeout is `Unknown`; only a successful not-found after `P` is `Yes` |
| `doubt_becomes_one_ask` | after `doubt_budget` one ask is raised, then daily; the row never auto-closes |
| `incarnation_isolation` | reusing a lane name and a node id with a new boot id inherits no row, no clean bill, no lease |
| `reaper_refuses_foreign_incarnation` | lease and declaration with different incarnations: no action |
| `stop_never_says_released` | every stop output string, with `can_release = false`, lacks "released" |
| `crash_during_reserve_leaves_intent_row_counted` | crash after the backend call, before the row update: the intent row still counts and recovery adopts or asks |
| `reflinked_fake_charges_the_larger_figure` | referenced exceeds exclusive; counted is `max(face, referenced, limit)` under the named rule version, and exclusive is reported as predicted return only |
| `a_gap_never_reads_as_zero` | unreachable node, no qgroup, unreadable tree or inspect error is a named gap; the row keeps counting at `max(face, last known)` |
| `axes_coexist` | reservation held, teardown deleted-verified and an unknown inspect, each on its own axis |
| `sparse_quota_pool_is_ledger_only` | a quota on a sparse image reports its backing class as ledger-only |
| `unattributed_tree_gets_its_own_row` | undeclared bytes on the node never join a lane's incarnation; the reaper deletes only what its manifest proves |
| `stale_node_revision_is_refused` | an observation with a later timestamp but an equal or lower node revision is refused |
| `gone_is_a_tombstone` | `gone` stops counting but keeps receipts and the loss report on disk |
| `census_row_loads_fail_closed` | an unknown top-level key is refused, since counting depends on the row; an opaque `extensions` object round-trips |

The fake cannot prove kernel quota enforcement, the platform's real behavior under
our identity, readiness timing on a real node, or that node exec and file verbs
work for a provisioned node. The design says so. Acceptance on a real backend
belongs to the owner's identity opening and is not claimed here.

Acceptance for the first slice (fake only): one fake lane reserves, becomes
ready, gets a declaration, lease and timer, then a slot, receives its brief last,
writes into its cache; the clock passes `effective` with no coordinator object
alive; the node timer calls the outputs hook, deletes only on `Exported`, verifies
zero bytes; the row ends `held-unreleased` and then `gone` at `P`. A second lane
started the same way needs no new procedure. The fake's outputs channel implements
the three answers and the retry rule, so the whole contract runs without a real
machine; coordination state (handoffs, packets) travels through it as declared
small text.

## 12. Coupling to the sibling designs

- **Admission (#3485 backed-production-admission).** Reserve, commit, release
  and expire follow its sidecar lifecycle: the reservation is written before the
  allocation may exist, a retry with the same operation id returns the existing
  one, and expiry is not deletion. The node's own sidecars stay authoritative for
  node admission; the coordinator's row mirrors them and adds observations, and
  the census derives its rows from it. Remote is an attribute of the reservation,
  not a pool. Bytes spend on a concrete node-local pool: each node filesystem or
  image that sells reservations gets its own `pool_id` and ledger (backed only if
  bounded and provable, otherwise ledger-only), and every reservation carries
  `pool_id` and `incarnation_id`. Local admission excludes these rows: node bytes
  were never local bytes, and a local pool that subtracted them would refuse work
  against disk that exists. The coordinator-side census reports remote disk
  without spending a local budget; an aggregate cap on remote lanes, if the owner
  wants one, is a ledger-only pool with its own sidecars. Node-local slot
  admission refuses by the admission design's own names and fields (pool and
  class, arithmetic with every encumbrance class, largest admissible request,
  holders), with placement, node and incarnation as extra fields. This design
  invents no remote synonyms and uses a new name only for a genuinely new
  condition, such as `outputs-stranded`.
- **Exported outputs (#3486 exported-output-channel).** The interface this design
  needs is the one call in section 6. The quota it charges and the surviving owner
  identity belong to the ledger owner record. The fake needs neither shape (an
  opaque owner string and a `QuotaExceeded` reason suffice); slice 2 needs both.
- **Census (#3487 antlir-output-routing and the census it builds on).** The row in
  section 7 was reshaped by the census owner's review (counting rule, gap shape,
  axes, allocations, attribution, intent row). It keeps antlir's provable,
  inferred and unattributed meanings and its allocated, referenced and exclusive
  numbers.

## 13. Slices and versions

1. **Fake backend slice** (only if granted after cold review): the `placement`
   module, fake backend, lease arithmetic, census row and the tests above. No CLI
   flag, no record field, no change to `start`.
2. `--placement`, a `placement` field in the agent record, `--slot` accepted for
   placed cloud lanes (judged on the node), `status` fields, `stop` wording. The
   existing refusal stays for unplaced cloud lanes. The harness support matrix
   changes in the same commit.
3. A real backend, after the owner opens the identity.

Slice 1 adds a module with no user-visible behavior; slice 2 is a minor bump of
agentctl.

## 14. Limits, stated plainly

This design settles the contract and the fake that enforces it. It does not know
the platform's real lease lengths, cap, or readiness latency; it does not know
whether node exec and file verbs are open to our identity; it proposes the 20, 10,
5 and 5 minute budgets and the 6 h doubt window without measurement; and
the owner record's exact keys follow the admission design's v2 sidecar and are
still being agreed with the outputs design.

## 15. Non-goals

No pilot, no provisioning, no credential probing, no new release verb, no change
to local `start`, and no attempt to make `stop` release a machine.
