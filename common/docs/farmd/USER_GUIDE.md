# farmd user guide

`farmd` spreads whole runs over pull workers. The farm decides placement;
the box decides admission. This is slice 1 of #3008 job-farm-prototype
(plan: `ai_docs/plans/2026-12-12-job-farm-prototype.md`): one binary, a
durable file-per-record queue, token authentication on a loopback-only
listener, and no root, container runtime, second machine, or real
validation. Remote execution is intentional code execution. A job never
carries a command, environment, or secret — it names a worker-configured
profile — but a profile that runs a submitted commit executes that commit's
code as the worker's user, as a host process. That is an accident boundary,
not a security boundary. Untrusted code and unowned boxes are out of scope
until per-job container isolation exists.

Dependencies: a Rust build of this tree, and `git` on workers that run
bundle jobs. No database, HTTP framework, async runtime, or system package.

## Commands and defaults

Run `farmd help <command>` for each command's exact options.

- `token mint --state DIR --id ID --role submitter|worker|admin` prints a
  256-bit token once and stores only its SHA-256 in `DIR/tokens/<id>.json`.
  Clients read tokens from a mode-600 `--token-file`, never argv; a wider
  mode refuses as `token-file-mode`. Identity and role come from the
  credential, never a payload. Refusals name themselves: `missing-token`,
  `bad-token`, `wrong-role`, `not-your-job`.
- `serve --state DIR` listens on `127.0.0.1:7411` by default and refuses any
  non-loopback address as `non-loopback-listen`. Options, with defaults:
  `--lease-ms 15000`, `--protected-after-ms 1800000` (30 minutes),
  `--log-cap-bytes 8388608` (8 MiB), `--artifact-cap-bytes 67108864`
  (64 MiB), repeatable `--class-credit class=ms` (ci 7200000, benchmark
  3600000, batch 600000, backfill 0). Port 0 picks a free port; one JSON
  line naming the address is printed. A corrupt live record refuses start
  by name, and one flock keeps a second server off the same state.
- `worker --config FILE` takes strict JSON (unknown fields refuse):
  `state_dir`, `slots`, `cpus`, `memory_bytes`, `disk_bytes`, `labels`,
  `veto_file`, `allowed_submitters` (empty means any authenticated
  submitter), `poll_ms` (500), `renew_ms` (5000), and `profiles` mapping a
  name to `argv` and allowed `classes`. Placeholders are `{checkout}`,
  `{work}`, `{job_id}` only. The worker polls and advertises itself even
  when vetoed or full — so `queue --explain` can say so — but claims only
  with a free slot, no exclusive job running, and no veto file.
- `submit` needs `--idempotency-key` and `--profile`; `--class` defaults to
  `ci` (also `benchmark`, `batch`, `backfill`), `--cpus 1`,
  `--memory-bytes 0`, `--disk-bytes 0`, `--timeout-secs 3600`,
  `--max-attempts 3`, plus `--label`, `--exclusive`, repeatable `--require`
  and `--output`, and `--bundle/--commit/--tree` for git input. Output
  paths are relative to the attempt work directory, with no `..`. Full
  commit and tree ids only — never a prefix, branch, or dirty tree.
- `status`, `queue --explain`, `cancel`, `wait` (`--timeout-ms 600000`,
  exit 0 only on `succeeded`), `collect --out DIR` (writes `job.json`,
  `job.log`, and artifacts at their declared paths, hash-checked).
- Client commands take `--server` (default `127.0.0.1:7411`) and
  `--token-file`. A submitter sees and cancels only its own jobs; admin sees
  all; a worker acts only on its current fenced attempt.

## State and scheduling

Under the state root, one collection per directory: `jobs/<id>.json`,
`blobs/<sha256>`, `logs/<id>.log`, `workers/<id>.json`, `tokens/<id>.json`,
plus one lock. Records publish by write-temp, fsync, rename. The server
handles one connection at a time, so each verb is one locked transaction
over records reloaded from disk; a slow loopback client can delay others
until its 30 s read timeout. Restart recovery is reading the records back:
queued jobs stay queued, running jobs live or expire by their leases.

Submission is idempotent on (submitter, key): a repeat returns the existing
job, a different body refuses as `idempotency-conflict`. If workers are
registered and none could ever fit a submission statically, submit refuses
as `no-worker-can-fit` with the numbers; with none registered it queues and
says so. Eligibility is profile and class present, labels a superset,
resources within advertised free capacity, exclusive only on an empty
worker. A job older than the protection bound is protected: a worker that
can fit it takes the oldest protected job before any unprotected one, while
a worker that cannot fit it may take disjoint work. Otherwise jobs order by
submission time minus class credit, then sequence. No quotas or usage
accounting until a second submitter is real.

## Leases, logs, artifacts, failure

A claim is a renewable lease with a fencing generation; the server clock
decides expiry. Expiry is not proof of death, so logs, uploads, and reports
are accepted only from the current generation, and a stale one is refused
as `stale-generation` and recorded on the job. An expired lease requeues
while attempts remain, else ends `could_not_run` with the history; under a
cancellation tombstone it aborts instead. Setup or checkout verification
failure is a could-not-run attempt, never a test failure; a nonzero exit is
`failed`; a timeout stops the job's own proven process group (SIGTERM,
grace, SIGKILL) and fails naming the timeout, not retried. Cancelling a
queued job ends it `cancelled`; a running worker learns on renewal, stops
its group, and reports `aborted` with proof of what was signalled.

Logs append by expected offset under the cap, with an explicit truncation
marker; a wrong offset refuses. The server log is the current or last
attempt's — a fresh claim resets log and artifacts, while attempt history
keeps the reasons. Declared outputs that exist upload individually under
the total cap; missing ones are named in the record. Undeclared files stay
on the worker.

## Wire, and what is not claimed

One request per connection: a single-line strict JSON header
(`farmd/wire/v1`, at most 64 KiB, verb, token, blob length and SHA-256)
plus raw blob bytes; the response has the same framing. Verbs: `submit`,
`claim`, `renew`, `append-log`, `upload`, `get-blob`, `get-log`, `report`,
`cancel`, `status`, `queue`. Transport stays separate from transactions so
the same verbs can later serve over stdio behind an SSH forced command.
Malformed, oversize, or hash-mismatched input changes no state.

Not slice 1, and not smuggled in as flags: a second machine, SSH transport,
TLS, containers, the local governor (the veto file stands in for local
admission; the scrubbed, staleness-bounded governor is a later input), gate
or hub integration, real validation, runner populations, quotas, step-level
distribution, Windows, unowned boxes, high availability. A full bundle of a
large repository is knowingly wasteful; origin fetch or warm clones are a
named gate before real validation. See RELATED_WORK.md for why this exists
beside HTCondor and other schedulers.
