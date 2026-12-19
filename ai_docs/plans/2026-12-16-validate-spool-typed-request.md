# The local spool and the typed validate request

Design for #3146 validate-spool-typed-request-design. Nothing here is built,
and this document doesn't authorise a live submission, a standing pool, or
any credit. It exists so the spool slice and the farmd request slice can be
staffed without re-arguing the boundary between them.

The evidence they feed already exists. #3142 gate-ledger-evidence-markers
gives content-preflight refusals an identity and every row a
`payload_started` marker, #3143 validate-evidence-handover gives validate a
structured plan and keeps its records, and #3145
validate-receipt-comparator binds a row, an evidence directory, and a journal
into an evidence-only receipt. What's missing is the request: nobody can
rebuild a gate's invocation after the fact, because the ledger carries no
argv, and farmd deliberately has no place to put one.

## Terms

- **Spool entry**: what gate.py writes on the lane's own host when it writes
  the ledger row. It holds the exact argv and never leaves that host.
- **Translator**: sampler-side code that turns a spool entry into a typed
  request, or refuses it by name. It's the only reader of argv.
- **Typed request**: `SubmitBody.validate`, an enumerated object farmd
  validates at submit, in the envelope, and again in the wrapper.
- **Unsupported**: a command the translator can't model exactly. It's a
  counted exclusion, never an approximation.
- **Pin set**: every dependency pin a tree asks for, hashed by content. It
  selects a tool snapshot.
- **Cohort**: the frozen set of rules a batch of pairs is judged under. The
  cohort, allowlist, and normalisation ids travel with the request.

## The boundary in one paragraph

Gate.py spools what it ran, the sampler translates or refuses, and farmd
accepts only enumerated fields. No string a lane typed reaches a shell, no
field accepts a path a wrapper would open, and the worker's profile argv
stays fixed in worker configuration, pointing at a farmd-owned runner that
reads the validated request and builds the invocation itself. The worker
then recomputes the structured plan from its own checkout and refuses to run
if it differs, because a selector that disagrees across hosts is precisely
what the shadow exists to detect.

## What gate.py spools

Spooling happens where the ledger row is written, including for
content-preflight refusals, and it's best-effort in the same sense the ledger
is: a spool failure prints a line and never changes the gate's verdict. A
wrapper lanes have to remember would only sample the lanes who remember.

One entry per run, under a per-user state root beside the ledger, mode 0700,
written atomically and named by run id:

```json
{
  "schema": "agent-utils-gate-spool/v1",
  "run_id": "…",
  "kind": "gate",
  "argv": ["python3", "scripts/validate.py", "--base", "origin/main", "--keep-going"],
  "gate_options": {"exclusive": false, "rerun": false, "priority": "normal"},
  "environment": {"modelled": {}, "present": [], "validate_env_keys": []},
  "identity": {"head_sha": "…", "tree_at_start": "…", "base_ref_sha": "…"},
  "evidence_dir": "…",
  "log_path": "…",
  "gate_date": "2026-12-16",
  "ledger_row": {}
}
```

The ledger row rides inline rather than by reference. The ledger is
append-only and shared, and a sampler that has to find its row again is a
sampler that can find the wrong one after a rotation. Identity repeats the
row's fields on purpose, since the translator shouldn't have to know which
row shapes carry what.

Three rules keep the spool honest:

- **Bounded, with the drops counted.** The spool keeps a stated number of
  entries and a stated byte total, and gate writers evict the oldest at the
  cap under the same lock they wrote with, because a spool only the sampler
  may delete from isn't bounded on a host where the sampler is down. Each
  eviction and each spool failure leaves a counter by stratum, kind and
  verdict together, in a counters file the lock also covers. The sampler
  deletes an entry only after it has translated, refused, or expired it. A
  counter write is itself best effort, since the disk that refused an entry
  may refuse the counter too, and the printed line is what remains then.
- **Argv stays home.** The entry holds paths and a priority reason, so it
  isn't something to upload as provenance. Only the typed request travels,
  and the receipt records the spool entry's hash rather than its contents.
- **No environment wholesale.** Gate.py records the modelled variables by
  value, other relevant names by presence, and validate.env keys beside a
  hash of their values. It doesn't copy the lane's environment into a file
  that then needs protecting forever.

### Where the plan comes from

Gate.py has to ask validate for evidence, because #3143's directory only
exists when a caller names one. The design is narrow: when the command is a
validate.py invocation gate.py recognises and it doesn't already name
`--evidence-dir`, gate.py appends one beside the run's log directory and
spools the effective argv, which is the argv that actually ran. A command
that already names an evidence directory keeps it, and the spool records
that path; the translator refuses the entry if the directory isn't readable
or doesn't match the row.

Gate.py creates that directory itself before appending the flag, so a full
or unwritable disk costs the plan rather than the gate, and the entry names
why evidence wasn't appended. A failure while writing evidence mid-run still
reaches the lane as validate's own exit, and the sampler counts it as
infrastructure rather than a verdict. Seeded and credited comparisons have
to use this same effective invocation, evidence directory included, or the
shadow would be measuring a command nobody ran locally.

A preflight refusal has no plan, because validate never ran, and a dagrun
rerun has step tags instead. Both are ordinary shapes rather than missing
data, which is why the typed request makes the plan optional by kind instead
of letting a submitter omit it at will.

## The environment allowlist

Environment travels as named fields, never as a map. Four buckets cover
everything relevant, and a variable in none of them isn't the translator's
business.

| Bucket | Variables | What happens |
|---|---|---|
| Modelled | disabled and main-phase switches, CPU quota, `VALIDATE_MAX_STEPS`, `VALIDATE_MAX_CPUS`, memory class and need | Named typed fields; the worker applies them itself |
| Recorded | validate.env keys, host settings presence | Keys plus a hash of the values; the worker never honours them |
| Unsupported | `VALIDATE_DAGRUN_FLAGS`, `GATE_PREFLIGHT_COMMAND`, `GATE_KNOWN_RED`, test clock overrides | The entry drops by name, counted |
| Settled by the profile | offline switches, tool paths, home and cache roots, containment | Worker configuration decides; the receipt records what ran |

`VALIDATE_DAGRUN_FLAGS` deserves its own sentence. It's arbitrary dagrun
argv, so any value the translator doesn't model exactly drops the request.
An engine override is the realistic case, and it becomes an enumerated field
if lanes turn out to use one, rather than a string the wrapper splits.

Modelled values carry grammars and bounds, since a switch is 0 or 1 and a
count is a bounded number; anything else is named invalid without its value,
so free text can't ride into a typed field through the environment. The
priority reason doesn't travel as free text either. The typed request
carries its class and a hash, while the words stay in the local ledger where
the owner already reads them. Changed paths in the plan are repository
metadata, so the request treats them as such: they're bounded with the plan,
they never leave for a venue that doesn't already hold the bundle, and a
plan over the cap drops rather than truncating them.

The local spool may hold free text, because it sits beside the ledger that
already does. The translator contract is stricter: priority reasons,
local-preflight skip reasons, and any other words a lane typed never travel.
Each becomes a class beside a hash, or the entry refuses.

Admission machinery stays out entirely. Blackout, deferral, holds, slots,
and slice names describe the lane host's queue, and a worker has its own.
What travels is what the job ran under — class, priority and its reason,
memory need, CPU quota, wait timeout — because those shape the experiment.

## The translator

The translator accepts two command shapes and refuses the rest:

1. This checkout's validate.py, recognised by resolved script identity
   rather than spelling: any python interpreter name, a direct path, and
   relative or absolute spellings all qualify when they resolve to the same
   file, while a fake `validate.py` elsewhere doesn't. `--base` may be
   absent, because validate defaults it to origin/main and requiring the
   literal flag would exclude the common landing shape and bias the spool.
   Gate.py therefore resolves the effective base, default included, before
   the spawn, and the typed request carries that SHA. `--all`, `--list`,
   `--self-test`, `--allow-slot-root`, and `--groups` refuse by name.
2. A rerun in gate.py's exact dagrun grammar: the checkout's dagrun, `run`,
   `--dag` naming this checkout's validation graph, optional
   `--keep-going`, and one or more `--selected` lists (comma-joined or
   `--selected=`), totalling at most gate.py's rerun limit of four tags
   matching the step-tag grammar. Any other flag, a different graph, or a
   profile switch refuses by name.

Everything else — a hand-built dagrun line, a shell wrapper, an unmodelled
flag, a second command after `&&` — becomes a counted
unsupported-command exclusion. Refusals name the flag or shape, because the
weekly report has to say whether unsupported means "lanes do something odd"
or "the translator is behind".

Eligibility runs here and again on the worker. The tree must be clean and
committed, the selection landing-shaped, the gate-exclusive phase empty, and
no ineligible step present, except live-scope under a passed drill at
the pinned profile fingerprint and exact machine shape.
A rerun selecting the node follows the same rule, and deleting it from
a static list never unlocks it for other profiles. Checking twice matters
because a stale or edited request shouldn't be able to talk its way in, and
the worker checks the plan it recomputed rather than the one it was sent.

## The typed request

`SubmitBody` in `rs/farmd/src/lib.rs` takes a profile, a bundle, resources,
requirements, and outputs, and its doc says "no command, environment, or
secret, ever". That's a settled refusal, so the answer is one optional
`validate` object rather than an argv field with a warning label. Farmd
refuses it unless the profile's mode is the leased-checkout mode, which
doesn't exist on main yet, and it validates every field at submit through
`validate_spec`, again when the envelope is written, and again in the wrapper
before rendering anything. Refusal tests belong at each of the three.

**Kind comes first, and credit isn't representable.** The first schema knows
`shadow-gate`, `shadow-rerun`, and `seeded`, with the run id gate.py
assigned, the gate a rerun rescues, and the matrix entry a seeded job names.
Credited kinds aren't in the enum at all. A submitter therefore can't upgrade
a shadow by editing a label, and adding credit later is a schema change with
its own review rather than a flag somebody flips. The receipt's
`credit_class` stays `none` on the same terms.

**Identity is full SHAs only.** Base ref, merge-base, head, and tree are
checked against the bundle before a lease moves, and the bundle keeps its
existing input hash. The structured plan rides inline under a size cap,
since a job input is one bundle and the plan shouldn't invent a second blob
path. A real broad plan measured 27 KB for 405 steps in #3143, but changed
paths can be far larger than steps, so the cap needs measuring against real
plans before it freezes; an entry over the cap drops as unsupported rather
than truncating its path list. The pin-set hash rides here too, as a routing
hint the wrapper recomputes from the leased tree.

**Options are enumerated.** Selection is `path` for gates, seeded jobs name a
group from the closed set beside expected tags, and `keep_going`,
`cross_all`, `cross_differentials`, and `include_disabled` are booleans. The
ineligible booleans exist in the type so the sampler can record and count
what it refused, while the wrapper refuses to run them.

**Pinned inputs close the remaining drift.** The gate date travels because
known-red expiry is a date judgement, and an old shadow should be a budget
question rather than a correctness one. Beside it sit the known-red list blob
the ledger already carries, the local-preflight attestation (passed,
not-required, or the lane's recorded skip reason), whether content preflight
ran or was skipped, and whether the job stops after preflight because the
local gate refused there. The worker runs with that attestation and invents
no waiver of its own.

Idempotency comes for free. The body hash already covers the submit body, so
a repeat key with different options refuses the way a changed body does
today. Default fields should skip serialising, as the existing ones do, so
retained keys for ordinary jobs don't turn into conflicts.

## Profile, image, snapshot, and worker

The request names a profile and a pin set. It doesn't name an image, a
snapshot digest, or a worker, because those are the worker's facts to
advertise and the receipt's facts to record. A submitter that could name an
image could pick its own evidence.

What exists today is most of the identity and none of the wiring.
`ProfileManifest` in `rs/farmd/src/manifest.rs` already hashes the image
digest as a resolved per-platform manifest, the executor, platform, argv,
environment, network, and the whole sandbox recipe into a fingerprint, and
its doc is explicit that the manifest never leaves the worker. `ProfileAd`,
though, still carries only a name, classes, and a network mode, and the
manifest module says plainly that nothing is wired into scheduling. Host
profiles have no manifest at all, which is the honest answer for them and
also why they can't carry a validate job.

The design therefore adds four things, in this order:

1. **The advertisement carries the fingerprint.** The audit governs
   the order here: mode kind, leased eligibility, fingerprint, and image
   digest arrive together once a producer exists, while snapshot channel,
   held digests, toolchains, and host facts wait for their own producers.
2. **The request may pin a fingerprint.** A cohort that froze on one profile
   shouldn't drift onto another because an operator edited worker
   configuration, so the typed request carries an optional expected
   fingerprint and matching refuses a worker whose ad doesn't carry it.
   Changing a ceiling or a sandbox flag already changes the fingerprint,
   which is the point.
3. **The snapshot digest stays outside the fingerprint.** A dependency bump
   shouldn't throw away every warm pair on the pool. The channel holds
   immutable, content-addressed snapshots keyed by pin set, the worker
   selects the digest whose manifest matches the job's pins exactly, and the
   wrapper verifies every pin by hash before the lease. A rebuild of the same
   pins that produces different bytes is a new channel or a cohort decision,
   never a silent replacement.
4. **Worker identity comes from the credential.** The attempt record already
   carries the worker, so the receipt reads it from there rather than from
   anything the job printed. Counting assignment balances workers without
   letting warmth choose, since warmth correlates the worker with the tree.

The receipt's `recorded` block then has real contents: worker, profile
fingerprint, image digest, snapshot channel and digest, pin-set hash, pair
identity, kernel and toolchain versions, granted CPUs and memory, the
delegated root and its controllers, filesystem kind, and per-step caps.
Per-step caps matter more than they look, because a lane host's learned
history can raise a cap a worker's reset history leaves at its baseline, and
a receipt that didn't name it would leave a reader guessing about an OOM.

## Transfer is a counting gate, and declared outputs aren't it

One pool fact belongs in this design because the sampler's records depend on
it, and because a plausible-looking fix would satisfy a checklist without
satisfying the contract. A live proof showed a wrapper writing
`farmd-result.json` correctly for each launcher-quota refusal while the
reason still didn't arrive in farmd's record: the job ended as a missing
wrapper result with exit 75, naming none of the three refusals behind it.
The mechanism isn't settled. The spool may have been overwritten by the next
start, an eviction transfer may have dropped it, or farmd's poll may have
missed the window before the next start ran, and those candidates differ in
what fixes them.

Declared outputs on an exit-75 start therefore never land as the counting
gate. Neither does a transfer spelling, `ON_EXIT_OR_EVICT` included, and
neither does the launcher log, which sits on the execute node, truncates what
it holds, and still misses the eviction and timeout reasons. Scraping stdout
doesn't count as the result arriving either.

The gate is a contract about ordering, which outlives whichever mechanism
turns out to be true:

- A written `could_not_run` or aborted result — stable reason class, human
  reason, worker, start identity, whether and when the payload started, and
  the elapsed time the class needs — reaches the coordinator and lands in
  farmd's record before anything decides whether, where, or when the job
  runs again.
- No retry or classification decision comes from an exit code alone. Either
  the pool slice identifies the mechanism with live evidence, or it removes
  the class through coordinator-owned retry with exit-code retry off.
- The drill runs live on a disposable pool, adversarially: the refusal
  condition stays true so every start refuses as soon as it claims, at least
  one sequence is wrapper-written rather than quota-driven, and ingestion is
  delayed on purpose for longer than the poll and negotiation cycle. Passing
  means no replacement start exists during the delay, at the schedd or in
  farmd's record.

Three mechanisms read those records, which is why the fix belongs to the pool
slice rather than the sampler. An admission giveback is a `could_not_run`, so
without the reason the sampler can't tell a ticket wait from a dead wrapper.
The drop table's strata can't be scored from records that collapse into one
reason. The retry budget isn't safe either, since waiting conditions can
exhaust `max_attempts` in under a minute. Burn-in can learn things before any
of this lands; counting can't start until it does.

## Build order

Each step is useful if the next one stalls, which is the same argument that
put the evidence slices first.

1. The spool in gate.py, with its bounds and counters, and no reader. A week
   of entries then says what lanes actually run, which is the data the
   translator's refusals and the plan cap both need.
2. The translator as a library with fixture tests, run against that spool in
   a report-only mode. Unsupported reasons get counted before anything can
   submit.
3. `SubmitBody.validate` dark under universal refusal, then the manifest
   producer and advertisement fields with wrapper agreement. The manifest
   schema gains a virtual-machine executor, since guest image, kernel, and
   machine shape don't fit podman or docker.
4. The leased checkout and disposable-machine executor, gated by the
   no-skip live-scope drill at the production shape before sampling.
5. The sampler last, because it's the first piece that can spend somebody
   else's CPU.

## Open questions

- How large do real changed-path lists get? The plan cap and the envelope cap
  both wait on spool data rather than on a guess.
- Do lanes use `VALIDATE_DAGRUN_FLAGS` for an engine override often enough to
  deserve an enumerated field, or is it a rounding error the counter can
  carry?
- Should a credited gate keep the local-preflight rule at all? This design
  keeps the judgement where the marker lives, but dropping it is defensible
  as an owner answer. It shouldn't become a flag baked into a job template.
- Where does the sampler run, and whose CPU budget does it spend? The design
  doesn't need the answer, but the sampler slice can't start without it.

## What the first real spool said

A report over 41 real entries translated eleven: nine preflight
refusals and two reruns. No ordinary gate translated, because all
fourteen path-shaped gates included `cross.dagrun.live-scope`. That
step runs seven cases outside the delegated cgroup and needs a live
user scope with a hard CPU pin.

The venue has to run it. Naming the step unmeasured would sample a
shape nobody lands, so the profile needs a real user manager, a
delegated cgroup root, and CPUs it may hard-pin, all inside a
boundary farmd owns. The cleanest boundary is a disposable virtual
machine per attempt: the guest boots its own systemd, the job gets
a delegated root under the guest's user manager, and the seven
cases start their transient scopes exactly as they do locally. The
outer run reproduces the local split: delegated nodes carry the
delegation markers, live-scope carries neither, and only that node
receives the guest user-bus socket, so siblings can't escape their
per-step caps into its scopes. All writable state dies with the
machine; only read-only content-addressed snapshots may mount back.
Containment comes from the machine rather than from trusting job
code beside the host's scope machinery, and the profile fingerprint
carries the guest image, kernel, machine shape, and delegation
recipe. A container with a host D-Bus socket doesn't qualify,
because that socket is the host.

Proving the venue comes before sampling it. A disposable drill must
run the exact live-scope node with no skip allowed, show the scopes
died with the machine, and show a job can't see the host's core
ledger, other attempts, or CPUs beyond its declaration. The receipt
records the guest kernel, systemd version, delegated controllers,
granted CPUs, and the live-scope record itself. Until that drill
passes, the translator keeps refusing gates carrying live-scope, and reruns selecting it, by name; it
doesn't trim the plan to make the count look better.

Plans weren't the size problem. Fourteen real plans ran 9.6 to
26.8 KiB, with at most 82 changed paths. Receipts carried about
63 of the spool's 63.5 MB, and retention had already dropped five
entries under a 64 MiB bound that was supposed to keep 500. The
spool should store receipts as gzip in a `receipts/` subdirectory,
named by the existing canonical `receipt_sha256` and verified on
read. Entries keep 500 and 64 MiB; receipts get 512 MiB of compressed
bytes, which is evidence rather than a guess, since 32 real receipts
measured 62.9 MB inline and 7.5 MB compressed. Pruning sorts by an
entry timestamp field, never modification time, entry eviction takes
unreferenced receipts, and receipt drops get their own stratum
counters. An evicted receipt is a named translator refusal, while
existing inline entries remain readable during migration. No
modelled or unsupported environment appeared, so an engine-override
field hasn't earned itself yet.

### The drill, prepared

`scripts/live_scope_drill.py` is the guest driver and evidence judge.
It refuses without its accidental-run guard, pins skip and delegation
markers unset, and runs live-scope beside both delegated siblings
through the graph. Four coverage records must prove the split, with
sorted labels, positive checks, and no other skip kind.

The machine executor owns the host collector and the per-step bus
stripping, since dagrun steps inherit the outer environment today.
Stripping the variables isn't the claim, though, since the socket
keeps its well-known path for a step running as the same user; the
dagrun feature in both editions masks the guest user-bus socket for
every step except live-scope in production too, since ordinary steps
could otherwise escape their caps and a drill-only namespace would
prove a venue nobody runs. The executor owns the collector and probes that run as dagrun steps in ordinary and delegated placements in the same graph; no window opens before they exist. Farmd accepts
only evidence its collector created and is the one calling verify.
The canonical width is `min(24, cpus)` steps by `min(32, cpus)` CPUs,
the executor presets scratch and host variables, farmd's shape carries
that exact invocation, and a job over that shape refuses rather than clamping. Extra flags are empty:
the typed request refuses arbitrary argv, so executor options will
become typed shape fields if a need appears. Its evidence schema is the one `live_scope_drill.py
verify` judges: guest coverage and facts beside host fingerprint,
teardown, reachability, CPU bound, and concurrent-attempt facts.
The judge compares both sides with a trusted production shape supplied by farmd, rather than letting them echo each other. The guest refuses to
start without planted canaries and a named concurrent attempt and
checks both around the graph, while the host has to name those same
canaries, attempt, and lingering unit, show the lingering unit
still active just before teardown, and arrive with every claim as
an explicit field, because a missing one is a check nobody ran.
A pass lives
in farmd's trusted state keyed by fingerprint and shape, where both
translator and worker check it; a guest-written file unlocks nothing.
Old spool entries without a timestamp field migrate by the ledger
row's finish time. The venue evidence beside those records has to show the guest kernel
and systemd version, the delegated controllers and granted CPUs, the
profile fingerprint, and custody after teardown: no transient scope,
holder, core ledger, or attempt file survives the machine, and a
second attempt can't see the first. An adversarial lingering scope
that only teardown can kill, host-ledger canaries, and a concurrent
second attempt keep those claims from passing vacuously, and the
host side shows its pin or quota on the machine threads beside the
guest topology at the production shape. The host side records that no
host D-Bus socket, core ledger, or CPU beyond the declaration was
reachable, and the guest's granted and online CPUs both have to equal
that declaration, since affinity alone wouldn't hide a wider machine.
The controllers come from the job's own cgroup root rather than the
filesystem root, which lists everything whether the guest delegated
it or not. Execution waits for a legal heavy window and the
coordinator's release.

The advertisement audit in `2026-12-18-farmd-advertisement-audit.md` governs the order: the dark request can land under universal refusal, while fingerprints wait for a producer and wrapper agreement.

The executor owns `LIVE_SCOPE_DRILL_SCRATCH_ROOT`. It presets distinct
scratch paths strictly under that resolved root, and the guest refuses
an empty, relative, filesystem-root, or escaping value before creating
any output.
