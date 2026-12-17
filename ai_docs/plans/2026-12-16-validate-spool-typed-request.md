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
  entries and a stated byte total. The sampler deletes an entry only after
  it has translated, refused, or expired it, and each of those leaves a
  counter by stratum. An unbounded spool is a disk leak, and a spool that
  quietly drops busy days is a sampling bias.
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

Admission machinery stays out entirely. Blackout, deferral, holds, slots,
and slice names describe the lane host's queue, and a worker has its own.
What travels is what the job ran under — class, priority and its reason,
memory need, CPU quota, wait timeout — because those shape the experiment.

## The translator

The translator accepts two command shapes and refuses the rest:

1. `python3 scripts/validate.py` with enumerated options. `--base` must be
   present and must resolve to the row's `base_ref_sha`; the typed request
   carries the SHA, so a free-form ref isn't representable. `--all`,
   `--list`, `--self-test`, `--allow-slot-root`, and `--groups` refuse, the
   first four because they aren't landing-shaped evidence and `--groups`
   because sharded runs belong to seeded entries that name their steps.
2. An exclusive or shared rerun naming selected step tags, capped at
   gate.py's own rerun limit, with tags matching the step-tag grammar.

Everything else — a hand-built dagrun line, a shell wrapper, an unmodelled
flag, a second command after `&&` — becomes a counted
unsupported-command exclusion. Refusals name the flag or shape, because the
weekly report has to say whether unsupported means "lanes do something odd"
or "the translator is behind".

Eligibility runs here and again on the worker. The tree must be clean and
committed, the selection landing-shaped, the gate-exclusive phase empty, and
no step on the frozen ineligible list present. Checking twice matters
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

1. **The advertisement carries the fingerprint.** A profile ad gains its
   profile fingerprint, image digest, snapshot channel, and the snapshot
   digests that worker holds, beside toolchain versions and the cgroup and
   namespace facts requirements match on. A held digest is a preference
   rather than a requirement, because a pin set nobody holds yet has to match
   somewhere before anything can trigger its provisioning.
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

## Build order

Each step is useful if the next one stalls, which is the same argument that
put the evidence slices first.

1. The spool in gate.py, with its bounds and counters, and no reader. A week
   of entries then says what lanes actually run, which is the data the
   translator's refusals and the plan cap both need.
2. The translator as a library with fixture tests, run against that spool in
   a report-only mode. Unsupported reasons get counted before anything can
   submit.
3. The advertisement fields in farmd, since the manifest already computes
   the fingerprint and nothing consumes it.
4. `SubmitBody.validate` with validation at submit, envelope, and wrapper,
   refused for every profile mode that exists today. It can land dark: no
   mode accepts it until the leased checkout does.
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
