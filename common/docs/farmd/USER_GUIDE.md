# farmd user guide

`farmd` spreads whole runs over pull workers. The farm decides placement;
the box decides admission. This experimental prototype has one binary, a
durable file-per-record queue, token authentication, loopback or Unix
transport, no root requirement, and one bounded second-machine trial
(farmd 0.2.0, 4/4 jobs over an existing interactive SSH master, with
the departures in OSS_HANDOFF.md, plus a passive 0.2.0 install
reported at 38 jobs with its breakdown unreconciled; HTCondor's
shipped demo is one loopback job, beside scratch loopback runs on
26.1.0 of 3 simultaneous jobs and two defects measured at 0.5.1, the
wedge fixed in 0.5.2 and the queue view filtered in 0.6.0, neither
live re-proven, HTCONDOR.md). The binary is the
product; the Rust library may change without a stable API promise.
Governed host jobs receive `FARMD_DELEGATED_CGROUP`;
`DAGRUN_DELEGATED_CGROUP` carries the same value for compatibility with
nested tools that already read it. Remote
execution is intentional code execution. A job never carries a command,
environment, or secret. It names a container image by fingerprint or an existing worker profile. A host
profile executes a submitted commit as the worker's user: an accident
boundary, not a security boundary. A container profile runs one ephemeral
digest-pinned container per attempt (below); that is isolation from the
host filesystem and network, not yet a claim about untrusted code or
unowned boxes, which also need enrollment, revocation, and result
validation. Design: `ai_docs/plans/2026-12-12-job-farm-containers-wan.md`.

Dependencies: a Rust build of this tree, `git` on workers that run
bundle jobs, and rootless Podman for the default worker. No database, HTTP framework, async runtime, or system package. The
trays keep that promise too: Linux speaks D-Bus over the session bus
socket itself, and Windows declares its few Win32 calls in the tree,
so neither adapter brought a dependency with it.

Platforms, plainly. The farm is Linux, and Windows gets the client
only (#3105 farmd-tray-dashboard): the job verbs (`submit`, `status`,
`queue`, `cancel`, `hold`, `release`, `reorder`, `wait`, `collect`),
`health`, `dashboard`, `mode`, `config`, `install`, `uninstall`,
`machine-service`, the embedded guides and help, and an `adv` that
runs `ping` and `tray` and nothing else. There's no Windows
worker and no Windows server, and those modules aren't built into
that binary at all; the usage and the `adv` listing name the farm's
own commands as absent beneath the ones that run, and calling one —
`serve`, `worker`, `token`, `identity`, `governor`, `storage`,
`accept-cache`, `htcondor` or `unit-templates` — refuses as
`windows-client-only:` under either spelling. `doctor` stayed at the
top level and the hidden helpers never moved, so those refuse the same
way by their own names and aren't `adv` commands at all. Their help stays reachable behind that refusal, which
prints first, because the machine that watches a farm still needs to
read about it. An HTCondor
`--backend-config`, a worker `--config`, and either config named in
`client.json` refuse the same way. The client speaks only the reference wire over numeric
loopback TCP, so a farm anywhere else is an SSH forward in practice,
and a `unix:` server refuses as `unix-socket-unsupported:` — the
prefix matters, since health maps it to a red tray rather than a
generic error. This doesn't add TLS, and forwarded loopback carries
every limit the `adv identity` bullet below names, without the
Unix-socket answer a shared Linux machine has. Where the rest of this
guide describes a server, a worker, HTCondor, or a local governor,
it's describing Linux unless it says otherwise.

## Commands and defaults

`farmd --help` groups the top level by who it's for — submitting work,
running a machine, and learning more — and the top level is the two
first days: the job verbs including `hold`, `release` and `reorder`,
beside `install`, `uninstall`, `health`, `dashboard`, `doctor`,
`mode`, `config`, `machine-service`, the guides and `adv`. The
operator surface lives flat under `farmd adv <command>`, with no
groups to guess at: `serve`, `worker`, `token`, `unit-templates`,
`storage`, `governor`, `tray`, `ping`, `identity`, `accept-cache`
and `htcondor`. Tray is there because the installer and the launcher
are what start it, while the machine's owner uses the icon, the
dashboard and `mode`; what's left on the command line is inspection
and debugging. Bare `farmd adv`, `farmd adv --help` and
`farmd help adv` all print the same listing. One command table drives
both platforms' usage and `adv` listing, the client-only refusals,
the subcommand lists in usage errors, and which commands have help,
so those surfaces can't name different sets, and an unknown command
answers in one line — what you typed, and where the listings are —
rather than carrying the whole usage inside its error.

Every moved command keeps its old top-level spelling as a hidden
alias, because rendered units, the portal, installers and other
programs name binaries they didn't upgrade. The alias is byte-quiet:
stdout never changes, a pipe or a captured stream sees exactly what
it saw before, and a note naming the `adv` spelling goes to stderr
only when stderr is a terminal. That's deliberate for this cycle in
everything farmd renders or prints, too. Units, portal commands,
installer-written launchers and templates keep the old spelling,
since they outlive a binary upgrade or a downgrade, and the guides
keep that spelling wherever they show machine argv — the HTCondor
wrapper's `exec` line, unit examples, a cron line — while a command
a person types moves to `adv`. Seeing both isn't drift; it's the
cycle working as intended.

Inside `adv`, and nowhere else, the shortest unambiguous prefix
works, so `farmd adv tok` is `token` and `farmd help adv tok` prints
its help. An exact name always wins over a longer sibling it
prefixes, an ambiguous prefix lists its candidates and exits 1
rather than guessing, and neither the top level nor a subcommand
prefixes at all, which means `farmd adv token mi` doesn't run
anything. Prefixes are a typing aid, so scripts, units and skills
always spell commands in full, and these guides never show a prefix
as if it were a name.

HTCondor splits where its audience does. `farmd adv htcondor` teaches
`attrs`, `pool-templates` and `pool-check`, the three an operator
runs. `wrapper`, `launcher`, `launch` and `capacity-ad` are protocol
that other programs start, so they stay off that listing, running one
under `adv` refuses it by name, and their old argv hasn't moved at
all — `farmd htcondor wrapper ...` in a startd config is correct, not
stale. The command's help still documents the whole surface, since
an operator is who installs the protocol.

Help stands in command position only. `farmd --help`, `farmd <command>
--help` with the flag immediately after the command or after a known
subcommand or alias (so `farmd adv token mint --help` and
`farmd mode paused --help` work, and `-h` serves in either
place), `farmd help <command>`, and `farmd help adv <command>` print
documentation. Anywhere else the
flag belongs to the command that's already parsing: `--label --help`
submits a job labelled `--help`, and a `--help` late in the line, where an
option belongs, refuses as an unknown option instead of printing help over
the rest of the command. Appending `--help` to a long line to see what it
would have taken doesn't work; ask for the command's help on its own.

### `--json`, before the command

`--json` is global, and it stands only before the command, which now
means before `adv` where there's one:
`farmd --json status --job ID ...` and `farmd --json adv token list
...`, never after either word. What it mostly buys is
a failure you don't have to parse prose for. Under `--json`, a usage error
or a runtime failure prints exactly one JSON document on stdout —

```json
{"schema": "farmd/error/v1", "command": "status", "error": "..."}
```

— with the same message still on stderr. `command` names the command that
failed by its canonical bare name once the command word resolves, so
an operator command reads `"token"` whether the caller spelled the
`adv` form, a prefix, or the old alias, and it's `null` where there
wasn't one, as with a bare `farmd --json`. Exit codes don't change: an error is 1, `health` keeps 0,
2 and 3 for its verdicts with a usage error still 1, and the HTCondor
wrapper's retry bit isn't part of this at all. Without `--json`, errors
stay where they were, on stderr alone.

Success output changes only where it was text. A command that already
printed JSON — the job verbs, `health`, `adv token mint-pairing`, and their
kin — prints the same document byte for byte, so `--json` is something you
add for the error form rather than a second shape to learn. `--version`
answers `farmd/version/v1`, and `adv identity`, `adv token list`,
`adv token revoke`, `adv token bind-worker-view`, `doctor` and
`adv storage audit` answer one
versioned document each (`farmd/identity/v1`, `token-list/v1`,
`token-revoke/v1`, `token-bind-worker-view/v1`, `doctor/v1`,
`storage-audit/v1`), carrying what their text carried. One document means one, including where farmd prints and
then fails: `wait` over a job that didn't succeed prints the job and
nothing after it, and `doctor` over a runtime that can't run jobs prints
its report, with the exit code carrying the verdict in both cases rather
than a second document trailing the first.

Some commands haven't got a JSON form, and each one refuses `--json` before
it does anything, with the refusal itself as the `farmd/error/v1` document:

- **Documents** — `quickstart`, `userguide`, `help`, `--json --help`,
  and a bare `farmd --json adv`, whose listing is prose like the rest.
  The commands under `adv` answer `--json` exactly as they did at the
  top level, so the flag isn't lost by the move. Prose is the answer,
  and wrapping it in a string would help nobody.
- **Things that run until they're stopped** — `adv serve`, `adv worker`,
  `dashboard`, `adv tray` and `machine-service`. There's no one answer to
  print at the end, and `health` is the bounded JSON read of the state
  they hold; the tray's own `--once` and `--stream` keep the output they
  already had, without the global flag.
- **Another system's documents** — `adv unit-templates`, which prints
  systemd units, and `adv htcondor`, whose surface is mostly class
  advertisements,
  pool templates, and a wrapper and launcher that other programs start.
- **The installer wizard** — `install gui`, `--yes` included. It serves
  a page and can print more than one line, one of which may carry a
  single-use installer URL, so there's no one document to promise.
  `install plan`, `apply` and `status` already answer JSON.
- **A secret shown once** — `adv token mint`. A minted token prints in plain
  form to the one file you're putting it in, and it doesn't acquire a
  second machine-readable copy of itself here. The refusal lands before
  the mint, so a refused call mints nothing and leaves the ID free.
  `mint-pairing` isn't in this list, since a pairing code is something a
  program asked for and it already answered JSON.

A refusal isn't a partial run. Nothing is minted or started, and nothing
prints beyond the one error document, so a script can try `--json` and
read the answer instead of guessing which commands take it.

### Mode aliases, and the environment variables you may set

`farmd mode` stays at the top level, and its pause aliases are in the
command table now rather than living only in a match arm, which is
why help works after them. `paused` is `pause forever`, `pause-1h`
is `pause 1h`, and `pause-4h` is `pause 4h`. A duration after
`pause` also reads `indefinite` beside `forever`, `60m` or `60`
beside `1h`, and `240m` or `240` beside `4h`; bare `pause` is
indefinite, and `full [--now]`, `light` and `resume` haven't
changed. The help and these guides teach the canonical spellings,
because an alias a script depends on is an alias nobody can retire.

Two `FARMD_*` variables are yours to set, and each is named in the
help of the commands that read it. `FARMD_UPDATE_CHECK_SECS` is the
self-update check interval in seconds, 10800 (three hours) by
default, with a value that isn't a positive number falling back to
that default; the worker, the tray and `machine-service` read it
where auto-update is on. `FARMD_WSLCONFIG` names the `.wslconfig`
file on Linux, where `farmd config` would otherwise search a
readable Windows profile and might find none, or find the wrong one.
Two operator switches keep the treatment they already had:
`FARMD_SCOPED_GPU_DUTY=1` opts a delegated Linux host worker into
cgroup-only GPU duty cycle — freeze and thaw only worker-owned job
cgroups, with a pause error or a failed or timed-out job disabling
the limiter, persisting the reason and withdrawing the advertised
fractional compute cap — and `FARMD_GOVERNED_CONDOR_PROOF=disposable`
is the gate for the disposable HTCondor placement proof in
HTCONDOR.md, not evidence and not a way to lift a refusal. Every
other `FARMD_*` name is an internal seam — a scope, leaf, custody or
spawn-risk channel between farmd processes, values farmd injects
into jobs, compile-time source stamps, or a test seam — so setting
one by hand is unsupported, and none of them appears in help.

- `adv token mint --state DIR --id ID --role submitter|worker|admin` prints a
  256-bit token once and stores only its SHA-256 in `DIR/tokens/<id>.json`.
  Clients read tokens from a private `--token-file`, never argv. On
  Linux private means mode 600, and a wider mode refuses as
  `token-file-mode`; on Windows the file's DACL is judged instead
  ("Dashboard and tray"), since a mode isn't a thing there to check. Identity and role come from the
  credential, never a payload. An existing ID refuses as `token-exists`;
  never redirect a mint straight at an existing token file, because the
  shell truncates it before that refusal and the token cannot be recovered
  from its hash. Mint to a fresh temporary file and rename it only on
  success (the quickstart has a helper). Credentials are state, not
  configuration: tokens belong in `~/.local/state/farmd/credentials/`
  (directory 700, files 600), their own directory beside — never
  inside — the server state and any worker `state_dir`, and never
  under `~/.config`, which home directory sync is built to carry; the
  non-secret worker config stays there, because config is meant to be
  carried between hosts and a bearer token is per-host and per-role.
  `.local/state` is a convention, not a guarantee: before minting,
  verify the credentials directory and the server state (identity
  included) are local and excluded from home directory sync, shared
  filesystems, and unchosen archives. Farmd cannot detect sync, and
  `doctor` knows no token path, so it checks no credential custody
  (#3078 farmd-credential-location records why no warning was built).
  A synced or archived token is revoked and re-minted, never moved.
  Those paths are the Linux layout; a Windows token wants the same
  treatment somewhere local and unsynced under the profile, with its
  DACL doing the work the mode does here.
  `adv token revoke --state DIR --id ID` revokes a token (records reload per
  transaction). Refusals name themselves: `missing-token`,
  `bad-token`, `wrong-role`, `not-your-job`.
- `adv identity --state DIR` prints the server's Ed25519 public key, creating
  the mode-600 private identity on first use. Every client pins it with
  `--server-key HEX` (required): each connection opens with a fresh client
  nonce the server signs, verified before any token or command is sent, so
  a squatter acting alone collects nothing. Challenge alone is not
  channel binding: the server is an unauthenticated signing oracle, and an
  attacker who can independently reach it can relay a victim's nonce,
  then sit in the
  plaintext connection and steal the token. A dropped tunnel does not by
  itself prevent that — on a shared fleet the squatter usually has their
  own account and SSH route to the server host, whose loopback accepts
  every local user. Any tunnel use is therefore conditional on the server
  host being unreachable to other users of the remote box (or both boxes
  being effectively single-user), with `ExitOnForwardFailure=yes`, a
  non-empty `allowed_submitters`, and acceptance that a remote local user
  can still deny service at the tunnel endpoint and use the signing
  oracle. If remote users can reach the origin, tunnel use waits for SSH
  forced-command stdio or TLS, which is also the durable fix.
- `adv serve --state DIR` listens on `127.0.0.1:7411` by default.
  `--listen` also accepts a numeric loopback address or `unix:/abs/path`;
  any other address refuses, a non-loopback one as `non-loopback-listen`.
  Options, with defaults:
  `--lease-ms 15000`, `--protected-after-ms 1800000` (30 minutes),
  `--log-cap-bytes 8388608` (8 MiB), `--artifact-cap-bytes 67108864`
  (64 MiB), repeatable `--class-credit class=ms` (ci 7200000, benchmark
  3600000, batch 600000, backfill 0), `--connection-deadline-ms 30000`
  (overall per phase for ordinary verbs — transfer, pool wait,
  transaction-lock wait, response write; claim/renew/report instead
  share one lease-sized slice across pool wait, body, and lock wait,
  with a lease-sized response, proof-and-header get that slice too,
  and the post-response drain at most 250 ms), `--worker-stale-ms 60000`, quotas
  `--max-queued-jobs 1000`, `--max-active-per-submitter 500`,
  `--max-state-bytes 68719476736` (committed blobs+logs, truncation
  markers included; GC of orphan blobs and logs, log bytes past their
  record, and crash temps runs before each quota
  decision, records are bounded by counts rather than these bytes, and
  in-flight staging is bounded by the connection pools and per-verb caps
  instead), `--retain-terminal-jobs
  1000` (past it the jobs that ended first are deleted: record, log and
  orphan blobs, idempotency with them), `--hold-uncollected-ms 86400000` (an
  ended job that ran is not deleted before its submitter has read its last
  artifact, or its log when it has none, or this time has passed since its
  end; at three times the retention bound the oldest go anyway, and the server
  log names each), `--keep-ended-ms 86400000` (every ended job stays at least
  this long, also a collected one; collected background or backfill work only an hour), `--attempt-grace-ms 3600000` past a job's timeout. Zero or
  huge configuration refuses as `bad-config`; a state root is created
  mode 0700 and a wider existing one refuses as `state-permissions`. Port 0 picks a free port; one JSON
  line naming the address is printed. A corrupt live record refuses start
  by name, and one flock keeps a second server off the same state.
- `adv worker --config FILE` takes strict JSON (unknown fields refuse):
  `state_dir`, `slots`, `cpus`, `memory_bytes`, `disk_bytes`, `labels`,
  `veto_file`, `allowed_submitters` (empty means any authenticated
  submitter), `submitter_limits` (see below), `farm_containers` (whether
  a worker with Podman and no `oci_runner` takes the farm's general
  container jobs inside its limits; absent: yes, also beside listed
  `profiles`; `false` is the owner's explicit no),
  `poll_ms` (500), `renew_ms`
  (5000, clamped to a third of the granted lease), `setup_timeout_secs`
  (600), `bundle_cache_bytes` (0, off; see the bundle cache below),
  and an optional `profiles` mapping a
  name to `argv`, allowed `classes`, and optionally `executor`,
  `network`, and `cpuset` (false; see fractional CPU below). Placeholders are `{checkout}`,
  `{work}`, `{job_id}` only. The worker polls and advertises itself even
  when vetoed or full — so `queue --explain` can say so — but claims only
  with a free slot, no exclusive job running, and no veto file — and veto
  and every local rule — duplicate job id, veto, slots, profile,
  submitter, labels, resources, exclusivity — is re-decided locally,
  atomically with the worker's own accounting, for every job a server
  hands it. A duplicate of a running job is dropped silently; any other
  refusal is one synchronous refusal report (no attempt consumed) with no lease, log,
  directory, or spawn, and the poll then sleeps, so a buggy or relayed
  endpoint can neither erase live accounting nor spin refusals.
- `doctor [--config FILE]` runs no job, pull, or container — a governed
  config's ext4-image quota is proved by mounting one minimum-size image
  under `state_dir`, `O_TRUNC` probe included, then removing it (an
  absent `state_dir` is created mode 700, as the worker would; an
  existing wider one is named `state-permissions` with a nonzero
  verdict, neither chmodded nor probed under), and
  prints the resolved `fuse2fs` path with its bounded `-V` (a name
  for the record, never a gate): per
  profile executor (or host plus Podman/Docker on `PATH`) it prints
  version, rootless, storage root and driver, architecture, cgroup,
  pinned-image presence, and missing capabilities by name; it exits
  nonzero when any report cannot run jobs. With a config it first
  prints read-only storage lines for the tiers that config names —
  `state_dir`, bundles (quota or off), attempts, and each distinct
  profile `storage_root` with the profiles sharing it — each present
  or missing (these lines create nothing; a missing tier's filesystem
  is its nearest existing ancestor's, said as such, and they print
  before the governed probe above may create an absent `state_dir`,
  so `missing` is the state as found), with `st_dev` so
  same-or-different filesystem is read off the report and `statvfs`
  capacity and available bytes. A podman or docker profile without
  a `storage_root` is named as the runtime's resolved store (that
  profile's report names it when the runtime answers), shared and
  unbounded by farmd, with no filesystem read for a path nobody
  configured; an oci-runner's store is not configured and farmd does
  not resolve it, unbounded, and its jobs refuse anyway. The
  arithmetic is stated once: governed, a bounded worst case of `disk_bytes +
  bundle_cache_bytes` — admission does not reserve the cache — with
  running checkout, setup, and log, the image store, and an attempt
  whose custody was never proven removed outside it, priced as a sum
  where attempts and bundles share a filesystem and as its two parts
  where a mount splits them or an identity is unreadable (cache off,
  attempts alone, since nothing is owed for a zero cache);
  ungoverned, no hard disk quota,
  declarations are accounting and retention is 20 directories of any
  size. Available bytes under the bounded worst case are
  `storage-available-under-worst-case`, a named finding and never a
  doctor failure — the filesystem may be shared, the cache empty, or
  the budget deliberately larger than today's free space — and an
  unreadable reading is `storage-available-unknown`. Nothing walks
  attempts or bundles, so no present-bytes number is claimed, and
  there is no compiler-cache line (farmd has no store in version 1)
  and no environment line (doctor's environment is not the unit's).
  Bare `doctor` is unchanged.
- `adv storage audit [--state DIR] [--config FILE]` sizes whichever roles
  are named, at least one, in bounded read-only walks: reference-server
  jobs, workers, tokens, blobs, logs, and staging, with blob inputs,
  outputs, both, and unreferenced split from the job records that pass
  the loader's checks and the staging-to-blobs rename filesystem named;
  worker attempts by
  component (`work.ext4`, work, checkout, `input.bundle`, `job.log`,
  custody records, other), bundles, and image stores by identity only.
  Every tier says whether its bound is physical, accounting, or absent,
  with apparent beside allocated bytes, because a sparse attempt image
  is its declaration in one and its use in the other. It creates,
  mounts, locks, and contacts nothing — governed doctor mounts a probe
  image, so doctor isn't the read-only way to size a live farm — charges
  at most 200,000 entries per tier including enumeration, with attempts
  sharing one budget across the root listing, every attempt listing, and
  the walks, and caps job records at 1 MiB each and 64 MiB in total. A
  named tier root that's a symlink is followed and named as such on its
  line, since a symlinked scratch tree is a supported layout, and no
  nested symlink is followed. A tier the audit couldn't finish says
  `partial` or `incomplete` on every line that spoils — an attempt it
  couldn't list is custody-unknown rather than ordinary, and the blob
  split carries its own unreadable or missing side — while a relative
  `--state` or `state_dir` warns that it's read against the audit's
  current directory. `--state` doesn't price an HTCondor coordinator's
  `records/`, `cas/`, or `spool/`, and names those markers when they're
  there, so a coordinator's `logs/` can't read as its total. The audit
  never walks a Podman store and never reads token, identity, or
  credential content, though a token kept inside `state_dir` can appear by
  name like any other entry. The server bulk quota is an `adv serve`
  argument
  rather than state, so the audit doesn't guess it, and findings never
  fail it.
- `submit` needs `--idempotency-key` and `--profile`; `--class` defaults to
  `ci` (also `benchmark`, `batch`, `backfill`), `--cpus 1`,
  `--memory-bytes 0`, `--disk-bytes 0`, `--timeout-secs 3600`,
  `--max-attempts 3`, plus `--label`, `--exclusive`, repeatable `--require`
  and `--output`, and `--bundle/--commit/--tree` for git input. Output
  paths are relative to the attempt work directory, with no `..` and
  neither `job.json` nor `job.log`, which collect writes itself. Full
  commit and tree ids only — never a prefix, branch, or dirty tree.
  Detail logs belong in those declared outputs, under fixed names the
  submitter spells out (`out/build.log.gz`, `out/test-suite.log`,
  `out/config.log`, a test framework's own logs), because collection
  runs after any exit code and a failed job is exactly when they're
  wanted. The job's wrapper copies the named logs whatever the build
  returned and keeps the build's exit; farmd can't know which files a
  build wrote, and an undeclared log stays on the worker. Compress any
  log that can approach the artifact cap — the cap covers every
  declared output together, and an oversized plain build log drops
  whole as `artifact-cap` rather than arriving truncated, which is how
  a long build once lost its only evidence. `gzip -n` keeps a name and
  timestamp out of the bytes. Declaration order is priority, because
  collection spends that shared cap from the first output to the last,
  so the small files a coordinator can't reconstruct — a package
  manifest, a `.buildinfo`, a result record — go ahead of logs and
  build products, and the whole list stops at 64 fixed names. A
  declared output that wasn't there doesn't fail a succeeded job; it
  lands in `missing_outputs`, and the coordinator is the one that has
  to check it, since only the coordinator knows which files a given
  leg owed. Outputs travel as bytes only, whatever their mode, owner,
  or set-id bits were inside, so evidence that turns on those has to
  be a listing the wrapper writes down rather than a tree it ships.
  `--category NAME` (1 to 64 of `a-z A-Z 0-9 . _ -`) sorts the job into a
  group for the statistics. The name means nothing to farmd: it changes no
  scheduling, and the worker isn't told it.
- `status`, `queue --explain`, `cancel`, `wait` (`--timeout-ms 600000`,
  exit 0 only on `succeeded`), `collect --out DIR` (writes `job.json`,
  `job.log`, and artifacts at their declared paths, hash-checked). On
  Windows, collect refuses a declared path this machine can't hold
  safely before it writes anything — a colon, a trailing dot or space,
  a device name, one of `< > " | ? *` — as `output-path-unsupported:`,
  because `C:/elsewhere` is an ordinary relative path on the farm and
  a drive here. The whole set is judged together, since Windows folds
  case: `JOB.JSON` is the record collect writes itself, and
  `Out/a.txt` beside `out/a.txt` is one file, so a collision with
  `job.json`, `job.log`, or another artifact refuses the same way
  rather than quietly keeping one of them. Names that differ only in
  the spelling of a shared directory collect fine, because Windows
  merges the directory and keeps both files. A component shaped like
  an 8.3 short name refuses as well, a directory component included,
  because the filesystem may already be using it as the alias of a
  longer name. Where short names are on, `JOB~1.JSO` commonly answers
  for the `job.json` collect wrote first, and a `LONGFI~1.TXT` beside
  `longfilename.txt` is the same hole between two artifacts. There's
  nothing sound to predict there, since which file won `~1` depends on
  the volume's settings and on what the directory contained when each
  file arrived, unrelated files included. Only the shape refuses, so
  an ordinary tilde stays ordinary: `notes~draft.txt`,
  `verylongname~1.txt`, and `backup~1.json` all collect fine.
- `dashboard [--listen 127.0.0.1:0] [--config FILE]` serves a read-only
  loopback page from one health snapshot, behind a per-process token in the
  printed URL; `--fixture FILE` replays a saved snapshot under a banner.
  A bare `adv tray` runs the tray — StatusNotifierItem on Linux, the
  notification area on Windows — red when the backend doesn't answer,
  while `--once` prints the typed state and `--stream` polls it as JSON
  lines. `install plan|apply|status|gui --request FILE|-` installs the
  binary, `client.json`, and tray autostart transactionally from one
  typed request whose paths the caller supplies; health, dashboard, and
  tray then read that config with `--client-config FILE`. See Dashboard
  and tray, and The installer.
- Client commands take `--server` (default `127.0.0.1:7411`),
  `--server-key`, and `--token-file`. A submitter sees and cancels only its own jobs; admin sees
  all; a worker acts only on its current fenced attempt.

A farm administrator can associate a desktop client with its worker using
`farmd adv token bind-worker-view --state DIR --id CLIENT --worker WORKER`.
A registered client can then see the labels, profiles, CPU allocations and
progress of running jobs on its associated worker. The grant covers job
metadata. Access to job logs and artifacts still follows the job credential.

## Running a container from the farm

A registered Linux worker with rootless Podman can take a job by image
fingerprint. The job runs the entry point in the image. The default runner
uses a read-only root filesystem, no network and no GPU access. Existing
named profiles and explicit runner restrictions remain in effect.

The worker owner can inspect the last readiness report locally.

```sh
farmd adv worker --config "$HOME/.config/farmd/worker.json" --show-report
```

Before the first report, this command checks the current installation.
The report includes the farmd version, when it last checked for an update
and the result, and whether it found a release key, Podman and Windows
Subsystem for Linux (WSL). It never includes the key itself. A worker
without the release key cannot verify an automatic update. Run setup
again with a fresh registration code to install the key.

### Preparing an image

Update the server before the workers. On the server, use the farm's state
directory for `STATE` and the name of a locally built image for `SOURCE`.
Use an opaque tag unrelated to the work. Save one image per archive.

```sh
podman tag "$SOURCE" localhost/farm-image:v1
podman save --format oci-archive -o farm.tar localhost/farm-image:v1
size=$(podman image inspect --format '{{.Size}}' localhost/farm-image:v1)
image=$(farmd adv image add --state "$STATE" --archive farm.tar --unpacked-bytes "$size")
farmd adv image list --state "$STATE"
```

The server copies the archive and prints the exact image reference to use
with `farmd submit --oci-image "$image"`. Include the usual connection
settings, job identifier and resource request. The worker checks the archive
checksum and requires the requested image digest in Podman before running it.

The server treats every managed image as private unless you say otherwise. Keep model weights out of
public repositories and public registries. Deliver images only through
the authenticated farm server. The join page tells owners that the computer
will store the neural network and they must keep it private.

After the farm owner approves an invited owner, verify their registered
worker names against the portal ownership records. On the server, choose
a private owner label and list that owner's approved registrations.

```sh
farmd adv image trusted --state "$STATE" --owner household1 --set box1,box2
farmd adv image trusted --state "$STATE"
```

The first command replaces that owner's entire set. An empty set
(`--set ''`) revokes it. Only existing worker registrations can be
approved. Replacing a credential requires another approval. Unmarked
workers cannot receive the image or claim its job, including from cache.
Use the same worker names and coordinator state for HTCondor. Its job
requirements capture eligible machines at submission. Drain or withdraw
queued work before changing trust. Revocation cannot recall existing copies.

An image with nothing private in it can go to every registered worker:

```sh
farmd adv image public --state "$STATE" --digest "${image#*@sha256:}"
```

Look through its files first: weights, tokens, private lists and paths of
your own computers can't be taken back once a worker has them.
`farmd adv image private` ends it for workers that haven't downloaded it.

### Disk space, downloads and pause

These optional settings in the worker JSON show the defaults in bytes.

```json
{
  "images": {
    "cache_bytes": 21474836480,
    "min_free_bytes": 21474836480,
    "max_bytes_per_sec": 5000000
  }
}
```

The download needs room for the remaining archive and the unpacked image
above the free-space reserve. The worker removes its oldest unused downloads
first and leaves images installed by the owner alone. A paused worker stops
between pieces. After a break the next attempt resumes at the saved offset.
If an image cannot be fetched, the job stays available to other workers.
The fleet page shows the reason.

The owner of a machine can let another team in without giving it everything.
Name the submitter in `allowed_submitters` and bound it in
`submitter_limits`:

```json
"allowed_submitters": ["me", "other-team"],
"submitter_limits": {"other-team": {"classes": ["ci"], "profiles": ["check"],
  "cpu_millicores": 32000, "memory_bytes": 42949672960,
  "timeout_secs": 3600, "jobs": 1}}
```

Every field except `profiles` is required, and without `profiles` all that
take those classes are allowed. The worker checks this itself before it starts
a job, so a server cannot override it. Such a submitter can never run
exclusive jobs or jobs without declared memory. What the job can reach is
decided by the profile: give a guest one with `network` `none` and without
writable mounts that your own jobs also use, or its code can change what your
jobs read later. If a profile needs such a mount, for example a build cache,
let its `binary` be a small program of your own around Podman: farmd sets
`FARMD_JOB_SUBMITTER` for it, so it can mount another directory for each
submitter and refuse a job without that name. The container does not see it.
The HTCondor backend refuses submitters that have limits.

For web connections the worker spaces job requests at least five seconds
apart and successful image pieces at least three seconds apart. The server
allows 60 unanswered identity checks per minute per address. A worker
echoes the random challenge in the authenticated follow-up request. The
server counts the match against that worker's separate limit of 6,272
per minute. This covers 256 slots renewing and sending logs 12 times
each, 12 polls, 20 image pieces, and eight extra calls per new claim.
Older workers without the echo still share the address limit.
Submitters have such a limit of their own, 600 per minute, and may send up to
32 MiB in one request, which holds a git bundle of about 24 MB.
Local pause checks keep their configured interval.
Unix socket and direct loopback connections keep their configured job poll
interval.

## Container profiles

A profile may carry `executor`: `{"kind": "podman", "image":
"name@sha256:<64 hex>", "pids": 512, "binary": ..., "storage_root": ...}`
(`host` is the default; `docker` shares the CLI shape and is unproven
live; `oci-runner`, a deterministic OCI runner with an explicit `binary`,
is doctor/inspect only because its limits are not enforced, and its jobs
refuse as `oci-runner-unenforced-limits`). Digest only — a tag refuses at
config load (`image-not-digest-pinned`). A configured `storage_root`
also refuses at load (`storage-tier-overlap`) where it overlaps
`state_dir/attempts/` or `state_dir/bundles/` in either direction —
retention removes children of `attempts/` as finished attempts, and
`bundles/` is the bundle cache's tree even with the cache off — or
where two distinct stores nest; paths are resolved through their
longest existing ancestor, so a symlinked store is judged where it
lands and a dangling symlink refuses as `storage-tier-unresolvable`.
A sibling such as `state_dir/podman`, shared exactly by several
profiles, stays ordinary, and a profile with no `storage_root` is
not checked against the runtime's own store. The two farmd trees may
not be one tree either: a pre-existing symlink making `attempts/`
and `bundles/` overlap in either direction — `attempts/` onto
`state_dir` itself included — refuses at load by the same name,
cache on or off, while `attempts/` symlinked to a separate scratch
tree stays ordinary and an unresolvable tree with no configured
store keeps doctor's unreadable finding. `argv[0]` is an absolute
in-container path and becomes the entrypoint; `{work}` is `/work`,
`{checkout}` is `/checkout`. The supervisor stays outside: per attempt,
one ephemeral container, `--pull=never`, the profile's network mode
(`none` by default), read-only root, all
capabilities dropped, no new privileges, the job's declared CPUs and
memory (at least 1 and 8 MiB, no swap on top), the profile pids limit, a
bounded tmpfs `/tmp`, and exactly two host bind mounts by default — work
writable, verified checkout read-only, at absolute paths whatever shape
`state_dir` had. A subordinate identity profile below changes the
mapping, the root, and the mount count, and an empty mount adds one
tmpfs farmd names itself; nothing else moves with either. Settled
Podman config doesn't get a vote on any of it. farmd names the scalars on argv — private
PID, IPC, UTS, and cgroup namespaces, `--cgroups` in both shapes,
`--privileged=false`, `--env-host=false` on a local call, and the
read-only root in both shapes — while its sealed override clears the
lists that have no clearing flag. The planted-config test covers each
one a container can observe. No
runtime socket, token, state directory, or host home. The user is pinned
so work stays worker-owned (Podman keep-id; rootless Docker container
root, capabilities dropped). Preflight refuses by name
(`runtime-absent`, `runtime-rootful`, `runtime-cgroup-unsupported`,
`runtime-controllers-missing` — or `limits-wall-timeout-unneeded`
where a profile that gave the caps up meets a box that can enforce
them after all, below — `image-absent`, `image-arch-mismatch`,
`image-volumes` — an image `VOLUME` would be a writable mount no profile named,
`runtime-remote-refused` — an inherited `DOCKER_HOST`/`CONTAINER_HOST`
that is not a local `unix://` socket, or a named `DOCKER_CONTEXT` /
`CONTAINER_CONNECTION`, since mounts and custody are local paths and a
remote daemon's "no such container" would prove nothing; a persisted
endpoint is pinned local in every command — Docker's `currentContext`
in `$DOCKER_CONFIG`/`~/.docker` under a validated unix `DOCKER_HOST`
or `DOCKER_CONTEXT=default`, Podman's settled `engine.remote`/
`engine.env` under farmd's own `CONTAINERS_CONF_OVERRIDE` — and an
ambient `CONTAINERS_CONF`, whose default volumes would be mounts
nobody named, never reaches Podman) as
could-not-run, never a pull, a tag, or a host fallback: farmd never pulls
or prunes, so registry credentials stay in the runtime's auth store and
the store is the operator's. A locally built Docker image has no
`RepoDigests`, so it must arrive by digest. Cancel, timeout, and fencing
stop only the container ID the runtime recorded for that attempt (grace,
kill, remove with anonymous volumes; governed attempts take the cgroup
kill and the recorded name where no ID was written, below); only an inspect answered "no such
container" proves removal. A down daemon, absent binary, or timeout is
`container-custody-unproven`: the attempt fails rather than succeeds,
its records and slot are retained, and a successor on the same state
directory refuses to claim until it can prove every recorded container
removed. Proven records drop `container.json` before the cidfile, so a
crash between the unlinks cannot brick a successor with an ID-less
record. Ungoverned disk is not an enforced
quota, advertisements do not yet carry runtime health, and one worker
owns a state directory.

On the reference backend, a cold store doesn't cost attempts any more.
The worker probes each
distinct pinned image on a background thread — at startup, then every
minute, through the same runtime and store a job would use — and
advertises a profile it can't prove as configured but not ready, so
submit still queues the work while claiming, protected reservation, and
soak reclaim all skip it and the queue explains itself. The probe gives
each runtime call preflight's own bound, so it can't call an image warm
that preflight would time out on. Admission and execute both read the
live cache as second gates, which means a relayed grant refuses without
consuming an attempt, and jobs on one image take turns at the bounded
preflight alone. The shape checks in front of it and the device and
identity probes behind it run with no gate held, so one attempt's
wedged account lookup costs its own slot rather than every slot on
the image. None of this replaces preflight: an image deleted after
the probe still fails its first job as `image-absent`, but that error
corrects the cache inside the gate, so every job claimed behind it
refuses attempt-free instead of learning the same fact again.
Upgrade the server before workers, since a cold profile carries a field
an older server refuses at the claim parse; rollback needs workers
first and any persisted worker record still carrying it rewritten or
removed. The HTCondor pool probes through its launcher and capacity
cron, described in HTCONDOR.md, but it can't make the same promise
yet: new matches skip a cold digest, while unpinned jobs already
matched when an image leaves still spend their start at the launcher
gate. A pinned manifest claim the box can't prove gives back typed
at either gate, but no submit path pins one yet, so nothing live
changes.

### When the box never delegated the controllers

Declared CPU, memory, and pids need controllers the worker's own cgroup
carries, and plenty of boxes don't delegate them to the user session.
Doctor then says `runtime-controllers-missing: podman cgroup controllers
[] lack ["cpu", "memory", "pids"]: jobs refuse`, with a rootless runtime
and the pinned image present, which makes it look like a farmd setting.
It isn't one. farmd runs as the normal user, a controller the parent
cgroup doesn't carry can't be enabled below it however the writes are
spelled, and `systemd-run -p Delegate=yes` only passes down what the
user manager already holds.

Delegation is the repair to ask for first, and doctor prints it beside
the finding. An administrator adds a drop-in such as
`/etc/systemd/system/user@.service.d/50-farmd-delegate.conf` carrying
`[Service]` and `Delegate=cpu memory pids` (plus `cpuset` where a
profile pinned itself, or `Delegate` on the unit the worker actually
runs in where that isn't the user manager), then runs
`systemctl daemon-reload`. A fresh login or a user-manager restart has
to follow, because a running session keeps the cgroup it started with
and the drop-in on its own changes no live tree. `podman info` should
then list the controllers, and an ordinary profile runs capped. A
governed worker has no second answer here: its scope is the product, so
doctor names the same repair under `governor-scope-unavailable` and the
worker refuses rather than running unboxed inside a scope that can't
cap anything.

Where nobody will make that change, an operator may name the loss in
config instead of having farmd discover it:

```json
{"slots": 1, "allowed_submitters": ["me"],
 "profiles": {"check": {"argv": ["/usr/bin/check"], "classes": ["ci"],
   "executor": {"kind": "podman", "image": "name@sha256:<64 hex>",
                "limits": "wall-timeout-only"}}}}
```

`"limits"` is `"cgroup"` by default and refuses any other spelling
(`limits-not-allowlisted`), including a partial policy that kept
whichever controllers a box happened to carry, since a profile would
then mean something different on every host. Wall-timeout-only runs the
narrowest container farmd has: ungoverned rootless Podman at network
none, named trusted submitters (`limits-trusted-submitters-required`),
one slot (`limits-wall-timeout-slots`), and no cpuset, device, identity,
delegated cgroup, unconfined seccomp or system paths, unmasked `/proc`,
Podman service, or HTCondor, each refusing by its own name at config
load and again where admission, plan, doctor, the manifest, or reaping
can see it. Docker reports no controllers to judge and a host profile
already enforces no quota, so neither takes the field. There's no
environment variable beside it and no detection that turns it on.

Be clear about what that profile gives up, because it isn't a weaker
form of the declaration. The run carries `--cgroups=disabled` and no
`--cpus`, `--memory`, `--memory-swap`, `--pids-limit`, or
`--cpuset-cpus`, and it drops the private cgroup namespace with them,
since Podman refuses `--cgroupns` beside `disabled` outright. Job code
can therefore take the whole box's CPU and memory, fork without a
process bound, and meet the host OOM killer, a wedged stop, or a
neighbour's outage instead of its declaration. `nproc` reports the
host, disk still has no quota, and there are no peaks to size the next
declaration from. One slot and trusted submitters are what keep that a
choice about one job the operator knows, rather than a farm anyone can
fill; a box that wants more width wants its controllers delegated.

What still binds is real, and it's why this isn't a host fallback. The
worker enforces the job's wall timeout by stopping the recorded
container — grace, kill, the runtime CLI's own proven group where the
CLI itself is wedged, then removal that only an inspect saying "no such
container" proves, with the slot and records held where custody can't be
proven and a successor refusing to claim over them. The server's wall
timeout and attempt grace bound a worker that dies with the job. The
read-only root, dropped capabilities, no new privileges, no network,
private PID, IPC and UTS namespaces, the two binds, and the digest pin
don't move, and a tmpfs size needs no controller, so `/tmp`, `/build`,
and the empty mounts keep their caps — though those bytes then come out
of host memory up to the cap rather than out of a declaration, and a
runaway of empty files spends slab until the host stops it. Declarations
stay required, because admission still accounts them and the advisory
thread-cap environment and every tmpfs size still derive from them;
they just don't stop anything.

Nothing about the result can be mistaken for a capped one. The
advertisement carries `"limits": "wall-timeout-only"` on that profile
before a job lands there, every attempt reason opens with
`limits=wall-timeout-only (` and the timeout that bound it, setup
failures and a cancellation before spawn included, doctor prints the
policy instead of a capabilities line claiming a quota, and the profile
manifest keys it under schema v7 and sandbox 10. An older server refuses
this worker's claim on the new advertisement field before granting it
anything, while an ordinary advertisement and `container.json` don't
move a byte, so the wire stays v4. Preflight needs a controller actually
missing, too: once an administrator delegates them, the stale opt-in
refuses as `limits-wall-timeout-unneeded` rather than running uncapped
for years, and cgroup v1 refuses either way. A disposable job on a
genuinely undelegated box still owes the live proof — the shipped tests
judge the argv, the timeout, custody, and every refusal against a fake
runtime that reports the reported shape, and doctor starts no container.

### Device profiles

A worker administrator may grant one explicit device, default empty:
`"devices": [{"path": "/dev/kvm", "access": "rw"}]` in a profile's
`executor`. That is the whole closed in-code allowlist today — exact
string, `rw` only (`m` is never offered) — and a job still names a
profile, never a device. There is no privileged or group
field: `privileged` refuses by name as an unknown field, and
the run differs from a default profile by exactly
`--device=/dev/kvm:/dev/kvm:rw`, with `--cap-drop=ALL`,
`no-new-privileges`, the read-only root, and the two binds unamended.
farmd's sealed `CONTAINERS_CONF_OVERRIDE` clears the settled lists
beside it — `devices`, `volumes`, `mounts`, `annotations`,
`cgroup_conf`, pasta options, and container `env` down to Podman's
own PATH — and it spells them `[{append=false}]` rather than empty,
because a settled list carrying `{append=true}` keeps its entries
through a later `[]`. There is no `default_capabilities` line: an
empty list there means the engine defaults get added, so
`--cap-drop=ALL` does that work and the pin doesn't claim it. Seccomp
stays the settled runtime default in this pin, ambient per box, not a
pinned builtin, unless a trusted network-none profile names
`unconfined` itself (below) — a box that settles
`seccomp_profile="unconfined"` really runs every default job
unconfined, root setup included — and settled `shm_size` and
`default_sysctls` are honoured too, with the memory cgroup still
bounding what shm can spend and the sysctls namespaced, and a plain
profile under a Podman service still trusts that
service's own settled lists, which no client pin can reach; the argv
flags at least arrive there. KVM is kernel attack surface handed to job code:
a device profile is for named trusted submitters, and that is
enforced — a worker with a device-granting profile refuses to load
with an empty or absent `allowed_submitters`
(`device-trusted-submitters-required`), so no authenticated submitter
at large can name the profile.

Only the probed shape loads: ungoverned rootless Podman at
`network: "none"`, no Podman service. Host, Docker, and oci-runner
(`device-executor-unproven`), egress or host network
(`device-network-unproven`), a governor (`device-governed-unproven`;
the governed device cgroup is unprobed), `CONTAINER_HOST`
(`device-runtime-service-unproven`: the probe snapshot reads it on
every poll, so no label is advertised and admission refuses a device
job without consuming an attempt, and `plan` and `doctor` refuse it
too; plain profiles are not refused at admission over it), and
HTCondor, where no device grant is proven yet (`device-scheduler-unproven` in `attrs`
and the wrapper), each refuse by name, with no host fallback.
Unknown, relative, wildcard, unlisted, duplicate, or wrong-access
grants refuse at config load, as does a typed `dev-kvm` label
(`device-label-typed`).

The `dev-kvm` label is generated by a host probe that opened the
device — `lstat` with no symlink followed, character device
`10:232`, `O_RDWR|O_CLOEXEC|O_NOFOLLOW`, the opened file's own identity
rechecked, `KVM_GET_API_VERSION` 12 — cached for at most 60 seconds
and invalidated by a preflight failure. Jobs that need it should
declare `--require dev-kvm`; admission still checks the claimed
profile itself, so `device-not-granted`, `device-absent`,
`device-denied`, and `device-identity-mismatch` are different named
outcomes and a forgotten label does not admit a failed probe. Each
attempt re-probes after rootless preflight, could-not-run by name
rather than a spawn without the device. Root-owned `/dev` is trusted
between that probe and `podman run`. `doctor` opens the host device
and says its limit in words: it starts no container, so in-container
use is the recorded acceptance probe (one development host, `0666`,
`ai_docs/reports/measurements/2026-12-14-farmd-kvm-rootless-probe.md`)
and the job's own assertion.
That assertion is the profile program's contract, because farmd mounts
no probe binary into a digest-pinned image: open `/dev/kvm` `O_RDWR`,
check `KVM_GET_API_VERSION == 12`, and exit nonzero with a named
message otherwise — a job that silently falls back to emulation has
defeated the label itself.

No supplementary group is granted. On the common `0660 root:kvm` box
the worker user must already be able to open the device in a way
rootless keep-id carries, or the probe refuses `device-denied`;
`--group-add keep-groups` would grant every supplementary group,
unenumerated, and is deliberately absent. A dedicated group or an
enumerated group grant is an operator decision and its own designed
field. The profile manifest (schema v7, `SANDBOX_VERSION` 10) carries
devices, capabilities, the identity, the writable root and `/build`, the
empty mounts, whether the profile is governed, the seccomp policy,
whether `/proc` is unmasked, whether system paths are unconfined,
whether the payload cgroup is delegated, and the limits policy, all
unconditionally,
so a device profile fingerprints apart from a non-device one;
sandbox 3 through 10 each changed every default fingerprint,
and nothing is wired to a cache yet. Fingerprinting the grant does
not fingerprint the host kernel, KVM, or CPU features, so cache
wiring must settle device cacheability before caching a device job.
An old farmd retains a device `container.json` as unparsable rather
than mis-reaping it.

A profile may also name `"seccomp": "unconfined"` (#3113
farmd-seccomp-field), because a tracing workload can't work under an
inherited filter and no allowlist fixes stacked seccomp. It's rootless
Podman at network none for named trusted submitters only, never beside a
device, a service, or HTCondor, and config carries no path or profile
content. The default stays `runtime-default`, emits no flag, and leaves
settled containers.conf owning the filter, which doctor says in words.

`"unmask_proc": true` rides on the same terms and adds only
`--security-opt unmask=/proc/*`; a disposable container proved masked
proc denies the nested mount as too revealing while this grant allows
it, with sysfs still denied. `"systempaths_unconfined": true` is that next grant on
the same terms, except an identity refuses beside it until that combination
is probed. Fresh sysfs mounted on the validate host; masked paths such as
/proc/keys become readable, and artifacts carry reads back, so named trusted
submitters are the boundary. Governed isn't required. Beside systempaths,
unmask may add nothing, so write systempaths alone unless a probe shows
otherwise. The seccomp shape itself is still unproven live until its
disposable probe runs both ways: the default must fail the
inherited-filter check, and unconfined must pass it.

"delegated_cgroup": true` is the last of these grants, and it's
governed-only. A prestart hook widens Podman's payload cgroup before
job code, so nested code can create case cgroups of its own and move
processes between them; an annotation only this grant emits gates the
hook, and the hook refuses unless the payload it resolves sits
strictly inside the leaf farmd planned for this attempt. Widening
alone wasn't enough, because the cgroup mount Podman leaves in the box
is read-only and a wrapper that mounted a fresh one from a nested user
namespace lost the job uid to mapped root. The hook therefore forks a
child that opens the container's user, mount, and cgroup namespaces
before joining any of them — after `setns` into the user namespace,
`/proc/<pid>` stops being ours — fresh-mounts cgroup2, and binds it
over `/sys/fs/cgroup` before job code starts (#3120
farmd-cgroup-mount). The temporary mount never outlives that judgment,
and any failure refuses the attempt rather than running it
undelegated, naming the step that refused. Config load,
admission, plan, doctor, manifest validation, and recorded reaping
all require the same shape: rootless Podman at network none, governed,
named trusted submitters, no identity or device, no Podman service,
and unconfined seccomp and systempaths beside it. The siblings stay
required even though the hook does the mounting now, because that's
the shape that was probed and nobody has re-probed delegation without
them; dropping a grant on the strength of an argument would promise
nesting that hasn't been shown to work.
HTCondor refuses the grant by name in its attributes and its wrapper.

The price is worth saying plainly. The hook makes the payload
directory and its `cgroup.procs` and `cgroup.subtree_control` mode
777, because chown and ACLs returned Invalid argument in the probe
and a bind mount couldn't translate pids; the job root above it is
mode 700, read back at creation, and that ancestry is what keeps
other local users away. A keep-id payload also owns its cgroup files,
so trusted code can rewrite the payload's own memory, pids, and CPU
limits up to the job root's caps, not just create children. The root
declaration still holds, since the payload can't exceed what the job
declared, but the 128 MiB runtime reserve and the profile's pids
limit become advisory for that job. Custody doesn't change: the
payload stays under the root, so freeze, `cgroup.kill`, and tree
removal already cover whatever nested code creates. Farmd exports no
delegated-cgroup environment, either; the job finds its cgroup at
`/sys/fs/cgroup`, where the hook mounted it, and it runs as itself
with no wrapper.

A disposable container proved the fresh-mount shape — job uid
preserved, a case cgroup created, a process migrated — and an earlier
disposable proof did the same for delegation through a hand-built
hook. Neither ran this code on a deployed worker, and that distinction
is why a live governed validate job with Nextest cgroups as the job
uid still owes proof, with #3120 farmd-cgroup-mount staying open for
it. What the shipped path has today is the pin rendered and read back
through the trampoline, the hook JSON and annotation pinned, the
hook's boundary judged case by case, and every refusal named; the
mount child itself isn't unit-testable as written.

### Subordinate identity profiles

A package build expects root setup over a full ID mapping and then an
unprivileged builder, and today's keep-id container can't give it
either half: the root filesystem is read-only, `/build` isn't writable,
and a wrapper that nests its own namespace to bind one ends up root in
a namespace where only one ID exists. Configure rejects root, system
groups answer `EINVAL`, and fakeroot never runs. A governed profile
can instead name the whole contract in its `executor`:

```json
{"kind": "podman", "image": "name@sha256:<64 hex>", "pids": 8128,
 "identity": {"size": 65536, "uid": 0, "gid": 0},
 "capabilities": ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL",
                  "SETGID", "SETUID"],
 "build_mount": true, "writable_rootfs": true}
```

`identity` is absent by default, and absent means the keep-id
container at the worker's own ID. Its record didn't move at all, and
neither did Docker or host argv. Default Podman argv did move once,
in this release, because the isolation flags above belong on every
Podman job rather than only on the one that made a planted host PID
namespace worth worrying about; `SANDBOX_VERSION` 3 paid for that move,
4 paid for `/build` leaving the FUSE bind below and 5 for its cap moving
below the payload, neither moving default argv again, and the device
test pins the exact vector. Present, farmd
derives `--uidmap=0:1:<size>
--gidmap=0:1:<size> --user=<uid>:<gid>` itself and accepts no mapping
string, so gaps and host references aren't config anyone can write.
`size` defaults to 65536 and may not exceed it; both IDs stay below it.
The worker's own ID isn't mapped, which is the point — container root
is the first subordinate ID, per-user kernel accounting belongs to the
build rather than to a busy host account, and the image's system groups
exist inside. Root setup then creates the builder account and the build
drops to it with `setpriv`; a build that stays root because its recipe
lists no fakeroot is the job's recorded decision, not farmd's.

`capabilities` is default-empty and closed in code to the seven above,
which are what root setup needs to own the build tree, keep set-id bits
on files it installs, and drop to the builder. farmd emits them sorted
after the unchanged `--cap-drop=ALL`, and that drop is the whole
answer to settled `default_capabilities`, since an empty pin line
there would mean the engine defaults rather than none. `SYS_ADMIN`, `MKNOD`,
`SETFCAP`, `SETPCAP`, and the `NET_*` family aren't on the list, and
neither is any privileged flag. A capability needs a root identity,
because one that may not survive `exec` for a non-root start is a field
that silently does nothing. Leaving `SETPCAP` out has a cost the
contract states instead of papering over. Nothing inside the
container can drop the bounding set without it, and the disposable
proof measured `setpriv --bounding-set=-all` exiting 0 while changing
nothing, so a builder dropped from root keeps the granted capabilities
in `CapBnd` beside empty effective and permitted sets under
NoNewPrivs. That's the contract: farmd won't grow the list to make a
cleaner sentence true, and a wrapper shouldn't assert an empty
bounding set it can't get. The honest caveat runs the other way as
well: job code can already unshare a child namespace and hold
`SYS_ADMIN` over that, so the exposure here is the bind mounts, the
FUSE daemon serving them, and kernel surface — not host root, since a
capability in a user namespace governs resources that namespace owns.

`build_mount` gives each attempt a fresh kernel tmpfs at `/build`:
`--tmpfs=/build:rw,nosuid,nodev,mode=1777,size=<payload minus reserve>`,
with no `noexec` and no source, options, size, or reserve in config.
It started as a
bind of `/work/build`, and the disposable proof is why it isn't one any
more. Governed `/work` is FUSE-served ext4 mounted with
`fakeroot,allow_other`, and that stack records ownership, modes, and
ACL entries correctly without enforcing any of them. The builder read
root's 600 file and one under a 700 directory, overwrote and deleted a
444, and chowned and chmodded root's files; default ACLs read back but
new files didn't inherit them, and a setgid directory's new file came
out gid 65534. Ownership signatures would clear on that filesystem,
while permission and ACL tests would fail for a farmd provision reason
nobody could attribute from the log. `/work` permissions still aren't
a boundary, and doctor says so, but the build itself now runs where
the kernel does enforce them. The governed rerun confirmed that
where it matters: the builder couldn't read root's 600 file, ACL
inheritance held on `/build` and not on `/work`, and the tmpfs was
empty again on the second attempt.

The ceiling sits a third below the payload memory, and that third is
the heap-and-init reserve. The ceiling started at the whole payload,
on the reasoning that a build tree is the job's main allocation, and
the governed rerun showed what that buys: a job couldn't reach ENOSPC
on `/build` at all, because tmpfs pages charge the payload cgroup and
processes need memory too, so the OOM killer arrived first with no
heap at all and again beside a 64 MiB heap, and init died with the
build both times. A wrapper could volunteer its build child through
`oom_score_adj`, but the cgroup stayed full of tmpfs and the evidence
phase died partway anyway. Farmd therefore keeps back a third of the
payload, and at least 128 MiB of it.

A third, rather than the empty mounts' half or a quarter, comes from
what rides in the reserve. Kernel slab for the tree doesn't come out
of the tmpfs size — about 80 MB beside 87,296 files of 4 KiB in a
341 MiB tmpfs, some 22% of the cap — so a quarter would leave almost
nothing for heap past a many-small-files tree, while half makes every
declaration twice its tree. At a third the slab of a tree that fills
the size in single pages takes about 15% of the payload, and heap,
init, and the evidence phase share the rest, with larger files
handing slab room back. The floor exists because init and evidence
don't scale down: bare init measured about 10–12 MiB, and a real
wrapper adds Python probes and shims, tar, and gzip on top of a tree
that stays full.

Inodes don't get a count beside the size, and that's Podman's answer
rather than a choice. Empty files OOM'd a 512 MiB cgroup under a 256
MiB tmpfs with 132 million inodes on offer, where one inode per page
stopped the same leg at a clean ENOSPC, but Podman refuses
`nr_inodes` as an unknown mount option on `--tmpfs` and on
`--mount type=tmpfs` alike. Doctor says so in words: the reserve
covers the slab of a build-shaped tree, and a runaway that creates
empty files without bound spends slab until the cgroup stops it.

Payload memory is the declaration itself ungoverned, or the
declaration minus the 128 MiB runtime reserve governed, so declare
for both halves of the contract: the tree has to fit the payload
minus the reserve, two thirds of it once past the floor, and
everything else unreclaimable — heap, init, slab,
and the bytes in `/tmp`, `/test`, and the other tmpfs mounts, all in
the same cgroup — has to stay inside the reserve. A leg that does
that meets a clean ENOSPC on a full tree with its evidence intact. A
heap that outgrows the reserve can still meet the OOM killer first,
which no cap can prevent, so a wrapper's `oom_score_adj` volunteering
stays worthwhile. Raise the memory declaration, not the disk. A
payload that would leave under 32 MiB of build refuses by name as
`build-mount-memory-under-reserve` in admission, where the server can
requeue it for a worker it fits, and again in `plan` as
could-not-run; farmd doesn't trim the reserve to make a small
declaration plan. There's no reserve field to tune, either. The
profile is shared across legs whose heaps differ, so a knob would be
a second declaration nobody keys, while the derived size already
follows from the memory the job manifest keys and whether the profile
is governed. The formula is `SANDBOX_VERSION`'s to carry, and it's why
the recipe is 5: sandbox 4 had already landed with the whole-payload
cap when the rerun moved it, and the next change to the formula bumps
the constant again, since a job can read the statfs it produces.
Mode 1777 lets a keep-id job write there at all, while root setup
under an identity should chown and chmod it before the drop. Nothing
aliases the bytes under `/work`, so `nosuid,nodev` is real, and they
die with the container: evidence, logs, and packages have to reach
`/work` before exit, and retention keeps no build tree. The image
should carry a real `/build` directory, although Podman created a
missing mountpoint under a read-only root in the scratch check.

`writable_rootfs` names `--read-only=false` so setup can write the
image tree, rather than merely omitting `--read-only` and letting a
settled `read_only=true` decide, and it needs an identity. Its overlay
layer sits in the image store, outside the governed disk declaration,
which doctor says in words rather than letting the declaration look
like a bound it isn't. A job can fill that store whatever disk it
declared, so a standing worker wants a quota farmd hasn't proven yet,
or an explicit operator decision with the store on its own filesystem.

Only one shape loads. An identity is governed rootless Podman at
network none, for named trusted submitters
(`identity-trusted-submitters-required`), because an unmapped worker
can't reach outputs or residue a host work directory would hold, while
an ext4 image is deleted whole whatever ownership is inside it. Host,
Docker, and oci-runner, egress or host network, an ungoverned worker, a
device beside it, HTCondor in `attrs` and the wrapper, and
`CONTAINER_HOST` each refuse by name, with no fallback to keep-id.
`/build` alone is wider — Podman at any network, governed or not —
since a tmpfs carries no host bytes and no device. HTCondor still
refuses it in both surfaces, because nobody has proven it in that
wrapper.

The host gets a probe rather than a hope, and the probe has two
halves. The poll loop's cached snapshot reads `/etc/subuid` and
`/etc/subgid`, bounded, before it claims anything, so admission
refuses a box that can't cover the size without burning an attempt
(`identity-subordinate-range`) and no NSS lookup ever happens under
the accounting lock. Ranges one worker holds may not overlap each
other, by name or by number, since summing a duplicate twice would
pass a box `newuidmap` then refuses. Ranges held only in a directory
service aren't read, and the refusal says so.

The second half is the worker's `TMPDIR`, which the disposable proof
found the hard way. Podman creates an intermediate mountpoint under
`TMPDIR` — `/tmp` where that's unset or empty — and crun opens it
after entering the subordinate namespace, where the worker isn't
mapped and `DAC_OVERRIDE` doesn't help with an unmapped inode. With
`TMPDIR` under a mode-700 ancestor, every identity variant died in
crun with `Permission denied` while keep-id passed, and the worker
reported that exit as the job's failure. Farmd now requires an
absolute directory the worker can write, with other-execute on its
whole resolved ancestry, so a symlink doesn't launder a private
ancestor and the refusal names the first directory the kernel would
meet (`identity-tmpdir-ancestry`). A standing systemd worker with
`TMPDIR` unset wouldn't have hit this, but a worker started from a
private scratch root would, and that's a shape requirement rather
than something a job wrapper should paper over. The check is
deliberately not a DAC evaluation: it doesn't read ACLs or work out
which subordinate ID container root lands on, so a directory an ACL
would have opened still refuses, with the remedy in the message.
An LSM policy or a FUSE mount without `allow_other` can still refuse
a path whose modes look open, since doctor reads modes on the host
and starts no container.

Each attempt rechecks both halves, so ranges removed in between or
an ancestor closed since admission are could-not-run by name, never a
Podman or crun exit reported as the job's failure, and that refusal
invalidates the cached snapshot. Plain profiles aren't probed at all,
so a private `TMPDIR` doesn't touch keep-id. Doctor prints the
mapping, the totals, and the temp directory it probed, exits nonzero
where either half refuses, and states the FUSE and bounding-set
caveats above beside them. The mapping inside a container stays the
recorded acceptance probe and the job's own assertion: print `id`
and both maps, check the builder isn't root, and exit nonzero by name
otherwise. Outputs owned by root, a system user, and the builder all
collected in the proof, at 644 and 600 alike, because `/work` is the
worker's own FUSE mount; farmd doesn't chown anything back. An old
farmd retains an identity `container.json` as unparsable, the device
record's behaviour.

A fresh procfs can't be mounted in a nested PID namespace under
Podman's default `/proc`, because the masked and read-only overmounts mean the existing procfs
isn't fully visible, and `subset=pid`, a different target, and
`--mount-proc` all refused in the proof. A scratch check found that
`--security-opt unmask=/proc/*` does fix procfs for keep-id and
identity alike, while sysfs stays denied even under `unmask=ALL`.
Unmasking isn't free, though: a keep-id job could then read the
worker's `/proc/keys` metadata, interrupts, and ACPI tree, although
kcore and timer_list stayed unreadable and sysrq and the sysctls the
check opened for writing still refused. An outer
`proc-opts=subset=pid` also allows a nested mount, but it takes
cpuinfo and meminfo away from the outer job and the nested full
procfs exposes the same keys. `"unmask_proc": true` (#3113, above) is
therefore the closed, opt-in decision that names that exposure —
trusted submitters at network none, never a default and never behind
another field — rather than a wrapper workaround, and a disposable
container has since proved the masked mount refuses where the grant
mounts fresh proc, sysfs still denied. `"systempaths_unconfined": true` is that next grant on
the same terms except that an identity refuses beside it until that
combination is probed: fresh sysfs mounted on the validate host, and a
second host's keep-id container found /proc/keys readable while kcore,
timer_list, sysrq-trigger and firmware still refused and sysrq and
hostname writes were denied. The flag drops the masked and read-only
system paths together, and artifacts carry whatever a job read back, so
named trusted submitters are the boundary.

### Empty mounts

Some test graphs won't accept a working directory anywhere but one
literal path. They assert that the path is `/test`, that it's an empty
tmpfs when the guest starts, and that a marker file can be created
there, and they refuse a repointed variable outright rather than
running a quietly different environment from the one that was
validated. An empty directory under `/work` doesn't satisfy any of
that, and baking one into the image doesn't either, because the root
is read-only and a few tests write to the outer `/test` directly. So a
Podman profile can name the mount, and farmd gives each attempt a
fresh one:

```json
{"kind": "podman", "image": "name@sha256:<64 hex>",
 "empty_mounts": ["/test"]}
```

`empty_mounts` is default-empty, and `"/test"` is the whole closed
in-code allowlist today. Config carries no source, no options, and no
size; the entry in code fixes the one flag farmd emits per mount,
sorted so config order can't change argv:

```text
--tmpfs=/test:rw,nosuid,nodev,mode=1777,size=<payload memory / 2>
```

The mount isn't `noexec`, unlike `/tmp` and `/run`, because a test
working directory is where programs get compiled and run, and the
tests that skip a per-run namespace mount do that in the outer
directory. Mode 1777 lets parallel steps under different mapped IDs
share it without owning each other's files. The size is a ceiling
rather than a reservation, since tmpfs pages already charge against
the payload cgroup, and payload memory is the declaration itself
ungoverned or the declaration minus the runtime reserve governed.
Deriving it keeps it out of config, and the job manifest already keys
the memory figure, so the size a job reads from statfs isn't an
undeclared input. The cost is worth stating plainly, and doctor does:
those bytes come out of declared memory, not declared disk. A job that
fills `/test` is spending its memory declaration, and nobody should
raise its disk hoping to help.

A tmpfs beats binding a subdirectory of `/work`, for the reason
`/build` is one too. Governed
`/work` is a FUSE-served ext4 image mounted with fakeroot, and the
outer `/test` is exactly where a test checks chown, set-id bits, and
ctime, so putting those checks on a filesystem that records
permissions without enforcing them is asking for a failure nobody can
attribute. A
bind would also alias the same bytes under `/work`, spend the declared
disk on residue retention then keeps, and need farmd to refuse a
directory the input bundle might have staged. The tmpfs has no alias,
starts empty by construction, and disappears with the container. One
boundary stays explicit, because `/results` sits right next to `/test`
in the routes this copies: results have to persist back into `/work`,
so an empty tmpfs is the wrong tool for them and this field shouldn't
grow a second meaning to cover them. A literal `/results`, if a job
needs one, is a bind decision of its own.

Exact strings only, and nothing is normalised. `/etc`, `/work`,
`/checkout`, `/proc`, `/results`, a nested `/test/nested`, and
spellings like `/test/` or `/test/../test` all refuse as
`empty-mount-not-allowlisted` at config load, a duplicate refuses as
`empty-mount-duplicate`, and an over-long list as
`empty-mount-too-many`; `plan` rechecks the same shared validation, so
no construction path grants one by accident. Only Podman may carry
one (`empty-mount-executor-unproven`), since a host grant would mean
mounting over the host's own `/test` and Docker and the OCI runner
haven't proven the shape. The network, the governor, a Podman service,
and an empty `allowed_submitters` don't narrow it further, because the
mount carries no host bytes and no device. HTCondor refuses a profile
that names one in both `attrs` and the wrapper
(`empty-mount-scheduler-unproven`), and a recorded container with an
invalid mount is a record farmd couldn't have written, so reaping
retains it instead of trusting it. An old farmd retains a new record
as unparsable, the device record's behaviour, while a default
profile's argv and `container.json` didn't move at all.

The profile manifest carries the field unconditionally, empty
included, and schema v3 absorbed it in sandbox 3 because it folded in
before that landed. `/build` moving to kernel tmpfs came after, and its
reserve after that, and a named seccomp policy after that, none of
which moved the encoding; unmasking `/proc`, unconfining system
paths, delegating the cgroup, and the limits policy each did, which
is why the schema is v7 and the recipe is sandbox 10 now.
Their
descriptions name the empty mounts now, and the golden vectors were
recomputed with the independent encoder. A job with `/test` observes a
different filesystem from one without it, so it can't inherit that
job's result.

Two things still belong to the image and the job rather than to farmd.
The image should carry a real, empty `/test` directory as the
mountpoint, neither a symlink nor a declared volume; Podman created a
missing tmpfs mountpoint under a read-only root in a scratch check, but
baking the directory means a missing executor flag fails as
a plain read-only error instead of as a mystery. Farmd doesn't set any
environment variable for the mount, either, since that's the job's
contract. The wrapper should export whatever its graph expects and
assert the mount first — `/test` is a directory, it's empty, mountinfo
shows tmpfs without `noexec` — so a profile that lost the field fails
by name at the start instead of turning into a few hundred cell
failures. Doctor starts no container, so its line says what the
profile names and which ledger the bytes come out of, without claiming
in-container use.

An ungoverned host attempt on the reference worker has the same
successor shape, because a parent-death signal is not custody: it
binds the group leader alone and `fork` clears it, so any payload
whose argv[0] forks — a shell, a launcher, a build tool — would
orphan its tree when the worker is killed. The trampoline writes
`host-group.json` itself (boot id, pgid, the leader's start ticks, a
random token), fsynced, before it execs the payload, and puts the
token in the payload's `FARMD_HOST_CUSTODY` environment — in no argv,
an identifier that grants nothing, not a credential; a record it
cannot write means the payload never runs. A successor on the same
state directory settles every record before claiming. Another boot's,
an empty or zombie-only group, and a leader present with other start
ticks (the pgid reused whole) are deleted without signalling
anything. A populated group is signalled only when proven this
attempt's — the leader's ticks match, or a live member's
`/proc/<pid>/environ` carries the token, which the kernel exposes
only to the same uid and which covers in-group members that scrubbed
their environment — then `SIGKILL` until no non-zombie member
remains, bounded. A corrupt, ambiguous (leader dead, no token), or
unkillable record is `host-custody-unproven`: the successor refuses
to claim by name, nothing unproven is signalled, and retention never
prunes the record. The live worker deletes it only once the group is
proven gone, on natural exit, cancel, timeout, and fencing alike.
No host record rides beside another custody: a governed job's is its
cgroup (plus the container record for a governed Podman attempt,
below) and an ungoverned container's its record, so none of those
carries a host record or token.

## State and scheduling

Under the state root, one collection per directory: `jobs/<id>.json`,
`blobs/<sha256>`, `logs/<id>.log`, `workers/<id>.json`, `tokens/<id>.json`,
`staging/` for in-flight blobs, plus the locks and identity. Records publish by exclusive write-temp, fsync, rename,
directory fsync, and are revalidated semantically (schema, ids, state and
attempt shape, outputs, object ids, duplicates) at state load, worker
claim, and client collect — not merely parsed — and again before every
record the server itself saves, so a bad exit code, control character, or
duplicate output is refused at the write boundary instead of bricking the
next load. Connections are read concurrently under overall deadlines,
authenticated and capped per verb from the header before any body or blob,
then each verb is one locked transaction under a file lock `handle` itself
takes (mint too), re-authenticating under it, over records reloaded from
disk. Pools are separate: 128 pre-auth connections on a short deadline
(excess shed at once), then lease verbs (renew/report), other small
verbs, and bulk connections — downloads included, permits held through
the response — bounded in holders plus waiters (32+32, 32+32, and 2+6;
excess shed as `busy`, and thread-spawn failure sheds one socket, never
the accept loop), so an authenticated renewal does not queue behind a
transfer and no class parks unbounded threads. That is not a
denial-of-service proof: a persistent local flooder can still refill the
pre-auth pool, and record reloads, GC/quota directory scans, and log
chunks of at most 1 MiB still happen inside the transaction. Bundle and
artifact bytes are staged and fsynced outside the lock and published by
rename; downloads are authorised and opened inside it and read after
it, so a reclaim unlink cannot lose them. Clients
carry one overall deadline per request (lease-sized for worker renewals
and reports, the setup bound for a bundle fetch) and per-verb response
caps, and refuse any non-loopback or DNS `--server`.
Restart recovery is reading the records back:
queued jobs stay queued, running jobs live or expire by their leases.

Submission is idempotent on (submitter, key): a repeat returns the existing
job, a different body refuses as `idempotency-conflict`. If workers are
registered and none could ever fit a submission statically, submit refuses
as `no-worker-can-fit` with the numbers; with none registered it queues and
says so. Eligibility is profile and class present, labels a superset,
resources within advertised free capacity, exclusive only on an empty
worker. Jobs go by priority, and each protection bound of waiting
adds 50 to a foreground job's priority, unless that is negative. A job older than the protection
bound, or of priority 200 and more, is protected: when
no worker has room for it, one is reserved, the one that lacks the smallest
share of what the job needs, and drains instead of taking small work
forever. A job of higher priority, one with a better place in the line, and
one whose time limit ends before that room can be free still start there, and every
other worker goes on taking work. A job of priority 900 or more is a gate: it stands
before every job below 900 however old, and only a higher priority or an earlier gate
passes it. Worker records older than the
staleness bound govern neither submit refusal nor explanations, and an
advertisement must be internally consistent and is bounded by the server's
own running attempts. A reference worker may also advertise a manifest claim for a container profile — hermetic mode, leased false, fingerprint, and observed image digest together — but it is a claim nothing matches on yet. An HTCondor launcher publishes the same claim through its capacity cron, where the parser believes only the foreground partitionable ad, and a missing, stale, or static-ad-drifted fact advertises no claim without vetoing ordinary work, so a profile, label, tier, or governor edit wants a template reinstall before claims return. The attempt accounting a claim will need exists ahead of it: a typed giveback in the wrapper result resubmits a foreground job without spending an attempt, holding only the refusing node until it republishes its manifest fact or a capped backoff passes, while an ordinary could-not-run still spends one. The envelope can now carry the whole expected claim — mode, leased, fingerprint, and image digest together — and the launcher re-derives it before displacing anything while the wrapper, which is the authority, does it again from its own single config load just before the plan, so only a mismatch earns that giveback and a veto beside a claim the box still proves keeps its ordinary price; no submit path pins a claim and no requirement renders one, so the field stays dark outside a hand-written disposable record. Upgrade the server before workers, because the field appears automatically and an older server refuses the claim parse; rollback needs workers first and every persisted worker record still carrying a claim rewritten or removed, since an older server won't read a record carrying the claim. Otherwise jobs order by
submission time minus class credit, then sequence. The quotas above are
real but coarse: no per-submitter bytes or usage accounting, and the
queued count is checked at submit, so requeues can pass it.

## Leases, logs, artifacts, failure

A claim is a renewable lease with a fencing generation, renewed through
setup, run, and collection, with fencing and cancellation rechecked
immediately before spawn; the server clock
decides expiry. Expiry is not proof of death, so logs, uploads, and reports
are accepted only from the current generation, and a stale one is refused
as `stale-generation` and recorded on the job. An expired lease requeues
while attempts remain, else ends `could_not_run` with the history; under a
cancellation tombstone it aborts instead. A local admission refusal — the
worker vetoed, full, or shed between advertise and admission — ran
nothing, so it requeues without consuming an attempt (only the newest
refusal is kept, its generation still fencing). Setup or checkout verification
failure is a could-not-run attempt, never a test failure; a nonzero exit is
`failed`; a timeout stops the job's own proven process group or recorded container and fails naming the timeout, not retried. Cancelling a
queued job ends it `cancelled`; a running worker learns on renewal, stops
its group or recorded container, and reports `aborted` with proof of what was signalled.

Use `farmd hold --job ID` to keep a queued job out of admission. Queue
and status show a manual hold as `waiting`. Use `farmd release --job ID`
to make the job eligible again and `farmd reorder --job ID --priority 50`
to raise its scheduling priority while queued or held. Append the same
connection options you use for `queue`. Submitters control their own jobs
and administrators can control any job. A hold keeps the job's ID, age,
attempts, and queue quota reservation. A held job can also be cancelled.

Priority is a signed 32-bit integer and higher values come first. The
reference scheduler defaults to zero and compares priority within the
existing aged-job protection and foreground/background tiers. Equal
priorities retain the normal class credits and submission ordering.
HTCondor applies priority within a schedd owner and starts each job at
its class priority (CI 20, benchmark 10, batch 0, background -10). A
reorder survives the new cluster a giveback creates, and releasing a
manual hold doesn't free a node a giveback is still holding off.

On a worker with no `governor`, jobs submitted with `--placement background`
run in a lane of their own, through the OCI runner when its `placements`
include `background`. They hold none of the foreground `slots` or CPU, so
foreground jobs run beside them. `background_jobs` sets how many run at once
(default 1, 0 turns the lane off) and `background_memory_bytes` how much
memory they may declare together (default half of `memory_bytes`). Each gets
every CPU the worker offers, at `nice 19` in an idle cgroup, whatever it
declared. Memory is still shared: a foreground job waits if the background
job leaves too little. An exclusive job waits until nothing else runs.

The child's log is drained into a local file capped at the server cap plus
one byte (the rest discarded as it arrives), with bounded drain shutdown
after the attempt ends, and appends in chunks by expected offset, with an
explicit truncation marker; a wrong offset refuses, and a failed final
log push fails the job rather than succeeding on an incomplete log.
Reports retry transient failures with the lease renewed between attempts.
The worker keeps the newest 20 finished attempt directories — a governed
worker also inside the configured disk left over by running declarations
and the whole bundle-cache quota, so retained images cannot far exceed it. Artifacts are size-checked from metadata before any read. Git
runs with no operator environment or config, under the setup bound. The server log is the current or last
attempt's — a fresh claim resets log and artifacts, while attempt history
keeps the reasons. Declared outputs that exist upload individually under
the total cap; missing ones are named in the record. Undeclared files stay
on the worker.

### What a governed attempt cost

A governed attempt whose payload spawned may carry `peaks` in the
record `status` prints and `collect` writes as `job.json`, at
`attempts[].peaks`. It's there for sizing the next declaration from
what the last one actually used, and unlike the setup timings below
it's structured:

- `memory_bytes` and `pids` are the kernel's `memory.peak` and
  `pids.peak` high-water marks; `cpu_usec` is `cpu.stat`'s
  `usage_usec`, cumulative CPU rather than a peak.
- The worker reads them from the job cgroup root when custody settles,
  before the final log push, collection, and uploads, so artifact size
  doesn't move the numbers. The root is still shared, though: the
  storage daemon and runtime count beside the payload, and memory
  includes page cache, so treat the figures as the attempt's cost
  rather than the payload's alone.
- Each counter appears only where the kernel offers it and it parses.
  A missing counter is absent, never zero, and it doesn't cost the
  others.
- Only `succeeded`, `failed`, and `aborted` attempts carry peaks, and
  only when a payload spawned. Admission refusals, disk, preparation,
  planning, and spawn failures, cancellation before spawn, a lost
  lease, ungoverned and HTCondor attempts, and old records have no
  field at all. A cancellation that lands after the run keeps the
  numbers the run really produced.

The server bounds every counter before it stores one, since a worker
can lie about an outcome but sizing shouldn't inherit absurd numbers.
Where custody couldn't be proven gone, the record is final even though
the cgroup can still grow behind it; the reason names that case. No
live governed job has returned these yet — the parser, the wire, and
the record are tested, and the cgroup read itself waits on the same
disposable proof as the rest of this cut.

### Setup timings and the opt-in bundle cache

Every attempt whose input setup ran carries one bounded suffix in its terminal
reason, success and setup failure alike: `setup cache=hit bytes=103365796
fetch=0ms hash=..ms clone=..ms checkout=..ms verify=..ms`, where the cache
word is `none`, `off`, `hit`, `miss`, or `bypass`, `fetch` includes any
single-flight wait for a concurrent attempt fetching the same bundle, and
`hash` is every SHA-256 pass setup made. The same figures also ride as
bounded `attempts[].timings`, with run and collection absent until those
phases happen, and refusals keep none. HTCondor attempts carry the same
shape from the wrapper, except that `fetch` is reading the bundle
HTCondor already transferred and the cache word is always `off` for one,
since an execute node has no bundle cache and the transfer itself stays
unmeasured. Timings are always on, so a worker with the cache off is
the baseline and flipping one config key on the same binary is the
comparison; clone is usually the larger phase, and no checkout or bare
cache exists yet.

`bundle_cache_bytes` (default 0 = off, at most `disk_bytes`) is a
pull-worker-only, quota-bounded cache at `state_dir/bundles/<sha256>`, its
own private subdirectory, keyed by content hash alone. Off is the old path
exactly: every attempt fetches into its attempt directory and no `bundles/`
is created. On, concurrent attempts wanting one bundle fetch it once (a
leader's failure is not inherited); every hit is stream-rehashed whole
against the record before cloning directly from the cache, with no attempt
copy; a corrupt, linked, oversize, or unreadable entry is dropped and
refetched rather than failing the job, while fetched bytes keep the hard
`bundle-hash-mismatch`. Eviction is oldest-used-first on publish and at
worker start only, bounded by quota and entry count, skipping entries an
attempt is verifying or cloning from; a bundle over the quota, or one pins
or damage leave no room for, bypasses to the attempt file. Admission and
advertisement are unchanged — a cache never makes a declared job unfit, so
running declarations may still fill `disk_bytes` beside it — but governed
retention reserves the whole quota, and checkouts and running setup are
still outside job disk declarations. `doctor --config` names the quota.
Single-flight and pins are in-process: do not share one `state_dir` between
workers, which already race retention and custody reap.

The real change is retention: **plaintext bundles persist in
`state_dir/bundles/` past attempt retention, bounded by quota, not time**
(no TTL). The default-off quota is the operator's consent; to purge, stop
the worker and delete that directory. One shared cache is safe across
submitters because a job only reaches a worker when its submitter uploaded
those exact bytes or already owned a job naming the hash, so a hit discloses
no content the submitter did not possess; the residual leak is timing —
`cache=hit` in your own job's reason says someone ran that bundle on that
worker recently, accepted in the trusted tiers. Cached hashes are never
advertised to the server or scheduler, which would be an existence oracle.
Trusted pull worker only: container jobs mount exactly `/work` and
`/checkout:ro` and cannot reach the cache; host profiles are trusted
same-uid code that can already read the whole state directory, so
rehash-on-hit catches corruption and accidents, not an active same-uid
payload (verify-then-clone by path is TOCTOU against one); HTCondor execute
nodes and any untrusted-donor tier get no cache. A hit skips `get-blob`'s
fenced check but grants no authority — the lease is re-renewed immediately
before spawn, so a stale or cancelled attempt may clone but runs nothing.
The hardened Git invocation and HEAD/tree/cleanliness verification are the
same on every attempt, and nothing cached is executed or read as config.
Fetch is still one in-memory blob with no streaming or resume, and there is
no scheduler affinity for warm workers.

## Governor, fractional CPU, disk, and network

CPU is millicores everywhere admission decides: a job declares
`cpu_millicores` (500 is half a core; `--cpu-millicores`, old whole-core
records mean `cpus * 1000`), a worker may configure `cpu_millicores`, and
container `--cpus` carries the fraction.

Quota is not width: under `cpu.max` alone affinity reports the host
(measured at the test host's full width under a 1.5-core quota; summary in OSS_HANDOFF.md, which links the dated report), so tools that size themselves that way
spawn host-many threads. **A cpuset is opt-in, default off.** By
default an enforced job — a container, or a governed host job — gets
the quota plus thread-cap environment derived from its shape,
`ceil(millicores / 1000)` (500 millicores one, 1500 two), and the
scheduler stays free to put it on whichever CPUs are idle:
`OMP_NUM_THREADS`, `OPENBLAS_NUM_THREADS`, `MKL_NUM_THREADS`,
`BLIS_NUM_THREADS`, `NUMEXPR_NUM_THREADS`, `NUMBA_NUM_THREADS`,
`RAYON_NUM_THREADS`, `TOKIO_WORKER_THREADS`, `CARGO_BUILD_JOBS`,
`RUST_TEST_THREADS`, `NEXTEST_TEST_THREADS`,
`CMAKE_BUILD_PARALLEL_LEVEL`, `GOMAXPROCS`, `JULIA_NUM_THREADS`,
`POLARS_MAX_THREADS`, `PYTEST_XDIST_AUTO_NUM_WORKERS`,
`TF_NUM_INTRAOP_THREADS`, `TF_NUM_INTEROP_THREADS`, and `MAKEFLAGS`
as `-j<width>`. They replace whatever the worker or image carried
(`MAKEFLAGS` replaced, not merged), and they are advisory: an
explicit flag in the profile argv or the payload re-exporting a
variable wins, I/O pools such as `UV_THREADPOOL_SIZE` are not CPU
width and are left alone, and a tool that reads none of them still
sees the host affinity. **`nproc` may show the host** — GNU `nproc`
honours `OMP_NUM_THREADS` (measured 2 below), but `nproc --all`,
`sched_getaffinity`, and any probe that ignores the environment do
not. An ungoverned host profile enforces no quota either, so it
gets no caps and its environment stays the worker's own.

A profile that needs the visible width itself — a benchmark, a tool
that only probes affinity — sets `"cpuset": true` beside its `argv`,
`classes`, and `executor`, and also gets that many distinct CPUs, as
`--cpuset-cpus` or the job cgroup's `cpuset.cpus` (effective set
read back; payload, nested delegated runs, and storage daemon share
it), quota and thread caps unchanged. Only an enforced profile can
honour it: `cpuset: true` on an ungoverned host or `oci-runner`
profile refuses the config as `cpuset-unenforceable`. One allocator
per worker decides the opt-in sets at admission under the accounting
lock, from the worker's affinity narrowed by its cgroup's effective
cpuset — the allowed pool, not the configured core count, which is a
millicore quota — and a set is held until the accounting is released,
unproven custody included; an unpinned job holds and reserves none.
Unheld CPUs win first, so pinned sets are disjoint whenever the pool
has room at admission; past that a job shares the least-loaded CPUs
(holders' millicores spread over their sets) rather than refusing
work the quota fits, and a declaration wider than the pool takes the
whole pool. Measured in a real container at 1500 millicores: default
`cpu.max` `150000 100000`, `cpuset.cpus` empty with effective
the host's full set, caps and GNU `nproc` 2, `MAKEFLAGS=-j2`; opted in, effective
`0-1`, `nproc` 2 (500 millicores: `50000 100000`, one CPU, caps 1).
Governed, the same shape side by side: default affinity the test host's full width and
no set, pinned `[0, 1]`, both `150000 100000` with caps at two. The
`cpuset` controller is required only where a profile opted in — then
a delegation without it refuses by name
(`runtime-controllers-missing`, `governor-scope-unavailable`), never
a silently unpinned job, while a default worker runs without it;
Docker reports no controllers, so an opted-in set is the daemon's to
enforce or refuse. `doctor` says which shape each profile is in.
Named limits of a set: no migration to defragment, no SMT/NUMA
awareness, nothing reserves these CPUs from the rest of the host or
from unpinned neighbours, and another worker on the box allocates
blind to this one.

An optional `governor` block in the worker config makes the box foreground-aware; absence preserves the
ungoverned behaviour above.

```json
{"governor": {"profile": "devserver", "probe": {"kind": "login"},
              "disk_quota": "ext4-image"}}
```

Levels are percents of the worker **base** — configured CPU/memory clamped
by online CPUs, `MemTotal`, and ancestor cgroup `cpu.max`/`memory.max`/
cpuset — so set the config to the machine if machine percents are wanted;
`doctor` prints base and clamps. Defaults: devserver floor 50%, desktop
floor 0%, both ceiling 90%, `idle_after_secs` 300, ramp step 10 points
every 120 s (desktop 15 every 180 s), poll 1000 ms, external-CPU ramp
block 30% (desktop 15%), host memory reserve 10% of `MemTotal`,
`cpu_weight` 10, 8192 pids per job, no swap. Every one is an override
(`cpu_floor_percent`, `cpu_ceiling_percent`, `memory_floor_percent`,
`memory_ceiling_percent`, `ramp_step_percent`, `ramp_interval_secs`,
`poll_ms`, `external_cpu_block_percent`, `host_memory_reserve_percent`,
`cpu_weight`, `pids_per_job`, `presence_uids`, `allow_no_session_idle`,
`probe_max_age_secs`, `host_lock_file`, `fuse2fs_path`, below).
Startup is always the floor.
Presence, or a third consecutive unknown probe, sheds in the same tick
with no debounce; proven idle past the threshold steps up unless external
(non-farm) CPU — whole-host busy time over the online CPUs in
`/proc/stat`, never the slot-clamped parallelism — is over its block,
which holds rather than sheds. An unanswerable presence query (a failed
inhibitor call, more sessions than the probe bound) is unknown, never
idle.

The `login` probe reads loginctl sessions and blocking idle inhibitors:
graphical present wins, locked counts as absent, TTY idle is device atime
age, and no-TTY sessions are ignored (they report not-idle forever).
Desktop refuses a merely missing session; devserver may count absence.
Weaknesses, named: a desktop environment may set its idle hint late or
never (fails closed at the floor), and TTY atime can be polluted by
automation. `file` (JSON `{"state":"present|idle|absent","idle_secs":N}`,
stale past `probe_max_age_secs`, default 10) and `command` (argv, no
shell, bounded) probes are the escape for X11/Wayland/editor helpers;
`/dev/input` is not used. `farmd adv governor probe|status --config FILE`
shows one observation or the published `governor.json` with staleness.

Enforcement is a delegated cgroup v2 scope (`systemd-run --user --scope
--slice-inherit -p Delegate=yes`, so an enclosing slot cap stays in
force; unavailable is `governor-scope-unavailable`, never unboxed), the
worker supervisor outside `jobs/`, hard aggregate `cpu.max`/`memory.high`/
`memory.max`, and per-job declared CPU/memory/pids with
`memory.oom.group=1` on the payload — exceeding a declaration fails
naming `oom_kill`. One governed worker per UID by default (the lock lives
in the XDG or per-UID run directory; with neither, one per state
directory); a dead predecessor's jobs, storage daemons included, are
killed and its stale mounts detached before a successor claims,
including when systemd already reaped the dead scope. Admission is
rechecked for CPU and memory alike under the declared lock every cap
write holds, so a shed in between refuses rather than admits over the
envelope.
Devserver return throttles running jobs and admits nothing over the
floor. Desktop return freezes each payload — proven `frozen 1`, or the
tick is a named cap failure with admission zero — while supervisor lease
renewal and the job's storage daemon continue; local timeout excludes
frozen time, the server wall timeout plus grace still bounds it, and
cancel kills the proven process group, then the payload, `setsid`
descendants and a trampoline that had not yet entered included. The
payload is every job-root child except `storage`: the root is exported
as a delegated cgroup, so a nested tool's own cgroups freeze, die, and
are removed with it, never proven by the empty leaf it left. An
unproven payload stays registered and frozen-able while its slot is
held. Memory is the honest exception: instant hard shed, no killing, and
resident jobs are mutually exclusive, so admission stops, but neither
`memory.max` nor `memory.high` goes below the admitted declared sum —
with swap off, anonymous growth over `memory.high` stalls in reclaim
for minutes, so a lower high limit would break the declaration without
an OOM. A job growing inside its declaration, in setup or thawing
included, is never the aggregate's OOM victim, shedding is
admission-only, and `memory_shedding`
says so until the declarations fall; frozen anonymous memory stays
resident. Governed jobs must declare memory and disk (the declaration
covers the storage daemon too).

A governed **Podman** profile with `network: "none"` runs inside the
job cgroup; every other container shape refuses by name (Docker and
`oci-runner` as `governor-container-nesting-unproven`, `egress`/`host`
as `governor-container-network-unproven`, a `CONTAINER_HOST` service —
local unix included, it would create the container in its own cgroup —
as `governor-container-host-refused`, and a Podman whose `run --help`
does not name `split` as `governor-container-split-unavailable`, with
no silent `--cgroups=disabled` fallback; HTCondor refuses a governed
config whole). Default Podman asks the user manager for a scope outside
the worker, so farmd trampolines the CLI into the job leaf and passes
`--cgroups=split`: crun divides the leaf into `runtime` (CLI, conmon)
and the payload carrying the exact limits, with `storage` beside them,
so quota, shed, freeze, and kill reach all of it. The root carries the
declaration; the payload gets the declared CPU, declared memory minus
a 128 MiB runtime reserve (under reserve plus 32 MiB refuses as
`governor-container-memory-under-reserve`; the probe measured about
29 MB idle for a whole job root on one box, and a runtime that outgrows
the reserve OOMs the root instead), no swap, the profile pids limit
(config refuses a limit the root cannot hold beside 64 runtime pids),
the root's cpuset by inheritance, and bounded tmpfs `/tmp`, `/run`,
and `/var/tmp` sized from payload memory. A payload OOM kills the
payload and the CLI reports 137 with the root's `oom_kill` in the
reason; multi-process partial OOM keeps ordinary container behaviour.
The in-box cgroup mount is read-only (`EROFS`), so an ordinary
container gets quota and thread caps only, and no
`FARMD/DAGRUN_DELEGATED_CGROUP` is promised in any of them. A
`delegated_cgroup` profile is the one exception to the nesting half:
its prestart hook widens the payload cgroup and then fresh-mounts
cgroup2 over `/sys/fs/cgroup` in the container's own namespaces, so
the job nests cases as its own uid and a failed mount refuses the
attempt (see the grant above). A live governed validate job still
owes that proof. Custody is both sides: cancel is the cgroup SIGKILL
(no graceful `podman stop`, as host), then removal by cidfile ID or,
where a frozen trampoline never exec'd Podman or a crash left no
cidfile, the exact deterministic name recorded before spawn; proven
only where the cgroup is empty and inspect says the container is gone,
and a successor reaps the same record after scope recovery. Setup,
checkout, log, and the image store stay outside the caps and the disk
declaration. The container's `/work` FUSE mount adds `allow_other`
(measured necessary: crun stats the bind source as its user-namespace
root, a subuid, and owner-only FUSE answers EACCES), so the box needs
`user_allow_other` in `/etc/fuse.conf`; the mode-700 state root still
bars other local users from the path, and host jobs keep the owner-only
mount. Unproven: pasta/`host` placement, reserve overflow and a
cold store's runtime peak, a pids bomb and shed burners in the shipped
suite (shed was measured in the probe), fuse2fs performance and POSIX
for a real build under the bind, split on other Podman/crun versions
and boxes, `io.max`, and D-state custody. Desktop 0% is payload CPU:
setup git and checkout, mkfs, and collection/hashing are timed (the
output walk under the setup bound, a hung storage daemon included) but
uncapped supervisor work, so a user returning mid-setup still sees that
work finish at speed. Same-UID hostile code can modify
delegated cgroups — cooperative enforcement, not a security boundary.
Caps are written only on change: rewriting `cpu.max` each poll resets the
CFS period (measured: a 2-core cap ran at 3.0 cores).

Disk has no cgroup. A governed worker requires `disk_quota:
"ext4-image"` (and `disk_bytes`), and every governed job declares disk —
zero would be an uncapped work directory. That directory is a real ext4
image of the declared bytes (minimum 16 MiB, refused at submit fit
under it rather than every attempt) mounted unprivileged over
FUSE, so writes meet ENOSPC — hard, not polling, and not tmpfs spending
memory. The daemon serving job I/O lives in the job's own cgroup, inside
its caps and never frozen; mkfs, mount, and unmount are all timed.
Costs: FUSE speed and POSIX quirks, ext4 overhead inside the declared
bytes, checkout and log outside. One measured stack (fuse2fs 1.47.1,
libfuse 3.10.2) silently ignored `O_TRUNC` and kept stale tails in
rewritten files, so every mount proves truncation under a time bound
before a job writes — a stack that lies refuses
`disk-quota-unenforceable` with the measured sizes and the attempt is
`could_not_run`, and `doctor` mounts a minimum image to say so up
front. The mount's identity is proved first — that stack exits 0 on
an unknown option having mounted nothing, so the mountpoint's device
must change and `statfs` must say FUSE, or it refuses `not a fuse
mount` rather than running unquota'd on the plain directory. Only `O_TRUNC` is proved, not POSIX in general, and governed
builds made on an affected stack before the probe are suspect however
green (#3077 farmd-fuse-trunc-probe). Upstream fixed `O_TRUNC` in
1.47.3 (`b022aca269a5`) and `O_APPEND|O_TRUNC` in 1.47.4
(`6c6ce2d0c3cb`), and a box stuck with an older system stack can
build that release beside it, without root, with the pinned
`build-fuse2fs.sh` in `share/farmd/` (mandatory tarball sha256, an
optional developer signature the operator supplies, libfuse 3
headers from pkg-config or a named prefix; it downloads no
packages and overwrites no prefix it did not build), then name it:

```json
{"governor": {"profile": "devserver", "disk_quota": "ext4-image",
              "fuse2fs_path": "/home/you/.local/lib/farmd/fuse2fs-1.47.4/bin/fuse2fs"}}
```

`fuse2fs_path` is optional and absolute. Unset is `PATH` discovery,
as before; set, it must be a regular executable file at config load
and again at every mount, and a missing or unusable pin refuses by
name with no `PATH` fallback, because `PATH` order is what found
the lying stack. `doctor` probes the pinned binary, not a
discovered one, and prints the resolved path and a bounded
`fuse2fs -V`; the version decides nothing — no version is trusted
or refused, and the mount probe is the sole authority, for
`O_TRUNC` only (a 1.47.3 binary would pass it and still carry the
`O_APPEND|O_TRUNC` fault, which is why the recipe pins 1.47.4).
`mkfs.ext4` and fusermount stay the system's, stale-mount recovery
included. Measured on the affected host, the pinned 1.47.4 daemon
holds about 36 MiB RSS inside the job root (its 32 MB disk cache;
the old stack held about 2 MiB), so a host job's memory
declaration must carry it — a payload sized to the whole
declaration OOMs — and uncached sequential I/O ran at about
7.5 MiB/s against the underlying btrfs's cache speed (2000 small
files created in 3.7 s against 0.08 s; repeat reads kernel-cached),
which is the price of the hard cap on that box, not a tuning
claim. Btrfs qgroups and XFS project
quotas need an administrator to enable and to set limits, answer
`EDQUOT` rather than ENOSPC, and are not claimed. Ungoverned
container disk remains admission accounting only (governed `/work`
is the image above, checkout/log/store still outside) (confirmed live: see
the reproducible-build measurement linked from OSS_HANDOFF.md).

Network is declared by the job and provided exactly by the
administrator-configured profile, default `none` both sides, so `host`
is never a submitter's choice alone. Container `none` is a namespace;
host `none` seccomp permits Unix sockets only — every other domain,
io_uring, and the x32 syscall bit refuse (Unix sockets staying, the
systemd user bus included, is why it is an accident boundary). `egress`
is **experimental and unproven live**: podman/pasta with every widening
default pinned off (no TCP/UDP forwarding either way, no
guest/gateway/loopback host mapping, settled `pasta_options` cleared),
DNS forwarding to the host resolver staying. It is not a destination
firewall — a routable LAN or secondary host address may still answer
outbound — and no live test has yet shown outbound, DNS, and no-inbound
together. It also refuses while `CONTAINER_HOST` is set: the
`pasta_options` pin configures only the client, not a running podman
service. Other executors refuse by name. `host` is the host network,
admin-only.

No ambient network identity rides into a Podman job: farmd passes
`--http-proxy=false` unconditionally, because Podman defaults it true
and would otherwise copy the worker's proxy environment — a
credential-bearing URL and `NO_PROXY` names included — into even a
networkless container. Farmd configures no proxy of its own, so
`egress` is direct TCP/UDP plus DNS with no proxy identity, and image
provisioning stays the operator's; Docker has no such run flag, so a
daemon-level Docker proxy is the operator's to keep off farmd boxes.
Hosts are split deliberately, not flipped for all: a Podman `none`
job gets `--no-hosts` (the image's own `/etc/hosts` if it carries one,
so an image whose jobs need `localhost` to resolve must carry it),
while `egress` and `host` keep the runtime-generated file —
`localhost` and the container/host entries an administrator-configured
network may rely on — at the named cost of the host entries it copies.
A profile-level hosts choice is future work.

Transport may be loopback TCP or `unix:/abs/path` (own mode-700 parent,
own socket, the path itself locked and probed so a live server is never
clobbered and only a refused connect unlinks a stale socket, connect
under the caller's deadline, a regular file refused). SSH stream-local forwarding of that socket exposes no loopback
port another local user could squat or relay, which is the shared-box
trial shape; see OPERATIONS.md. `adv ping` proves connectivity for any
role without claiming, `adv token list|revoke` operate under the
transaction lock (revocation does not stop a running attempt — drain
first), and `adv unit-templates` prints systemd user units without
installing anything; its token default is
`%h/.local/state/farmd/credentials/worker.token`
(the non-secret config stays `%h/.config/farmd/worker.json`), and the
start limits sit in `[Unit]`, where systemd reads them — 10 starts in
60 s for server and worker, none for the tunnel. The printed units
still spell `farmd serve` and `farmd worker` for this cycle, on
purpose, because an installed unit outlives the binary it was
rendered against and the hidden alias is what carries it; don't
"fix" one by hand and then wonder what a downgrade does with it.
Installed units do
not update themselves; re-render and `systemctl --user daemon-reload`.
Claim errors back off to 30 s with one log line per streak.

## Health and tray polling

`farmd health [--format json] [--timeout-ms 2000] [--config WORKER.json]`,
plus either `--backend-config FILE` or the reference
`--server/--server-key/--token-file`, prints one `farmd/health/v1` JSON
snapshot. `--format` is `json` only, and `--timeout-ms` (100..=10000) is
the overall bound. Exit 0 is ok, 2 degraded, and 3 unavailable, with JSON
on stdout in all three; exit 1 is usage only (bad flags, format, timeout
range, backend selection, or an unreadable `--config`/`--backend-config`),
on stderr alone, or as one `farmd/error/v1` document on stdout under the
global `farmd --json health ...`. Either way a tray treats it as its own
bug, since a snapshot never arrived. `--format json` stays as it was, and
the global flag doesn't change the snapshot or its codes. There is no
separate `stats` and no text renderer: `queue` remains the human view and
the JSON carries `tray.summary`. Health is diagnosis outside the six
scheduler verbs, because uptime, storage, and freshness differ by backend.
`--client-config FILE` names the same choice from the installer's
`client.json` and takes no backend or `--config` options beside it. On
Windows only the reference half exists: `--backend-config` and
`--config` refuse as `windows-client-only:`, the local section is
exactly `not-configured`, and no fake worker config is ever
constructed to fill it.

Every key is always present: `schema`, `generated_ms`, `status`
(`ok|degraded|unavailable`), `problems`, `client`, `backend`, `jobs`,
`workers`, `storage`, `limits`, `local`, `tray`. Times are epoch
milliseconds or `_ms` durations, sizes `_bytes`, CPU millicores. Absence
of knowledge is `null`, with a named reason where the schema has one,
never a missing key or a zero. V1 consumers must ignore unknown fields;
farmd may add fields and `problems[].code` values, but never remove,
rename, or retype a field or change a unit — that is `farmd/health/v2`.
Problems are `{code, severity, detail}` with farmd-authored counts only.
No token, key, address, path, schedd name, job id, label, idempotency
key, submitter, profile, image, cgroup path, probe argv, or raw tool
stderr appears. An unavailable fetch nulls the backend sections and names
one code (`backend-unreachable`, `backend-timeout`, `backend-busy`,
`backend-auth`, `backend-health-unsupported`, `backend-corrupt`,
`scheduler-unreachable`, `scheduler-timeout`, `scheduler-protocol`,
`state-absent`, `records-scan-cap`, or `backend-error`), while `local`
is still filled when `--config` was given, so a donor tray shows its
governor while the server is down. A governor `reason` is likewise a
closed code (`probe-unknown`, `ramp-stepped`, `cap-failed`, and their kin), never the
advertised or published free text, which routinely names a probe path,
argv, stderr, or cgroup; `state` and `presence` are whitelisted enums
(unknown or null otherwise).

`jobs` carries all seven states, all four classes (active counts),
oldest queued age, and backend-honest extras. `workers` carries
total/fresh/stale, fresh-only claimable/vetoed/governed/frozen/reported
running counts and capacity, and at most 64 items (fresh first, then id)
with `items_omitted`. `storage` scans flat objects and logs, capped at
50,000 entries per section (past it, unavailable as `storage-scan-cap`,
never a truncated count); the HTCondor spool is excluded, being
quarantine in flight rather than the store. Degraded codes name no fresh
workers, queued work no fresh worker can claim, protected jobs waiting,
storage near its byte cap or past its scan cap, unreconciled or unconfirmed HTCondor
jobs, and a stale, missing, corrupt, or memory-shedding local governor.
Stale records beside a fresh worker, vetoed or frozen workers, retained
failed history, admin-only storage, and unwired image GC are not
problems: intentional or permanent states would pin a tray amber forever.
`tray` is one consistent derivation — `down|degraded|busy|idle`, a
template summary, and read-only action ids (`refresh`, `view-queue`,
plus `run-doctor` with `--config`); no argv, paths, or mutating action.

The reference verb is submitter-or-admin, jobs scoped exactly as `queue`,
workers as `queue` already shows them, storage and limits admin-only.
It alone skips sweep and retention: an expired lease is counted at its
effective state (`unreconciled_expired`) and no record, log, blob, or
temp is written. Pool and transaction-lock waits each shed within 500 ms.
The residual, plainly: the server reloads all records per transaction
and health scans bulk directory entries under the transaction lock, so it
is O(records log records + capped entries) — linear duplicate checks,
record sorts — with no explanation or paging: cheap at the default
quotas, not free at configured maxima, and a client timeout does not
cancel a server-side scan already holding the lock. HTCondor takes no
lock, creates nothing, calls no `condor_q`, checks the health deadline
inside its record, storage, and ad loops (records capped at 200,000 of
1 MiB each, past the count unavailable as `records-scan-cap`), and gives
one `condor_status` only the remaining deadline, its pipes pumped
nonblocking so a descendant cannot hold the poll for EOF; one capped
file read or JSON parse cannot be interrupted mid-call. Its worker
freshness bound is 300000 ms over `LastHeardFrom`, an operator view,
not matchmaking's input. Tray contract: poll no oftener than every
5 s, never overlap polls, and back off on `backend-busy`/`backend-timeout`.

Health does not prove a job can run. It runs no doctor, presence probe,
or runtime call; image presence is `not-probed`, image GC `unwired`, GC
last-run `null` (no such timestamps exist), and worker-process liveness
`unknown` (a fresh `governor.json` proves a recent governor publish
only). HTCondor jobs are as last reconciled, degraded by name while any
is non-terminal, with no daemon version or uptime invented.

## Dashboard and tray

`farmd dashboard` serves a read-only page from the binary itself, on
numeric loopback, for the person donating the machine — or, on
Windows, for the person whose client points at somebody's farm. It
takes the options `health` takes, `--client-config` included:
on Linux `--config WORKER.json` for this machine's own facts, plus
either `--backend-config FILE` or the reference
`--server/--server-key/--token-file`, while Windows takes the
reference options alone. `--listen` defaults to `127.0.0.1:0`, a free
port (`[::1]:0` works too), and `--timeout-ms` (default 2000,
100..=10000) bounds the backend health fetch.

```
farmd dashboard --config worker.json --server unix:/run/farmd.sock \
  --server-key HEX --token-file admin.token
```

It prints one JSON line and then serves until you stop it. That line holds
the URL, and the URL is a credential, so run it in a terminal you own rather
than under a unit that logs stdout. A browser needs TCP where the queue would
rather have a Unix socket, which means another user on a shared machine can
reach the port, and so can a website in your browser. The snapshot therefore
wants a 256-bit token minted per process. The token rides the URL fragment,
which browsers don't send, and the page's script turns it into an
`Authorization` header and strips it from the address bar and the current
history entry; there's no cookie, no CORS, and no way to write anything. The
server also checks the Host header against the bound address exactly, since a
name rebound to loopback arrives wearing its own name, refuses a doubled
header among the five it reads, and authenticates before touching the
snapshot, so nobody without the token can make farmd poll its backend.
Another user on the machine can still deny you the page, though: holding its
sixteen connection slots with trickled request heads keeps your tab out until
those heads time out, and renewing them keeps it out longer. They get no data
and they can't stall the server or grow its threads, but no loopback server
can tell you from a neighbour before a head arrives.

A restart mints a new token. On a fixed port an old tab gets a 401 and says
the token wasn't accepted; on the default port 0 the new process listens
somewhere else, so the old tab simply stops hearing from farmd and shows the
disconnected banner below. Config edits need a restart too, though the token
file is re-read on every poll.

The page shows what's running and queued by class, the health probe, this
machine's configured capacity and governor caps where a worker config
supplies them, the workers and their fresh
capacity, the backend's storage buckets beside this machine's tiers and
filesystems, the terminal job counts, and the virtual machine panel. A
Windows client has no local caps, tiers, or KVM count to show, and
its panels say that in words rather than advising a `--config` this
build refuses; a saved snapshot can still carry a Linux worker's
panels to either platform, which is why the wording talks about the
snapshot. Rust
renders all of it from `farmd/dashboard/v1`, a typed snapshot that wraps one
`farmd/health/v1` whole and adds only what health lacks: the configured
capacity, doctor's storage tiers as codes and numbers rather than lines with
paths, and three panels farmd can't fill yet. Those three say so instead of
showing a zero. GPU caps are `no-gpu-model`, because nothing in farmd models
a GPU. VM installs are `no-vm-records`, because a profile may get `/dev/kvm`
and the guest after that is the profile program's business, so the real fact
on that panel is how many local profiles hold a KVM grant. CPU time is
`no-cpu-time-ledger`, and the terminal counts are labelled
`retained-terminal-only`, because they sit inside a retention window and
aren't a lifetime total however much they look like one.

Where a Linux worker config supplies tiers, the storage panel carries
doctor's caveats beside doctor's numbers, from the one derivation both
use. The bounded worst case never appears without what
sits outside it — running checkout, setup and log, the image store, and an
attempt whose custody was never proven removed — or without the finding
doctor raises when available bytes fall under the need. Ungoverned, the panel
says declarations are accounting and retention is 20 directories of any size.
A config that states `state_dir`, the veto file, or a storage root relatively
gets a warning at the top of the page, because the dashboard read those paths
against its own working directory and the worker resolves them against its
own. The probes themselves get a two-second deadline after the backend fetch,
on a thread the snapshot can stop waiting for: a metadata read on a hung mount
can't be cancelled, so the tiers say `timeout`, one probe runs at a time
however often the page polls, and a probe that answers late is discarded
rather than served as current.

Scope follows health exactly, since it's the same snapshot. A submitter sees
their own jobs and an admin-only storage panel that says so, while an
HTCondor dashboard shows jobs as last reconciled. There are no job rows,
deliberately: health carries no job id or label, and `farmd queue` remains
the job view for the farm. The local panels are read for each snapshot while the backend is
down, which is most of the point.

A worker or client token sees one machine: its own worker, or the one an
admin bound it to with `adv token bind-worker-view`. Its health counts that
worker and that worker's jobs, and no other machine is named to it. The page
lists those jobs, with the queued ones the machine could run. Click a column
to sort. The controls above the list narrow it by text, state, class,
profile, category, and GPU use. The operator's view of every machine is
`farmd adv fleet`, and the portal's fleet page drawn from it.

`farmd adv fleet summary` is the page to look at first. It prints one line
per machine and then one sentence each with a verdict:

- **has room**: offered CPUs are free, and how many waiting jobs could use them.
- **full**: at most 15% of the CPU is idle, or no offered CPU or job place is free.
- **blocked**: paused, or set up to accept only test jobs. The reason is named.
- **silent**: no sign of life for two minutes.

`used` is what the farm's control groups really consumed, next to what was
offered and granted. A farm that uses less than 70% of its granted CPUs is
pointed out: other programs on the machine go first, or a job holds CPUs it
does not need. `wait cpu/mem/disk` is the share of the last minute in which
some program waited for that resource (`some avg60` in `/proc/pressure`).
`throttled` counts the seconds per second in which a group had used up its
own CPU limit. It is added up over all groups inside, since the kernel counts
it only where the limit is. With `--json` before the command the same values
come as `farmd/fleet-summary/v1`. Workers measure every 15 seconds.

To tell the farm why a machine is paused, start the first line of the pause
file (`veto_file`) with `farm:`, for example `farm: training until 5 PM`. The
summary shows up to 120 characters of it. Without `farm:` the text stays on
the machine.

Every other view prints JSON unless you add `--human`, which gives the same
facts as tables: `fleet now` lists each worker's state, hardware, load, running
jobs and warnings, `fleet machines` the 24-hour averages and alarms, `fleet
load` the history by hour, and `fleet jobs` the finished-job counts. `--human`
and `--json` can't be combined.

The fleet page and `farmd --json adv fleet machines --state DIR` show the
last 24 hours by machine, one sample a minute. An operator can use
`--client-config FILE` instead of local server state. On the worker,
`farmd adv worker --config FILE --show-report` includes the last local
measurement and the farm-specific identifier shared by workers on this
Linux installation. The worker hashes the machine ID (or boot ID when
unavailable) with the server key. No process or file names are sent.

The fleet page also shows whether the drive with the farm's data is encrypted,
so that a thief can't read it. farmd looks once an hour and changes nothing.
On Windows it reads the state of the drive that holds the WSL disk file; WSL
itself doesn't encrypt that file. "Unknown" means Windows gave no clear answer.
A suspended BitLocker counts as "No".
A laptop with "No" takes no new jobs until the drive is encrypted; with
"Unknown" it goes on and only warns.

### New computers wait for approval

With `farmd adv token mint-pairing --waiting ...` (or `mint --waiting`) the
operator hands out a code whose computer can only answer `ping`. It gets no
job, image or file. The server log says `NEW COMPUTER REGISTERED`, and the
fleet page lists it. `farmd adv token approve --state DIR --id ID` lets it in,
`farmd adv token revoke --waiting --state DIR --id ID` turns it away. A known
computer that registers again keeps working with its old token until the new
one is approved; refusing the new one with `--waiting` changes nothing for it.
Without `--waiting`, `token revoke` removes both.

`reserved-labels.json` in the state directory names the labels only the
operator gives, for example `{"build": ["build-box"]}`. A list that can't be
read lets nobody carry any label.

`assigned-labels.json`, in the same form, gives a label to computers that know
nothing of it, and takes it from all others: `{"lint": ["pc", "build-box"]}`
lets a job with `--require lint` run on either of the two. Use names of your
own, not labels that stand for hardware. The computer's settings stay as they
are. Both lists hold for jobs that farmd hands out
itself, not for the HTCondor backend, where a computer states its own labels.

CPU percentages cover all Linux cores. Under WSL they cover the Linux
virtual machine. CPU spent in the worker's idle job cgroups counts as
background. The rest of busy time counts as foreground. Short-lived scopes
that disappear between observations can appear in foreground instead.
Memory use comes from available RAM, disk use from the worker state volume
and GPU use from the highest available kernel busy counter. There is no
external GPU probe for this report. A blank is unknown. Until the first
minute completes, older or starting workers appear separately.

On a desktop, set `gpu_slot_lock` in the CPU worker configuration to
the file the local trainer locks exclusively. Set `gpu_reserved_cpus` to
the number of threads to leave for it (default 8). The worker reduces
free CPU offers and rechecks before starting a job. Already running
jobs finish. If the configured file is missing or inaccessible, the
reserve stays in effect. Without this setting there is no lock check.
Backfill starts at nice 19.

The server reads optional `fleet/thresholds.json` in its state directory.
Default settings follow. Durations are whole minutes from 1 to 1440 and
percentages range from 0 through 100.

```json
{"silent_minutes":10,"idle_percent":15,"idle_minutes":15,
 "foreground_percent":10,"foreground_minutes":30}
```

The alarms flag a missing heartbeat, sustained idle **above** the threshold
while compatible background work is queued, or foreground **below** the
threshold. An operator should act on the last signal only on machines with
active agent lanes. Missing observations break a streak. The server never
needs the identities of the agents.

The **Server Connection** card shows the configured farm server, the
connection state and the age of the last successful dashboard poll.
Windows all-users installs also show the machine service account and the
signed-in account viewing the dashboard when the two differ.

When tray autostart is enabled for an all-users Windows install, Task
Scheduler starts the tray at sign-in, console connect (including Fast
User Switching) and unlock. Each interactive session runs one tray.
The machine service also starts trays for already active sessions when
it starts.

### What the farm may use

Settings, behind the gear, has three sections:

1. **Host layer.** What Windows gives the WSL virtual machine.
2. **Farm layer.** What the farm uses while you're away (Full or Light, Full
   unless you change it) and while you're present (Full, Light, or None,
   Light unless you change it). None freezes foreground jobs until you're
   away. farmd treats not knowing whether somebody is there as present, and
   never as a reason for Full. The fields below say what Full and Light mean
   in CPUs, RAM, and GPU. Full starts at all the machine's CPUs. Foreground
   jobs run at `nice 5` with a CPU weight of 50, against 100 for your own
   work, so yours comes first when both want a core.
3. **Low-memory background jobs.** They run at `nice 19` under a small memory
   cap, and may use every core beside the foreground jobs, whatever the
   farm layer says. One switch, off by default, holds them to the
   foreground limits. A background job that wants the GPU always follows the
   foreground rules. There's no off switch: pausing stops these jobs too.
   They need a governed worker, since nothing else can hold the memory cap.

`farmd config set` takes the same choices as `when_away`, `when_present`, and
`bound_background_by_foreground`.

Health's poll contract belongs to the server rather than the page, so any
number of tabs still fetch the backend at most once every five seconds,
single-flighted, backing off to a minute while the backend answers busy or
times out. The floor spaces fetch starts, timed after the cache lock is held
rather than when a request arrived, so a tab that queues behind a slow fetch
can't make the next one early. A fetch that fails outright is cached the same
way, as the closed `dashboard-snapshot-failed` code: five seconds first, then
doubling on each repeat, until a healthy snapshot clears the backoff.

The page says when it has stopped being current, in words rather than by
leaving you a timestamp to do arithmetic on. A tab that loses farmd — the
process stopped, restarted on another port, or answered 500 — keeps its last
snapshot under a disconnected banner giving the age, and a live snapshot past
fifteen seconds says it's stale, whether the cause is a busy backend's
backoff or a fetch that hasn't answered. The banner runs on its own timer, so
a hung fetch can't suppress it, and the fetch itself gives up after 40
seconds and retries. The age comes from `generated_ms`, so a cached snapshot
that's already a minute old on arrival doesn't get called fresh.

`farmd dashboard --fixture SNAPSHOT.json` replays a saved
`/api/dashboard.json` under a banner saying it isn't live, and it takes no
config, backend, or `--timeout-ms` options beside it. That's how the tests and
the screenshot script (`rs/farmd/dashboard-screenshots.py`) drive the real
server against checked-in snapshots of a busy farm, a degraded one, and a
backend that doesn't answer — plus a page whose server dies under it — and
it's also how you look at a snapshot somebody sent you. The replay forces its
source to `fixture` whatever the file claims, reads at most 4 MiB, and refuses
collections or strings past what a snapshot can carry.

`farmd adv tray --once` prints the typed `farmd/tray/v1` state one snapshot
draws: the icon word, a colour, health's own summary as the tooltip, and a
menu whose default entry is "Open dashboard", beside "Refresh" and "Quit
tray". Red means the backend didn't answer. Degraded is amber, because
degraded work is still work and a red that means everything soon means
nothing; green is busy and grey is idle. The menu carries ids only, never a
URL or a token, and nothing in it mutates the farm — quitting the tray stops
no worker. A client bound to its machine's worker also gets lines for the
jobs running there and the number queued that it could run. It takes health's options, `--config` included on Linux for the local
governor, and probes no storage tier, since a tray state shows none and a hung
mount shouldn't delay a red tray. Exit is 0 whenever a state prints, red
included; a script reads the colour from the JSON. `adv tray --stream
[--polls N]` prints one JSON line per real health poll — the snapshot
and the state drawn from it, so a click can't open a story the icon
didn't tell — with the five-second floor and backoff inside farmd
rather than in each reader; a poll that couldn't be had is a red line,
not a dead stream, and a fixture polls without waiting. A platform
with neither adapter still refuses by name rather than starting and
drawing nothing.

Without `--once` or `--stream`, `farmd adv tray` polls and draws the whole
state every time rather than a diff, because a tray that missed a
transition should still be right. Actions happen at click time while
the floor governs fetches, which is why "Refresh" can't make a fetch
early: the shared loop holds an action it doesn't act on until the
poll is due, so neither a person leaning on the menu nor a spoofed
activation can drive health requests faster than the dashboard may.
A poll that couldn't be had at all is red with a closed code, never
raw error text in a tooltip, because a tooltip is a public surface.

On Linux the adapter is `org.kde.StatusNotifierItem` with
`com.canonical.dbusmenu`, and farmd speaks the session bus socket
itself rather than loading libdbus or a toolkit. That's what lets a
headless box run the server and worker untouched while this one verb
refuses by name: `tray-no-session-bus:` where no session bus answers,
`tray-no-watcher:` where nothing watches for items. Vanilla GNOME is
the second case without an AppIndicator extension, and the guide says
so because the alternative is a donor concluding farmd is broken.
The icon is a generated pixmap, red also reports `NeedsAttention`,
primary activation opens the dashboard, and only an exact menu
"clicked" event counts. The bus going away ends the tray.

On Windows the adapter is `Shell_NotifyIconW` behind a registered
window class, with the Win32 bindings declared in the tree
(`kind = "raw-dylib"`, so no import library has to exist on the
machine that builds it). The window is a hidden top-level window
rather than a message-only one, because a message-only window never
sees the `TaskbarCreated` broadcast; the code retains the state and
re-adds the icon when Explorer announces itself, and a failed modify
gets one healing add. Only the first refusal ends the tray: a tray
that never drew anything should say so, while one whose icon has
landed keeps its pump running through a shell that won't take the
icon back yet and tries again on the next poll, since a Startup stub
restarts nothing and one bad moment around an Explorer restart would
otherwise cost the tray until the next logon. It asks for the legacy callback
encoding on purpose. Version 4 repacks the callback and adds keyboard
selection, which is exactly the part nobody can reason about without
a real machine and a real keyboard, so moving there belongs with a
run that can prove it. A left button-up opens the dashboard, a right
button-up or context-menu message shows the menu, quitting deletes
the icon first, and a callback naming another icon or a message farmd
doesn't know opens nothing — another program can post that message,
and while that can't be authenticated away entirely, a wrong id
shouldn't count. The tooltip is capped at 127 UTF-16 units on a
character boundary, the icon takes its size from `SM_CXSMICON` —
a virtualized metric, since the process isn't DPI-aware, so the shell
scales the icon and sharpness isn't claimed — and a shell that refuses
the first add refuses as `tray-no-shell:`. A cursor position Windows
won't report means no menu rather than a menu at the origin.

"Open dashboard" mustn't leak the token to do its job. The tray
starts one dashboard child with `--handoff` and tracks it: another
click within five seconds coalesces, a later click stops the old
child and opens afresh, so a tab somebody closed doesn't leave the
tray pointing at a page nobody can see. The child prints a URL whose
fragment carries a single-use code that lives sixty seconds, the tray
hands that URL to `xdg-open` on Linux or `ShellExecuteW` on Windows,
and the page exchanges the code once for the bearer token over the
same loopback connection. Argv is readable by every user on a Linux
machine, and the code is worth one race against the browser that's
already starting and nothing after it; the bearer token itself never
leaves the dashboard process except to the browser that exchanged the
code. A dashboard you start yourself still prints the token URL,
because that line goes to a terminal you own.

A Windows token file is judged by its DACL when a client reads it,
which is the mode-600 check's counterpart rather than a weaker one.
No DACL refuses, since Windows reads that as everyone may do
everything; an owner that stands for whoever shows up refuses,
because an owner may always rewrite the DACL; and no allow entry
beyond the owner (Owner Rights counts as the owner), SYSTEM, and the
built-in Administrators may carry a way to read the token, where
"a way" includes rewriting the permissions to grant itself the read.
SYSTEM and Administrators already own the machine, so refusing them
would only teach people to strip the ACL Windows gives every file in
a profile. A deny entry grants nothing and an inherit-only entry
doesn't apply to the file, so neither counts, and the check doesn't
lean on a deny to cancel an allow — effective access in full is the
kernel's job, and a private token shouldn't need the answer. An entry
kind the parser can't judge, or a descriptor it can't read, refuses
by name instead of being skipped. The install backend doesn't read
the token, so this check belongs to the code that uses it — which
includes the walkthrough's health step, since that's real health
through the config it just wrote.

## The installer

`farmd install plan|apply|status|gui [--code-file FILE] [--keep-code-file] [--request FILE|-] [--launch-tray]` (#3105
farmd-tray-dashboard) installs or upgrades this binary, the client config,
tray autostart, and (on Windows) a per-user Apps & Features uninstall entry.
Double-clicking `farmd.exe` opens the local browser wizard: paste a one-time
`farmd1_` connection code from your farm portal (or pass `--code-file FILE`
for unattended or secret-free pairing; the file is deleted after a successful
redeem unless `--keep-code-file` is set), preview the plan, and click Install.
The installer stops any running older tray, redeems the pairing code over
HTTPS with pinned Ed25519 server-key verification for a private long-lived
credential, verifies a live round trip before reporting installed, and exits
cleanly on Finish / Close installer or idle timeout. Use `farmd uninstall` or
`farmd install gui --uninstall` to remove an installation. `install.sh` stays
the Linux from-checkout path.

A request names `prefix`, `config_dir`, `units_dir`,
`tray_autostart`, and a `client` holding either `server`,
`server_key`, and `token_file` or, on Linux, a `backend_config`,
never a mixture, with an optional `worker_config` on Linux. Every
path is the caller's to supply. Farmd generates no home layout and
expands nothing, so `~` and `%LOCALAPPDATA%` have to arrive already
expanded as absolute paths with no `..`, and a path crossing a
symlink — a junction or directory symlink included, since that's
how Windows reports a reparse point — refuses rather than letting
the transaction land somewhere the request never named. Examples,
which are examples and not defaults farmd knows:

- Linux: prefix `/home/you/.local`, config
  `/home/you/.config/farmd`, `units_dir`
  `/home/you/.config/systemd/user`.
- Windows: prefix `C:\Users\you\AppData\Local\farmd` (that's
  `%LOCALAPPDATA%\farmd`, expanded), config
  `C:\Users\you\AppData\Local\farmd\config`, and `units_dir`
  `C:\Users\you\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup`,
  the per-user Startup folder.

Directories may nest — a config under the prefix is the example above —
but they may not overlap until two artifacts would be one path, and
that includes one artifact needing another to be a directory. Such a
request refuses as `install-path-collision:` at validation time, so a
plan says so too. Windows is where it's easy to ask for, because the
launcher and the Startup stub share a name: a `units_dir` that is the
config directory would put the stub on top of the launcher it calls,
and spelling one of them `CONFIG` doesn't separate them on a
filesystem that folds case. A prefix that is the config directory
refuses the same way on both platforms, since the installer locks each
of them and would otherwise report `install-busy` against itself. A
short (8.3) name for a directory that doesn't exist yet can't be
resolved without the filesystem, so that spelling of an overlap isn't
caught.

Credentials stay out of all of it. The request names a token file
you already hold, and the backend never mints or copies one, while
plan, apply, and status don't read it either; `install gui` is the
one place that does, because its health step runs real health through
the config it just wrote and health has to authenticate. Where that
file lives and who can read it stay your decision — on Windows the
client will judge its DACL when it uses it, so a walkthrough that
reaches the health step will tell you, and a headless apply won't warn
you first. A Windows request or a planted
`client.json` naming `backend_config` or `worker_config` refuses as
`windows-client-only:` and a `unix:` server as
`unix-socket-unsupported:`, at validation time, so a plan can't
promise an apply the tray couldn't use. Windows has no root refusal
and asks for no elevation, since every path you supplied belongs to
the one user; Linux refuses root, because farmd installs for one
user.

`install gui` is the visible form. It plans first, serves the
walkthrough on numeric loopback under the dashboard's guards, and
opens the browser with a single-use code that lives sixty seconds
(`--no-open` prints that URL instead, and it's a credential while
the code lives; `--yes` applies headlessly, and `--listen` picks the
loopback address). Nothing changes until you click Install. The page
then draws six steps as they happen — copy farmd, write the client config,
write the tray unit (or launcher, on Windows), enable the tray, ask
the farm how it is, read the finished setup — where the health step
is real health through the config just written, not a rehearsal.
"Done" means the farm answered. Files that landed beside a farm that
didn't read `installed-health-failed`, with the files left standing
for you to check the server and token against, and a failure in the
transaction reads `rolled-back` or `recovery-owed` rather than
something cheerful.

Apply itself is transactional over the files it owns. It locks the
config directory and the prefix, recovers a crashed install from its
journal before it starts, stages every new file beside its
destination, moves what stands aside, and only then renames anything
into place, so a failure partway restores the exact previous set and
a journal that couldn't be rolled back stands for the next apply. A
repeat with the same request changes nothing and says so. Dropping
the journal is the commit point, and cleaning the backups up comes
after it on a best-effort basis, because antivirus holding a fresh
tree past the retry would otherwise leave a journal that recovery
could only half honour — the new binary kept, the old config restored
beside it. A backup that won't move or won't delete stays as a
`.farmd-backup-*` file beside its artifact, which you may delete and a
later apply ignores; where the cleanup can happen, the previous binary
keeps its familiar name, `farmd.prev` or `farmd.exe.prev`. Self-copy
rides that same rename sequence on Windows, which matters because
Windows won't write over or delete a running image but will rename
one, and recovery moves a standing binary aside for the same reason:
a tray you started from the new `farmd.exe` after a crash doesn't wedge
every later apply, though it does keep running under its new name until
you quit it. Read-only bits on managed backups clear before removal, and
renames and deletes get a short bounded retry on a sharing violation. Turning `tray_autostart` off removes
the managed tray pair in the same transaction. To remove the whole
installation (binary, config, autostart, and Windows Apps & Features
entry), run `farmd uninstall` or `farmd install gui --uninstall`
(also reachable from the tray menu's **Uninstall farmd...** entry).

Autostart on Linux is a `farmd-tray.service` user unit in
`units_dir` plus its link under `graphical-session.target.wants`.
The unit is `PartOf` the graphical session, restarts on failure with
start limits where systemd reads them, and runs `tray
--client-config` against the installed binary and config. That old
spelling is machine argv and it stays for this cycle, in the unit and
in the Windows launcher alike, since installer-written files outlive
a downgrade while the hidden alias carries them either way; a person
starting a tray by hand types `farmd adv tray`. Windows
has two ordinary files standing where the unit and link stood: a
managed `farmd-tray.cmd` launcher in the config directory, and a
Startup stub of the same name in `units_dir` that does nothing but
call it. Two files are the point, since a Run key wouldn't be part
of the transaction at all and a lone shortcut would make one of the
walkthrough steps lie. The batch files are UTF-8 starting with
`chcp 65001`, the launcher starts the tray with `--detach-console`
(both platforms accept the flag; Linux ignores it) so no console
window lives as long as the tray does, and a path carrying `%`, `!`,
a quote, or a control character refuses as `install-batch-path:`
while autostart is on, because cmd expands `%NAME%` even inside
quotes and there's no escape that covers all of those. With
autostart off no batch file is written, so an awkward path isn't a
reason to refuse the client itself.

Installing doesn't start the tray on either platform, and it doesn't
stop one either. Enabling is a link or a stub, and the tray arrives
with the next graphical session or logon, or when you start the unit or
run the launcher yourself. Upgrading is the case worth knowing about:
a tray that's already running stays on the old binary and the old config
until you quit it, so it goes on polling the farm the old config named
and its next dashboard click comes from that old process, however clean
the new files look in status. That matters more on Windows, where
renaming a running `farmd.exe` aside succeeds silently and nothing
tells you the icon in the notification area is the previous build. Quit
the tray and start it again, or log on again, and the new binary and
config take over together.
Status is read-only, bounded, and executes nothing: it asks systemd
nothing, so a service manager that isn't running can't hang a poll,
and the enabled link is the fact it reports. The four autostart
states keep their v1 names — `disabled`, `enabled`, `unit-only`,
`link-only` — with `unit` naming the launcher on Windows. Enabled
there means an ordinary stub holding exactly the bytes farmd would
write, so an edit reads as not enabled rather than close enough.
Status proves the managed files and nothing more, and in particular
it can't see Task Manager's StartupApproved switch: a tray you
disabled there still reads enabled here, and farmd won't fight you
for that switch. One status combination is Windows-only and worth
knowing before a script meets it: `token_file_mode` is null and the
`token-file-mode` problem doesn't fire, because there's no mode to
report and status never reads the token whose DACL would answer the
real question.

## Warm caches and credit (contract, not yet wired)

The manifest contract has a `cached` run mode, and no worker
configuration may claim it today: the executor mounts no cache
directory, nothing leases a target, and no ledger row carries a receipt
yet. What's settled and tested is how such a run will count once the
wiring lands, since that's the part a later slice shouldn't relitigate.

A profile may allow a shared kache store, a persistent cargo target on
the host's central caching filesystem, or both. Permission isn't use,
because the worker decides the attempt's actual mode when it claims the
job — kache only where the doctor's identity proof shows the custody unit
serving that store on the same filesystem as the target, plain with a
named reason where the store is absent or inactive, and a refusal by name
where custody contradicts itself. A warm run then earns the same ordinary
CI and ledger credit as a hermetic one. Hermetic runs stay available for
the claims that need them, such as an action-cache entry another job
could be served, a verification quorum, a release receipt, or a consumer
that explicitly demands a clean run; ordinary validation isn't required
to pay for one.

The receipt is what the credit costs, so it isn't optional. Each cached
attempt records `farmd/cache-receipt/v1` in its own row: which holes were
poked, where the target came from and who owned it before and during the
job under which lease, the logical kache store and how its identity was
proved (or the closed reason kache didn't run), cargo, kache, and rustc
versions, and the flags and allowlisted environment that changed what was
computed. Values are judged as well as names, because an allowlist on its
own would carry a registry token quite happily under `RUSTFLAGS`: versions,
the target triple, switches, and the C compilers have shapes that can't hold
a host path or an assignment, while flags refuse secret-shaped names, URLs,
and absolute paths outside the roots a job container actually has. A bare
word in free text can still be anything, so that check catches an accidental
leak rather than proving there isn't one — the boundary is that the worker
builds a receipt only from its own profile and the environment it set, never
from anything a job supplied. Cargo's other compiler, wrapper, and target
spellings (`RUSTC`, `RUSTC_WORKSPACE_WRAPPER`, the `CARGO_BUILD_*` forms, and
the rest of that family) refuse in every profile for a related reason: a
target-only receipt saying kache didn't run has to be true, and the one
declared `RUSTC_WRAPPER` is the only wrapper a profile may name. A cached
run without a valid receipt refuses credit rather than counting
quietly. An attempt that ended up poking neither hole — a wrapped target
whose store is down is the ordinary case — records `plain-fallback` with
both reasons and counts on the same terms. The design and the wiring order are in
ai_docs/plans/2026-12-16-farm-mesh-consolidation.md.

## HTCondor backend

Linux only; a Windows client refuses `--backend-config` by name.
`submit/status/queue/cancel/hold/release/reorder/wait/collect` take either the reference
options or `--backend-config FILE` (strict JSON: `backend` `"htcondor"`,
`state_dir`, `submitter`, `condor_config`, `condor_bin_dir` null,
`schedd` null, `inventory` ["ep1"] (non-empty, required: an empty or
absent list refuses by name at load for every backend-config verb,
`health` included,
with no discovery opt-out), explicit `upload_quota_bytes` and
`upload_quota_files`, `log_cap_bytes` 8388608, `command_timeout_secs`
60). Records, states, idempotency, and refusal names are farmd's;
cluster/proc never leave the coordinator's private record. A listed
node whose collector ads do not all share one `Name` root — a second
claimant, or a missing or malformed `Name` — is dropped from `queue`'s
workers and named in its always-present `ambiguous_nodes`; that is a
filter, not authentication, and it never blocks a submit: while any
listed node is ambiguous the static fit refusal is suspended, so a job
that fits nowhere queues rather than refusing by name.
`farmd adv htcondor attrs --config WORKER.json --node NODE` prints startd
attributes; `farmd htcondor wrapper` is the execute box's
`USER_JOB_WRAPPER` — protocol, so the spelling hasn't moved and
running it under `adv` refuses — ignoring the transferred executable
and running
only a locally configured profile. Outputs arrive as one quarantined
upload through schedd transfer and are verified before CAS promotion;
no execute box writes the store.

HTCondor work has to say what its content may reach. Submit takes
`--classification internal-only`, or `external-approved` with an
`--approval-ref` of 64 lowercase hex, and undecided refuses before
the record and before the schedd. A worker config declares
`data_tier` as `internal` or `approved-only`; the tier sits in the
job's `Requirements`, the classification in the startd's `START`, and
the wrapper rechecks both. A reference worker with no tier takes only
undecided work, so either change alone fails closed.

`farmd adv htcondor pool-templates --config POOL.json` prints a standing
pool from one inventory and installs nothing: partitionable primary
and backfill slots with absolute disk, fixed shared ports outside the
ephemeral range, classic CCB, one scoped token per node with
`COLLECTOR_REQUIREMENTS` binding it to its own names, a capacity cron
whose freshness `START` bounds, units, tool shims, and the backend
config. The host launcher bounds one attempt per scratch, the slots
in flight, and aggregate declared CPU, memory, and disk, and it runs
Podman work only, and a slow thread in it publishes each profile's
hermetic manifest claim, or the reason it has none, for the capacity
cron to advertise; nothing matches on a claim yet. Everything the
templates render keeps the old spelling for this cycle, and the
wrapper, launcher and cron ad inside them are protocol that doesn't
move at all.
`farmd adv htcondor pool-check --backend-config FILE`
then says what the ads actually show — ready, not-ready with reasons,
ambiguous, or missing — because a node whose shared port never bound
still advertises, without an address; `queue` names those nodes in
`not_ready_nodes` and never calls one claimable. No object-store
plugin is configured yet, and no backend default changed. Governor
ramp, cpuset, exclusive jobs, and non-safe-id labels still refuse by
name. Wiring, the loopback demo, and every gap are in
common/docs/farmd/HTCONDOR.md.

That cut isn't the destination. Cooperation is assumed among our own
machines, so the live design puts HTCondor server and clients in Podman
containers and lets Condor own the network, the queue, ranking, and
dispatch, while farmd keeps profiles, the executor, and the records.
Workers split into internal and approved-only tiers by what data they may
receive, with classification judged before anything transfers, warm state
feeds Rank, and the reference backend stays local. None of that is built:
there's no live pool, no launcher socket, and no tier in the submit body
yet, and executor grants still refuse in the wrapper until each one has a
live proof. The replan, including a migration that keeps the live
reference farm running through every step, is in
ai_docs/plans/2026-12-16-farm-ci-htcondor-replan.md.
## Cache custody

`farmd adv accept-cache --journal FILE --slot DIR --store DIR` proves one
wrkslots cache custody transfer, and it's the proof that transfer
deletes on. The command reads the journal strictly, checks it against
the slot and explicit custody store you pinned, and re-hashes both
the current slot and `STORE/objects/<sha256>`. Both trees matter,
because a stale journal over a recreated slot still has its old
destination hashing correctly; that refuses as
`cache-custody-stale-journal`, while a torn or tampered destination
refuses as `cache-not-proved`. The tree identity carries raw path
bytes, kinds, modes, modification times, lengths, contents and
symlink targets, with unreadable and special files refusing instead
of vanishing, and Python and farmd pin it to one shared vector. The
wrkslots caller runs an operator-named binary and keeps spelling the
old top-level form this cycle, which the byte-quiet alias carries.

Acceptance doesn't serve anything. The custody core isn't wired to
slot reclaim or to a live compiler-cache store, no job mounts the
copied tree, and nothing claims the tree is warm. That wiring belongs
with the caller that stops a slot's builds first and can show a real
warm build against what it moved.

## Wire, and what is not claimed

One request per connection: a small single-line strict JSON header
(`farmd/wire/v4`, at most 64 KiB, verb, token, body/blob lengths and blob
SHA-256), then the JSON body, then raw blob bytes; the response has the
same framing, so no record rides inside a header. `queue` paginates at
most 100 rows and 8 MiB of serialized rows per page; the CLI follows
sequence/worker cursors (a raw `offset` page remains), so a maximal record
cannot pass the client cap and a pruned record skips nothing. Verbs: `submit`,
`claim`, `renew`, `append-log`, `upload`, `get-blob`, `get-log`, `report`,
`cancel`, `hold`, `release`, `reorder`, `status`, `queue`, `ping`, `health` (the read-only snapshot
above), and `have-blob` (reference-wire
submit have/want: own stored inputs only, hash re-proved server-side). Transport stays separate from transactions so
the same verbs can later serve over stdio behind an SSH forced command.
Send `hold` or `release` with a body of `{"job_id":"job-000042"}`, or
`reorder` with `{"job_id":"job-000042","priority":50}`. These requests
carry no blob and use the existing authenticated wire protocol.
Malformed, oversize, or hash-mismatched input is refused before its
transaction (an expired-lease sweep may still run). v4 breaks v3 on
purpose, as v3 broke v2 over strict-schema `peaks` and v2 broke v1
over millicores, network modes, governor advertisements, and refusal
reports: a report and the record it lands in now also carry
strict-schema `timings` that a v3 peer cannot parse.
A mixed pair therefore refuses by schema at the handshake, instead of
claiming work, running it, and losing the terminal report to a field
nobody could read; upgrade the server, the workers, and the clients
together. The new binary reads old records, and default fields skip
serializing, so a retained v1 idempotency key still hashes its
identical body. The other direction doesn't hold — once a result
with timings has landed, an old binary can't read that state, so
rollback needs the pre-upgrade state copy. Classification and
`data_tier` follow the same rule without a wire bump: both skip
serializing when absent, so a legacy farm is byte-identical, and an
older peer refuses a classified body or a tiered advertisement by
unknown field rather than ignoring where content may go. Upgrade the
server, workers, and clients before configuring either.

Named gaps: static worker capacity/profiles are advertised, not bound at
enrollment (running work is server-derived; a leaked worker token can
still lie about static capacity); bulk blobs are held in RAM under their
per-verb caps and two bulk permits rather than streamed; ungoverned
host-profile CPU/memory limits are not enforced (governed and container
CPU/memory/pids are; checkout and setup are not); ungoverned host custody
is the recorded proven process group, reaped by a successor on the
same state directory, so a `setsid` descendant leaves it and the tree
keeps running through the no-successor window — a retry claimed by a
different worker first duplicates it, as a recorded container already
did (governed custody is the job cgroup, `setsid` included); a persistent local flooder can deny the pre-auth pool; credits have no per-submitter class
ACL beyond the active-job quota; `queue` shows worker records to any
submitter; wall-clock steps move leases.

Not yet, and not smuggled in as flags: the second-machine runbook as
written (one bounded 0.2.0 trial over an interactive SSH master ran
4/4 and a passive install is reported at 38 jobs, breakdown
unreconciled; strict host keys, units, linger, tunnel drop and rejoin, mixed
placement, and the 30 s default are unproven, and no fleet has run it),
TLS or SSH forced-command stdio, HTCondor on an intended network (the
loopback backend, demo, and scratch runs exist, with the
impersonator-view and exiting-window defects measured at 0.5.1,
fixed or filtered in 0.5.2/0.6.0 and not live re-proven), Docker
live, deterministic-runner jobs, governed Docker/egress/host-network
containers, IO/GPU caps, CI-service integration (one real
`validate.py --self-test` step ran on 0.2.0, 4/4 loopback jobs in
13.661 s for a step of about 0.85 s, setup dominant; that is not a CI
service or a speedup), runner populations, step-level distribution,
macOS, a Windows worker, server, or HTCondor backend (the client
exists, and no interactive shell click is proven yet), unowned
boxes, high availability. A full bundle of a
large repository is knowingly wasteful — the opt-in bundle cache kills
repeat transfer, not the per-attempt clone, and no wall-clock A/B for
it was measured; origin fetch or warm clones are a prerequisite for
validation at a useful speed. See RELATED_WORK.md for why this exists
beside HTCondor and other schedulers.
