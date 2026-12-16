# local-ci-hub (Rust)

Rust successor to the Python local-ci-hub ledger core (#1365
rust-ci-hub-ledger). One storage-agnostic core — typed events, one fold, one
qualifying predicate, one canonical digest — behind a fan-out `Store`
contract with one read authority per deployment, a disposable SQLite index,
and the existing six-object CLI.

Built so far: typed core events with a refusing union and fold, the
versioned SQLite index with a rebuild-from-authority test, the `Store`
trait with the git least-common-denominator connector, read-only
`receipt show` / `receipt verify` and the `ledger rows|digest-rows|verdicts`
views, the versioned `ci-hub-store-wire/v1` contract (connector
implementation in a later slice), and the TOML project configuration
below. Python remains the primary edition until parity and shadow
gates pass. The Rust edition ships through the tracked launcher
`rs/bin/local-ci-hub`; through the suite dispatcher it is an explicit
opt-in:

```bash
rs/bin/local-ci-hub --help
LOCAL_CI_HUB_ENGINE=rust local-ci-hub receipt verify HEAD
```

The `transfer` module adds the policy half of bulk transfer: validated
manifests for exact, digest-addressed bytes, and route selection among a
managed internal object store, a direct pull and private external staging,
with classification judged before availability and every skipped route's
refusal kept on the record. No connector consumes it, so it moves no bytes
and the CLI doesn't change; see
`common/docs/local-ci-hub/store-transfer-routes.md`.

See `common/docs/local-ci-hub/` for operator documentation and the wire
contract.

## Quick start

`local-ci-hub quickstart` prints the five-step read-side loop. In
short: copy `local-ci-hub.example.toml` (this directory) to
`local-ci-hub.toml` in your repository, point `[ledger.location]` at
the checkout holding your ledger shards, then

```bash
local-ci-hub receipt verify HEAD   # exit 0 qualified, 1 not, 2 no-result
local-ci-hub receipt show HEAD     # the same verdict, explained
local-ci-hub ledger verdicts       # one JSON verdict per commit
```

## History questions and run handles (read-only)

`history newest-green` answers the newest first-parent commit whose
folded rows qualify (exit 0; 3 when the window has records but no
qualifying green; 4 when it has no evidence). `history first-bad
--cell NAME` is anchored on the newest recorded outcome: it
localizes the current pass-to-fail transition (exit 0), or
reports an indeterminate window or flaky evidence (75, rerun to
localize), a failure with no known good (3), or a tip whose
newest record passes / no evidence (4). A healed historical
failure is never blamed. A cell query is a bare test/name,
`gate:<name>`, or a full typed identity in JSON form, for
example `cell:["lane","category","test","mode","backend"]`
(quote it for the shell); an unparseable `cell:` query refuses.
Both name the
consumer behaviors they do not evaluate — tree matches,
gate-schema floors, ledger freshness, an answer cache, and
admission-floor proofs — in text and JSON output, rather than
silently narrowing the question. Branch history comes from
`--source-repo` (default: the project root), independent of the
ledger repository named by `--repo`; nothing is fetched.

`run list` and `run status <run-id>` read retained
`local-ci-hub/run/v1` handle JSON files from `--runs-dir`
(default `<state_dir>/runs`). They are read-only and report
liveness from lock ownership — `live` while a run's claim or
life lock is held, `orphaned` for a non-terminal run nobody
owns, `terminal` for a finished verdict — never from a stored
pid.

## Running validations (`run start`)

`run start --wait COMMIT` executes one synchronous validation.
Without `--wait`, admission still happens synchronously in
the caller (a refusal is an immediate 75 with no checkout
and no row) and a detached supervisor process — its own
session, journaled pid identity in the sidecar, output
appended to the run log — owns the rest; `run status` /
`run list` report it live by lock ownership until it lands
its terminal handle. One limit is named, not hidden: a
supervisor started inside a systemd scope or transient unit
(a gate's validation scope, for example) stays in that
cgroup and dies when the scope ends, so prefer `--wait`
inside scopes; sweep reconciles the orphan either way. The
synchronous form:
admission under `[validate] admission_slots`, the cleanup-debt
bound, and the disk floor; a shared clone with its own ref
store (`git clone --shared --no-checkout`, then one detached
checkout) materialized at the exact commit under
`<state_dir>/run-checkouts/` (journaled in the run handle and
the `run-engine/v1` sidecar before it exists; the clone's
`origin` remote is removed before the validator runs, and
the clone only borrows the source object store through
alternates, so the source must not prune objects a live
clone borrows). Git inside the clone runs without the
caller's global or system git configuration, so global
hooks, fsmonitor, and filter drivers (LFS-style smudge
included) do not run there — the materialized tree is the
exact tree, not a filtered one;
the `[validate] command` argv in its own process group with
output streamed to `<state_dir>/run-logs/`; and the terminal
row, spooled and fanned out through the same writers as
`ledger append`, then published with `ledger publish` as usual.
The validator reports its totals by writing a JSON object to
`$LOCAL_CI_HUB_RESULT_FILE` (fields `executed_tests`,
`passed_tests`, `filtered_tests`, `failures`, `gates_run`,
`gates_expected`, `coverage`, `cell_results`, and friends);
absent totals stay absent — counts are never invented, so a
validator that reports nothing cannot produce a qualifying row.
No submodules are initialized in v1. Exit codes: 0 pass, 1 fail
(or an append refusal, with the row kept in the spool), 75
refused or could-not-run, 2 usage. Could-not-run is never a
failure row: an admission refusal, an unprovable floor, a failed
materialization, a checkout whose HEAD moved, or a deadline
expiry writes the terminal handle (`refused` / `could-not-run`)
and NO ledger row. A validator that dirties tracked files writes
an honest `tree_dirty` row, which can never qualify.

`run stop <id>` stops a live run (detached or `--wait`): it
creates the run's stop journal (`runs-engine/<id>.stop`, an
append-only JSON-lines record of every stop event:
requested, escalated with the identities verified at signal
time, terminalized) and waits for the supervisor's wait loop
to notice it, kill the validator's whole process group, and
write `could-not-run` / `stop-requested` — never a row. A
validator that already exited keeps its real verdict; the stop
arrived too late. If the supervisor does not terminalize
within `--grace-seconds` (default 600, 0 escalates at once),
stop pins the recorded supervisor/validator identities by
pidfd (pid + start ticks + boot id + pid namespace, verified
after the open, so a reused pid number can never be
signaled; recorded pids only, never a /proc scan), journals
what it verified, kills the validator group and then the
supervisor, and — once both are proven dead — terminalizes
from its own side through the same retirement proofs sweep
uses. A signal that does not land (for example the group
flag on a pre-6.9 kernel) journals `escalation-failed` and
refuses rather than terminalizing over live processes; a
supervisor that is already finishing is never killed. Nothing is signaled on a
refusal, and a refusal before the journal exists leaves no
stop file: a malformed recorded identity is
`identity-unproven`, a run nobody owns is `sweep-owns`, and a
run still inside its admission window is `stop-too-early`
(each 75; 0 means the run is terminal, 2 usage or no such
run). A stop journal beside a terminal handle is inert, and
sweep ignores it. If the stopper itself dies after
escalating, the journal ends at `escalated` and sweep settles
the run as an orphan, as for any dead owner. A validator
grandchild that called `setsid` escapes the group kill by
design (only a cgroup would close that), as elsewhere in
the engine.

Host limits: one admin-installed file
(`~/.local/etc/agent-utils/host-limits.toml`, or
`$AGENT_UTILS_HOST_LIMITS_CONFIG`) caps every instance on
the host. Admission charges its hard bounds: the project
request clamps under `admission.max_concurrent_validation_runs`,
cleanup debt refuses at the stricter of the host
`admission.cleanup_pending_max` threshold and the project
bound, and the disk floor is the larger of the host
`admission.slot_fs_min_free_bytes` and the project floor.
With no host file the engine runs on conservative built-in
limp limits (1 slot, cleanup threshold 1, a 50 GiB floor)
and warns on every run; it never refuses for the missing
file alone. Malformed values fall back per key (the floor
to the stricter of 50 GiB and 10% of the state filesystem);
a bad version or an unusable file discards the whole file
to built-ins. Every run's sidecar records the consulted
path, each key's source, the warnings, the effective
bounds and their binding, and a read-only gate-run count.
`paths.state_root` applies only when the project config
has no explicit `[land] state_dir`, so retained runs are
never silently orphaned by a host-file edit. The
`run_scope.*` ceilings (CPU, memory, pids) are parsed,
recorded, and reported but not enforced in v1: there is no
run scope to bind them to yet, and admission does no live
headroom sampling — the hard bounds are the whole decision.
`run doctor` reports the file (checks, effective values
with sources, fallbacks, charged versus not-enforced keys,
the resolved state root and any divergence, free bytes
against the floor, the gate count, and sweep deferral);
a missing host file is an error there and only there.

`run sweep` reconciles retained state after crashes: it
terminalizes runs nobody owns (a crash between admission and
materialization leaves exactly such an `admitted` handle) and
retires their journaled checkouts, oldest debt first.
Sweep deletions defer while a measurement hold or host
quiet is active on the generic defer surface (the
gate-defer file's holds directories and quiet command):
nothing is deleted, terminalized, or written, and the
deferral and its sources are reported (`deferred=true`).
Malformed hold declarations and an unreadable marker with
a future end defer too — the check fails closed; an
expired hold never defers. A
half-removed checkout whose git linkage is already gone is
removed by a dirfd-relative walk (openat2 with
`RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV`,
bounded depth and entry counts, special files unlinked by
name and never opened). Clone checkouts — intact, or partial
from a crash between clone and checkout — retire through
that same walk; linked worktrees journaled by an older
binary retire through git's worktree registry. If a sweep reports `row-append-unknown`, publish
any spooled row (`ledger publish`) and rerun sweep — it will
preserve the verdict it then finds — and if no row ever
surfaces the run stays pending for an operator to resolve
rather than be rewritten as could-not-run. A run
whose sidecar proves its row was already appended keeps that
verdict; every other orphan becomes `could-not-run` with no
ledger row. Checkouts retire only after identity proofs (the
canonical journaled path, the handle's exact commit, and a
recorded validator and detached supervisor provably dead
— identity checks read only
the recorded pid's own `/proc/<pid>/stat` and the boot id;
`/proc` is never scanned or enumerated). Sweep is idempotent,
safe to run concurrently with itself, never deletes handles,
logs, or results, and `--dry-run` reports the same entries as
`would-…` while writing nothing. Sweep's lock and recorded-pid
proofs are only meaningful on the same host, in the same pid
namespace, on a local filesystem with working flock: run it
where the runs ran. A grandchild that closed the inherited
life-lock fd and outlives its leader is not tracked by the
leader identity check, and its checkout can retire under it —
the named process-group containment limit below.

Sweep's threat model is static confusion, not an active
attacker. A validator runs as the same user with full access
to the home directory, so a deliberately malicious one could
delete anything itself; sweep cannot and need not defend
against it racing sweep (swapping paths mid-sweep, renaming a
subdirectory out of a tree after the walk opened it, escaped
`setsid` descendants). What sweep must survive is stale,
corrupt, buggy or planted state already on disk when it looks
— symlinks, odd run ids, wrong JSON, FIFOs, huge files,
half-removed trees, a sidecar naming the wrong repository —
without turning that into a delete outside
`<state>/run-checkouts/<id>`, a wrong verdict, a hang under
the admission lock, or permanent admission blockage.
`--dry-run` reports identity-proven `would-…` entries without
executing the walk, so walk-level refusals (a bound, a mount
crossing, an unsupported openat2) surface only on a real
sweep. A crash mid-clone, before the new clone's origin or
alternates exist, leaves `checkout-clone-unproven` debt
that sweep keeps rather than deletes (it fails closed); an
operator removes that partial tree by hand and reruns
sweep, which then closes the run out as absent. A checkout directory without the owner read bit
cannot be opened to repair its permissions and stays
pending. Directory identity is compared by (device, inode)
when the walk opens it; the validation-time directory is
not held open, so an inode freed and reused in between
could in theory alias (holding that fd open would close
this).

Every writer-constructed row carries `profile` and
`selection_mode` at the event top level and inside `legacy_row`,
so scope filtering never needs to restore the folded row. Each
row also carries `admission_floor_evidence`: the admission floor
(the landing-branch tip observed under the admission lock,
optionally fetched first) that the engine proved is an ancestor
of the target before creating the checkout. The shape is
contract `local-ci-hub/admission-floor/v1` with exactly ten
fields — `contract`, `kind` (`current-main`, the only v1 kind),
`target_sha`, `target_tree`, `floor_sha`, `floor_tree`,
`observed_main_sha` (equal to `floor_sha` for `current-main`),
`observed_at` (RFC 3339 UTC), `run_id`, and `fetched` (a
required boolean: true when the floor ref was fetched from its
remote before observation, false when it is the local tip as
found — every row says honestly which kind of floor it
carries) — every sha/tree 40 lowercase hex, bound to the row's
own `commit` and `run_id`. The
qualifying predicate and `ledger qualified-rows` evaluate that
one shape through a single shared validator: malformed or
unbound evidence fails closed (withheld, never listed), and
evidence in any other contract also refuses here until a reader
verifies that contract's own digests and bindings. `run
verify-floor --file ROW.json --source-repo DIR` re-proves a
row's evidence with git (ancestry and both trees) at the CLI
layer; `receipt verify` itself does no I/O beyond the ledger.
Rows that carry no evidence at all keep the legacy behaviour
(judged by the other clauses) — accepted policy while pre-floor
ledgers exist. Two trust limits are named, not hidden: the
validator runs inside a clone with its own ref store and no
remote, which closes git-level ref/config poisoning of the
source, so it must still be trusted code (a validator with
plain filesystem access could still write into the borrowed
objects directory, and that stays inside the stated model:
trusted code, static confusion), and child containment is
process-group based — a grandchild that calls `setsid`, or a
`SIGKILL` of the engine itself, escapes the group kill (only a
cgroup would close that). Without a configured remote the
floor is the local branch tip as found; configure
`[validate] remote` when the floor must be the fetched one.

## Project configuration (`local-ci-hub.toml`)

The user-facing configuration is the TOML shape the Python edition
established — sections `[project]`, `[validate]`, `[ledger]`,
`[remote]`, `[receipt]`, `[health]`, `[land]` — discovered as
`./local-ci-hub.toml`, then `./ci/local-ci-hub.toml`, when `--config`
is absent. Relative paths resolve against the config file's
directory. The read side consumes `[ledger.location]` (steers
`--repo` when explicit), `[ledger] evidence_root` and
`[ledger] counted_repos` today; the remaining sections are parsed
and validated now and consumed by the run/publish slices as they
land. Two tightenings over the Python loader: unknown keys refuse,
and `[receipt] digest_command` refuses by name — digests are
computed by the one canonical serializer in the core, never
delegated to a subprocess. `--config` selects the format by
extension and suppresses discovery; precedence is flag, then
deployment config, then project config, then built-in default.

## Deployment

The front door is one binary for every ledger. Everything that differs
between deployments — where the ledger lives, which head to fold, which
field names the deployment's rows use, which producers are fixtures — is
data, supplied as flags or as one JSON config file. No deployment value is
compiled in. Record the deployment's values once in a config file, keep
that file with the deployment (not in this repository with real values),
and every later run replays exactly them.

Copy `deployment.example.json` in this directory and replace every
`<...>` placeholder with the deployment's values:

```bash
local-ci-hub --config deployment.json ledger rows --terminals
local-ci-hub --config deployment.json ledger verdicts
local-ci-hub --config deployment.json ledger digest-rows
local-ci-hub --config deployment.json receipt show <commit>
```

`--config FILE` reads JSON with keys `repo`, `git_ref`, `evidence_root`,
`binding_tree_field`, `base_fields`, `fixture_producers`,
`evidence_head_field` and `index`. Every key is optional; `null` for
`evidence_root` or `index` means "keep the default". Precedence, highest
first, is: an explicit flag, then the config file, then the built-in
default. The two list keys work the same way as the repeatable flags they
stand for: when any `--base-field` flag is given, the flags alone win;
otherwise the config list is used whole. An unreadable file, invalid JSON,
an unknown key, a wrong-typed value or an empty field name is a usage
error (exit 2) naming the config; nothing is silently ignored, because a
silently dropped deployment value folds the wrong ledger and still exits
as if it had succeeded.

The same values can be passed as flags without a config file. The flags
below are global: they may appear before or after the subcommand. Each
entry gives the flag, its config key, its default, what it means, and what
breaks when the deployment value is missing or wrong.

- `--repo` (config `repo`, default `.`): the git repository holding the
  ledger shards. The git connector reads shard files from this
  repository's objects at `--git-ref`; it never writes to the repository.
  Pointing it at the wrong repository folds the wrong history, or no
  history at all: `receipt show` then reports `no-result` (exit 2) for
  commits the deployment has evidence for.
- `--git-ref` (config `git_ref`, default `HEAD`): the ref or commit whose
  git objects are the single read authority for the run. Every output
  line in one run folds this one head. Folding a different head than the
  oracle folded — a moving branch where the oracle used a pinned commit —
  makes row counts, verdicts and digests describe different inputs, so an
  acceptance comparison against that oracle fails even when both sides
  are individually correct. Acceptance always pins an explicit commit.
- `--evidence-root` (config `evidence_root`, default unset): the
  filesystem root of the retained-evidence archive; a stored row
  reference (`row-ref/v1`) names its object as a path under
  `<root>/run-evidence/`, and expansion authenticates the object (size
  and SHA-256) before the row exists. With no root configured, any
  ledger containing a row reference refuses the whole read with
  `no evidence source configured`. A root that does not hold the
  deployment's objects refuses as unreadable or digest-mismatched
  evidence. A ledger with no row references never consults the root, so
  local and synthetic ledgers need none.
- `--binding-tree-field` (config `binding_tree_field`, default `tree`):
  the `cell_results` field whose value is copied as `tree` into a derived
  evidence binding. Stored `cell-dedup/v1` lines omit most bindings; when
  a cell carries a `selected_attempt` but no stored binding and is not
  listed in `evidence_binding_absent`, expansion derives the binding
  from this field, the run id and the cell identity. If the deployment's
  field name differs from the value given here, derivation finds no tree
  and the whole read refuses with `cell N has no derivable evidence
  binding` (for example `cell 0 has no derivable evidence binding`).
  This is the most common first-run refusal: set the field name the
  deployment's `cell_results` objects actually carry.
- `--base-field` (config `base_fields`, repeatable, default adds
  nothing): extra row field names the qualifying predicate requires, on
  top of the built-in `base_sha` and `base_tree`. From schema 5 on, each
  named field must hold a 40-character lowercase hex string or the row
  refuses as `base-evidence-missing-or-invalid`. The list must be exactly
  the deployment's required base-evidence set. Omitting a required name
  lets rows without that evidence qualify, so verdicts can be looser
  than the deployment's oracle. Naming a field rows do not carry makes
  every schema-5 row refuse, so no commit qualifies.
- `--fixture-producer` (config `fixture_producers`, repeatable, default
  excludes nothing): producer tool names whose events are admission
  fixtures. After the union, an event whose envelope producer tool, or
  whose row producer, names a listed tool is excluded and counted on
  stderr (`filtered N fixture events`); it never becomes a row, a
  verdict or a digest. Omitting the deployment's fixture producers folds
  fixture runs as real evidence, inflating row and terminal counts and
  adding digests no oracle row matches. Listing a real producer excludes
  real evidence the same way, in the other direction.
- `--evidence-head-field` (config `evidence_head_field`, default
  `validated_head_sha`): the `cell_results` field naming the validated
  head inside typed cell evidence. A `cell_results` value carrying the
  exact typed shape (nine keys including this field, with typed
  artifact, selected identities and cells) canonicalizes in struct
  declaration order at every depth; that order is what the receipt
  digest hashes. **Get this one right before comparing digests.** With
  the wrong field name — including the default on a deployment whose
  evidence uses another name — the exact-shape check fails and every
  such value silently falls back to generic sorted-key form, so
  `ledger digest-rows` still prints a digest for every row, rows and
  verdicts still agree, and the only symptom is that the digests do not
  move: a front-door upgrade that was supposed to change them leaves
  the output byte-identical to the previous run. That unchanged output
  has already been misread once as "the typed canonicalizer is not
  running". As a guard, `ledger digest-rows` warns once on stderr when
  the configured field is absent from every typed `cell_results`
  record it checked, naming the field and the record count; no warning
  means at least one record carried the field (or no typed evidence
  was present at all).
- `--index` (config `index`, default ephemeral in-memory): the SQLite
  index file (`ci-hub-index` schema) the run tails the authority into
  before folding. Without it, every invocation cold-folds the whole
  authority and discards the index on exit: correct, but the full tail
  cost is paid per command. With a file, the first run builds it and
  later runs tail only new bytes; indexed, cold and warm outputs must
  be byte-identical, which the acceptance script checks. Deleting the
  file is always safe and forces a rebuild with identical outputs. An
  index records its authority and workspace, and an index at any other
  schema version is discarded and rebuilt rather than trusted.

One read, end to end: the binary tails the authority page by page,
expands stored codec lines (consulting `--evidence-root` and
`--binding-tree-field`), unions the pages, drops `--fixture-producer`
events, checks the envelopes, admits the rest to the index and refolds
once. `ledger rows` prints the folded rows, `ledger rows --terminals`
prints one terminal summary per row, `ledger verdicts` judges each
distinct commit with the predicate (built-in base fields plus any
`--base-field` names), `ledger digest-rows` hashes each row with the
typed canonical form selected by `--evidence-head-field`, and
`receipt show <commit>` judges one commit the same way. Exit codes: 0
qualified or printed, 1 not-qualified or refused, 2 no-result, usage or
cannot-tell, 75 could-not-run. A refusal (exit 1 with `refused:` on
stderr) is never a test result and never green.

## Acceptance

`scripts/acceptance.py` in this package compares the Rust front door
against a deployment's own oracle implementation, using only the
deployment config and three caller-supplied oracle commands. Nothing
about any deployment — no path, field name, producer name or oracle
location — is baked into the script.

```bash
python3 scripts/acceptance.py \
  --config deployment.json \
  --work-dir /path/to/scratch \
  --local-ci-hub /path/to/local-ci-hub \
  --oracle-fold '<command printing folded rows as JSONL>' \
  --oracle-verdicts '<command printing qualified commits>' \
  --oracle-digests '<command printing {"run_id","digest"} JSONL>'
```

The oracle commands are shell commands run with `sh -c`; each must print
its JSONL on stdout and exit 0. Folded oracle rows are reduced to the
same terminal fields the Rust `--terminals` output prints. The verdict
oracle may print either `{"commit": ..., "qualified": ...}` objects or
one bare commit id per line for each qualified commit. Digests compare
per `run_id`, including `null` (a row with no digest must be `null` on
both sides). The script checks, and fails (exit 1, naming the first
mismatches) unless all hold:

- folded terminal sets are identical;
- no commit the Rust side qualifies is unqualified in the oracle
  (looser must be zero; stricter commits are listed by id — each one
  needs a documented reason before the deployment is accepted);
- every shared `run_id` has the same digest on both sides, and the
  `null`-digest counts agree;
- index stability: verdicts cold (no index), verdicts building a fresh
  file index, and verdicts reusing that warm index are byte-identical.

Wall, CPU and memory figures are reported by the caller's timing wrapper
if wanted; the script asserts no timing property. The Rust JSONL stays
in the work directory for inspection; the caller owns its cleanup. The
script removes only a stale verdict index it is about to rebuild, never
the deployment's own index.
