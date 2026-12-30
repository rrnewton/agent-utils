# farmd operations: the standing deployment runbook

Enrollment, systemd user units and linger, image seeding, upgrade and
rollback, the health poll, logs, disk quotas and GC, failure recovery,
and a passive-worker checklist — for the reference pull-worker
transport only. HTCondor provisioning is HTCONDOR.md, and nothing here
stands up an HTCondor pool. "Standing" names the intent, not evidence:
read the next paragraph before following any of it.

Manual on purpose. No command moves credentials, edits `authorized_keys`,
pulls images, or installs and starts server, worker, or tunnel units
(governor recovery only stops its own dead scope), until this runbook
has run as written and a ledger/uninstall design exists. The one
exception is narrow and client-side: `farmd install` self-copies the
binary and writes `client.json` and tray autostart — a user unit and
its link on Linux, a launcher and Startup stub on Windows — and it
starts nothing, moves no credential, and enrolls nobody. This runbook
is the Linux farm, since Windows gets the client only (#3105
farmd-tray-dashboard). One bounded second-machine trial has
run (farmd 0.2.0, 4/4 jobs over an existing interactive SSH master,
with the departures in OSS_HANDOFF.md); nothing here has run on a
fleet, and that trial is not this runbook proven. A remote passive
0.2.0 install since 2026-12-13 is also reported, at 38 jobs with its
identical/differed/failed breakdown unreconciled; it is an old binary
installed by hand, not this runbook, an upgrade, or a watcher proven.

## Terminal resource accounting

On the reference server, an admin can run `farmd memory-loss --window 24h`
or `--window 7d` with the usual reference connection flags. The JSON groups
retained jobs by profile and class. Confirmed memory-limit deaths are a
share of terminal jobs. Measured CPU core-seconds lost to those deaths
are a share of attempts with CPU measurements. The coverage counts show
how many records have a known cause, timestamp and CPU measurement.
Lease expiry with no known cause remains unknown. The report covers
whatever history the server retained, and older records may lack evidence.

`farmd memory-loss --job ID` shows declared CPU, RAM and timeout and the
measurements per attempt. Linux farm-owned cgroups provide RAM peak and
cumulative CPU use. CPU peak is the largest observed rate over sampled
intervals of at least 500 ms. Attempt wall time includes setup and
collection. When measured, payload run time appears separately.

A trusted GPU profile may write `farmd-gpu-usage.json` under its work
directory with `requested_vram_bytes` for its estimate and
`peak_vram_bytes` with `source` set to `framework-allocator` or
`process-sample` for the measured peak. All values are optional and the
receipt can set `gpu_oom: true` for a fatal GPU allocation failure.
The worker also recognizes standard CUDA OOM diagnostics in a failing GPU
attempt's retained log tail. Omitted measurements remain unknown. These
estimates are for accounting and do not change scheduling or limits.

## Fleet view and load history

On the reference server, `farmd adv fleet` answers three questions as JSON:

- `farmd adv fleet now`: every worker, and the farm's totals.
- `farmd adv fleet load --window 1h|6h|24h|7d`: the totals over time.
- `farmd adv fleet jobs --window 1h|6h|24h|7d [--category NAME]`: how many jobs
  finished and how, CPU-hours, GPU-hours, and run times, for the farm and for
  each category.

It takes an admin token with the usual connection flags, or `--state DIR` on
the server itself. The portal's `/farm` page is drawn from the second form.
An HTCondor gateway answers `fleet` as unsupported.

`farmd serve` records a load sample every five minutes and keeps eight days,
in `fleet/load.jsonl` under its state directory. When retention removes a job
record, a one-line summary goes to `fleet/jobs.jsonl`, up to 16 MiB, so the
statistics reach back further than the records. History starts when a server
of version 0.65.0 or later starts, and a gap means the server wasn't running.

CPU-hours are the cores a job reserved times how long it ran. The CPU time
actually used is a separate figure, with the number of jobs it was measured
on. GPU-hours are the run time of jobs that asked for a GPU. GPU compute in
TFLOPS is whatever the workers declare as `gpu_tflops` in their configs. The
view says how many GPU workers declare it, and farmd never estimates one that
doesn't. Update the server before setting `gpu_tflops` on a worker, since an
older server refuses the field.

## Pause running jobs

`farmd mode pause` closes admissions and pauses reference-worker payloads
in their owned Linux cgroups. Use `farmd mode drain` to close admissions
and let existing attempts finish, then `farmd mode resume` to reopen
admission. The Windows tray offers Pause Now and Drain then Pause.
Linux workers that read desktop presence need delegated cgroups or a
governed executor to prove ownership of the scopes they pause.

By default jobs freeze in place. Set `farmd config set pause.class.CLASS
requeue` for time-sensitive classes, or `pause.profile.PROFILE` for an
override such as a GPU training profile. The tray shows and confirms the
affected local jobs before stopping them. `farmd mode pause --client-config
FILE` provides the same preview on a terminal with a worker-bound client
connection. `--yes` authorizes all locally configured requeues. Jobs that
missed a scoped confirmation freeze in place. A worker paired to an older
server also freezes those jobs because a fenced owner requeue is unavailable.

Requeues keep the original job and input pins. Farmd starts a fresh
generation when the job is next admitted. The accounting query reports
owner-pause requeues and their measured core-seconds separately. Frozen
attempts retain their RAM and continue renewing their lease. The server
allows up to four hours of cumulative owner-paused time per attempt.
A presence report older than 90 seconds expires to Light. A paused
reference worker keeps the existing slice caps, and lowering a subsequent
RAM limit waits until resident memory fits. Use the matching reference
server and worker versions for the paused-attempt wall clock.

## Transport choice

Shared boxes use a Unix socket carried by SSH stream-local forwarding:
`farmd adv serve --state DIR --listen unix:/run/user/UID/farmd/farmd.sock`
(substitute the state directory and UID; own mode-700 parent),
forwarded into an own mode-700 directory on the worker. Other local users
can neither squat nor connect, and no loopback signing oracle is exposed.
TCP loopback plus `ssh -L` is only for effectively single-user boxes: the
nonce proof is not channel binding, and a squatter who can reach the
origin can relay it (USER_GUIDE). A Windows client has only that second
choice, since it speaks numeric loopback TCP and refuses `unix:`
outright, so the single-user condition isn't advice it can trade away
— a forwarded port on a shared Windows machine puts the token where
the guide says loopback puts it. There's no TLS and the client doesn't
add one. Forced-command stdio and mTLS remain
later designs, not flags. Discovery stays absent: a fixed SSH host alias,
the pinned farmd key, and the SSH host key are the enrollment record.

Unverified per-box gates, in order: systemd user manager and
linger/logout survival; SSH key policy beyond that one trial (whether
`authorized_keys` restrictions, stream-local forwarding, or
certificate-only auth apply — an unrestricted key on a worker is a shell
credential and must be named as such); local versus network home/state
(flock, fsync, sockets, container storage); rootless Podman in a user
service without a login session; cgroup v2 delegation and
`systemd-run --slice-inherit`, including whether stopping a governed
worker service stops the scope it re-execed into; registry egress; bundle size against the
512 MiB wire cap and in-RAM blobs.

## Mint tokens without truncating one

Only token hashes are stored, so never redirect a mint straight at its
destination: the shell truncates that file before mint can refuse an
existing ID, and the original token is then unrecoverable. Use the
`mint_token` helper in QUICKSTART.md (also `farmd quickstart`), which
refuses an existing destination, including a dangling symlink, and
renames a fresh temporary file only on success. Set its `STATE` to the
server state directory in use; the value there is the unit-template
default. If a token file is lost, the token cannot be recovered from
its hash: drain the worker, revoke that ID, mint a new token, and
restart the client with the new file.

Credentials are state, not configuration. Client tokens live in
`~/.local/state/farmd/credentials/` — their own directory, mode 700,
files mode 600 — never under `~/.config` and never inside the server
state (identity and token hashes) or a worker `state_dir` (attempts
and bundles). The non-secret worker config stays in `~/.config/farmd`,
and the split is the point: config is meant to be carried between
hosts, a bearer token is per-host and per-role, and one token per box
only bounds a leak if the file actually stays on that box. Home
directory sync is built to carry `~/.config`, and mode 600 does
nothing against sync, which runs as the owner. `.local/state` is a
convention, not a guarantee — some sync setups carry it too — so
before minting, verify the credentials directory is on a local
filesystem and excluded from home directory sync, shared filesystems,
and archives or backups you have not chosen, and give the server
state, identity included, the same check. Farmd cannot detect sync
and does not pretend to. A token that has been in a synced or
archived tree is revoked and re-minted to the new location, never
just moved: moving the local file does not unreplicate anything
(the migration below).

Existing installs are not moved by code, and nothing in farmd moves,
reads, or logs an existing token to migrate it. A token that has been
in a synced or archived tree — or one you cannot prove was not — is
compromised, not misplaced: drain, revoke, mint again to
`~/.local/state/farmd/credentials/` (700/600, verified local and
unsynced first), and restart, exactly as rotation below reads; delete
the old local copy only after the revocation, knowing deletion
unreplicates nothing. Only a token provably never synced, shared, or
archived may simply be relocated there, its unit re-rendered (or its
`--token-file` corrected) and reloaded. Check the server state and
identity for the same exposure; a synced identity has no rotation
command and is the owner decision the credential-leak entry names.
`doctor` does not warn about a config-tree token: it takes only
`--config` and knows no token path, and #3078
farmd-credential-location records why that warning was declined
rather than guessed at.

## Enroll a worker (manual)

1. On the server, mint one token per box with that helper, after
   verifying the credentials directory and server state are local and
   excluded from sync, shared filesystems, and unchosen archives
   (above). Move a worker token by SSH stdin, never argv or a shared
   filesystem; save it mode 600 on the worker in
   `~/.local/state/farmd/credentials/` (mode 700, likewise verified),
   never `~/.config`. Pin `farmd adv identity --state "$STATE"` output
   out of band.
2. Write the worker config with a non-empty `allowed_submitters`, local
   state, the veto file present, and (for a donor box) a governor profile
   whose base is the machine. Worker totals are asserted in config, not
   detected, so set values the machine can really give. Keep the veto
   until doctor and ping pass.
3. `farmd adv unit-templates` prints server, tunnel, and worker user units;
   edit absolute binary/config/state/socket paths and `PATH`, install by
   hand. The tunnel wants `BatchMode`, `ExitOnForwardFailure=yes`,
   `StreamLocalBindUnlink=yes`, server-alive, strict host keys. Do not
   trust that option alone: in the second-machine trial, which used SSH
   reverse forwarding, it left a stale socket on the remote (worker)
   box. The printed tunnel runs the other way — on the worker, `-L`
   binds the worker-side `--socket` path (default `%t/farmd/farmd.sock`)
   and forwards to `--remote-socket` on the server — and as printed it
   has no unlink step, only the `install -d` `ExecStartPre`. The
   operator must add one before the `ssh` bind: a second
   `ExecStartPre=/usr/bin/rm -f "<worker-side --socket path>"` in the
   worker's tunnel unit, the left side of `-L`, substituted if
   `--socket` was changed. Never `rm` the right side:
   `--remote-socket` (default `/run/user/UID/farmd/farmd.sock`) is the
   server's live listening socket on the server box, even where the
   two defaults spell the same path on different machines. The state
   directory must be mode 700; farmd refuses a mode-755 one by name.
4. `farmd doctor --config FILE` — a governed config's probe writes
   under `state_dir`, creates an absent root mode 700 as the worker
   would, and names an existing wider one `state-permissions` with a
   nonzero verdict, neither chmodding nor probing under it, so this
   doctor-then-worker order is safe on purpose — then `farmd adv ping --server
   unix:/abs/path --server-key HEX --token-file FILE` with the worker
   token (claims nothing; substitute the forwarded socket, pinned key,
   and token file), then remove the veto and submit one small job.

Drain is the veto file, wait for running attempts to finish, then stop;
queued jobs remain queued. "Finish" is observed, not assumed:
`farmd queue` shows no running attempt on that worker, and the worker
journal has no attempt still reporting. A vetoed worker still polls and
advertises, so the queue can say it is vetoed. There is no SIGTERM drain
or config reload — every config, token, image-profile, or binary change
below is a restart — so an abrupt stop abandons attempts to lease expiry.
Revocation (`farmd adv token revoke --state DIR --id ID`) refuses new
requests at once but does not stop a running attempt (its later report
refuses); rotation is drain, revoke, mint again — revocation removes
the record,
so the same ID may be re-minted, to a fresh destination file, never
over the old one — and restart with the new file. Check `farmd adv
token list --state DIR` first rather than guessing an ID's state. There are no token
expiries, capacity bindings, enrollment ledger, or server-key rotation
command; a leaked worker token can lie about static capacity, and one
token per box is what makes revoking one box possible at all. Keep the
operator's own enrollment record — box role, token ID (never the token),
pinned server key, SSH alias and credential, binary commit, config and
image digests, operator and watcher — because farmd keeps none of it.

## Standing units and linger

No unit below has run as written on a second box. The templates are
print-only and the sequence is the operator's, so treat the first
standing box as the trial that proves or corrects this section, and
record every departure.

`farmd adv unit-templates` prints three user units; pass the real values
(`--binary`, `--state`, `--config`, `--socket`, `--remote-socket`,
`--ssh-host`, `--token-file`, `--server-key`) instead of editing
placeholders by eye, then split the output by hand into
`~/.config/systemd/user/farmd-server.service` on the server box and
`farmd-tunnel.service` plus `farmd-worker.service` on each worker.
Never install all three everywhere.

The printed units keep the old spelling in `ExecStart`, `farmd serve`
and `farmd worker`, and that's deliberate for this cycle rather
than something to correct by hand. A print-only template names
whatever binary the operator gave it, an installed unit outlives an
upgrade and a downgrade alike, and the hidden alias is byte-quiet,
so the unit's output doesn't change and no note appears where stderr
isn't a terminal. The portal, which upgrades separately from the
binary it was pointed at, and installer-written units and launchers
keep the old spelling for the same reason. Commands in this runbook
that a person types use `farmd adv ...`; units, templates and other
machine argv don't, and a unit somebody already installed needs no
edit at all for the tiering. Points the templates cannot decide:

- One `--socket` spells both the server's listening path and the
  worker's forwarded path, each on its own box (the default `%t` is
  that box's user runtime directory); `--remote-socket` is the server's
  path as the worker's `ssh` must name it, so it is a literal
  `/run/user/UID/farmd/farmd.sock` with the server account's UID, not a
  specifier. Add the worker-side unlink `ExecStartPre` from enrollment
  step 3 — the template does not carry it.
- The server unit carries no quota flags, so the printed unit runs
  every `adv serve` default (disk section below). A standing farm that
  wants other bounds writes them into `ExecStart` explicitly and
  records them; a default nobody chose is still a decision.
- Only the worker unit sets `PATH` (`/usr/local/bin:/usr/bin:/bin`).
  Git, the container runtime, and for a governed worker `systemd-run`,
  `loginctl`, and a fusermount must resolve on it, as must `fuse2fs`
  unless the config's absolute `fuse2fs_path` names a pinned binary
  (a set pin has no `PATH` fallback; the unit's `PATH` still carries
  `mkfs.ext4`'s discovery and fusermount), and the
  profile programs must exist where the config names them; a login
  shell's `PATH` proving them proves nothing about the unit.
- The tunnel's `ssh` is `BatchMode` with strict host keys: it prompts
  for nothing, ever. The alias in the worker account's SSH config must
  therefore already name the host, account, dedicated identity file,
  and a `known_hosts` entry provisioned and verified out of band, and
  the key must be usable unattended — an agent or passphrase the unit
  cannot reach is a tunnel that fails only after logout. Whether the
  server account accepts a credential restricted to this forwarding is
  a per-site question this runbook does not answer; until a restriction
  is proven to still carry stream-local forwarding, name the credential
  what it is, quite possibly an unrestricted shell credential, and
  scope the account accordingly.
- Restart policy as printed: the tunnel restarts always, every 5 s,
  with no start limit, so a bad host key or credential is a journal
  line every 5 s rather than a failed unit; the server and worker
  restart on failure, at most 10 starts in 60 s, then stay failed until
  `systemctl --user reset-failed` and a fresh start. The keys sit in
  `[Unit]`, where systemd reads them; a unit installed from an older
  template carries `StartLimitIntervalSec` in `[Service]`, where it
  is ignored, and keeps that unbounded loop until it is re-rendered
  and `systemctl --user daemon-reload`ed — farmd updates no unit
  itself. The worker
  `Requires` the tunnel. A governed worker re-execs into its own delegated scope, and whether
  stopping its service stops that scope is one of the unverified gates
  above — after any stop, look for the scope, containers, and mounts
  before believing the box is quiet.

Linger decides whether any of this survives logout or starts at boot. A
user manager without linger starts at first login and may stop at last
logout, taking the units and the runtime directory the sockets live in.
Check, and get the account owner's or administrator's decision before
changing it — enabling linger may need privilege the account does not
have, and site policy may refuse it:

```bash
loginctl show-user "$USER" -p Linger
# Only with that decision, and only where policy allows:
loginctl enable-linger "$USER"
```

`Linger=yes` is a setting, not proof. Rootless Podman without a login
session, cgroup v2 delegation under a lingering manager, the governor's
login probe reading a box with no session (`allow_no_session_idle` is a
config decision, not a default to discover), and a network home that is
not mounted at boot are all per-box unknowns. A box that cannot have
linger is a worker only while someone is logged in, and must be
described and scheduled as exactly that.

First start, in order, with the veto file present throughout: install
the units, `systemctl --user daemon-reload`, enable and start the server
on the server box, then on the worker `farmd doctor --config FILE`,
start the tunnel, `farmd adv ping` through the forwarded socket with the
worker token, and only then enable and start the worker. Confirm in
`farmd queue` that the worker advertises as vetoed with the capacity and
profiles its config asserts — asserted, not detected — then remove the
veto and submit one small job. Enabling is what makes a unit standing;
a unit started but not enabled silently does not come back, so check
`systemctl --user is-enabled` for each one you mean to keep.

```bash
systemctl --user daemon-reload
systemctl --user enable --now farmd-tunnel.service   # worker, after doctor
# farmd adv ping through the forwarded socket here, veto still present
systemctl --user enable --now farmd-worker.service
systemctl --user status farmd-tunnel.service farmd-worker.service
```

## Image provisioning

The shipped worker never pulls or prunes (the image-GC policy module is
unwired: no runtime adapter, pull path, or worker pass calls it). The
operator pre-seeds a real image, by name and exact digest for the worker
architecture, into the profile's storage (the runtime default when no
`storage_root` is set; this form is for a profile that sets one). No
image is chosen for the reader here:

```bash
# Set STORAGE_ROOT to the profile storage_root, IMAGE to name@sha256:64hex,
# and WORKER_CONFIG to the worker config path first.
: "${STORAGE_ROOT:?}" "${IMAGE:?}" "${WORKER_CONFIG:?}"
podman --root "$STORAGE_ROOT/root" --runroot "$STORAGE_ROOT/run" \
  pull "$IMAGE"
# Doctor inspects the runtime and image and names the gaps it can see.
farmd doctor --config "$WORKER_CONFIG"
```

Toolchains and dependencies must be in the image or the checkout:
`--pull=never`, no network by default, two host bind mounts by default
(`/work` writable, `/checkout` read-only), a read-only image root unless
a subordinate identity profile names otherwise, and a bounded
tmpfs `/tmp`. A container job must declare CPU and at least 8 MiB of
memory, and ungoverned container disk has no hard quota (a governed
`/work` is a sized ext4 image, below). Use a versioned
profile name per image per box (config never reloads), keep the previous
digest for rollback, and budget disk for root plus attempt work;
bundle-cache eviction is wired, image GC is not.

Archive seeding has a measured trap, and it changes the procedure, not
just the paperwork: OCI `save`/`load` changed the manifest digest in
both recorded trials (the config id was preserved), and saving by
digest reference made the remote `podman load` refuse outright. A
profile pins `name@sha256:<64hex>`, so the digest in a worker's config
is a fact about that worker's store, and copying the source box's
digest into it configures a profile whose image is absent. Prefer a
registry pull by digest, as above, where egress and the registry allow
it. Where an archive is the only route:

1. On the source, save by tag, never by digest reference, and record
   the tag, the image's config id, its architecture, and the SHA-256 of
   the archive file itself.
2. Move the archive by a channel the operator already trusts, verify
   its SHA-256 on the worker before loading, and load it into the
   profile's storage — the same `--root`/`--runroot` pair as the pull
   above where a `storage_root` is set, the runtime default where none
   is. Seeding the default store for a profile with its own storage
   root seeds nothing the worker will find.
3. On the worker, inspect the loaded image and record the digest and
   config id that box actually has (`podman image inspect` with the
   same storage flags; the field spelling is the runtime's, so read it
   rather than scripting it blind). Equivalence with the source is
   config id plus archive hash, not the manifest digest, which is
   expected to differ. If the loaded image carries no digest a profile
   can pin, stop: do not invent one, weaken the pin to a tag, or fall
   back to a host profile to get the box running.
4. Write the worker's own digest into a new versioned profile name,
   keep the previous profile and digest until the new one has run, and
   restart the drained worker on the new config. `farmd doctor` naming
   the pinned image present is necessary, not sufficient: one small job
   on that profile is the proof, and its cold cost is whatever that job
   measures, labelled cold.

The same applies in miniature to every image change: a rebuilt image is
a new digest, a new profile name, a drain and a restart, and the old
digest stays in the store until rollback is no longer wanted — which is
disk the budget below must already hold. Two boxes running "the same"
image by archive may legitimately pin different digests for one config
id; the enrollment record says which, per box, though a pin recorded
where the image was published now travels intact by any route, below.
Cold-cost measurement remains unproven, but cached readiness isn't.
Both backends probe each configured store in the background and won't
claim or match new work to a profile whose digest isn't there, so an
unseeded box doesn't collect failures in steady state and the queue says
why the work is waiting. The reference backend goes further, since it
owns its refusals: a flipped image costs at most one attempt there.
On HTCondor an unpinned job the negotiator already matched when an
image leaves still spends its start at the launcher gate, however
promptly the digest closes; a pinned manifest claim the box can't
prove gives back typed instead, and no submit path pins one yet. Doctor
is still the operator's check before a box is trusted, and the full
preflight still runs before every job, so an image deleted between a
probe and a spawn fails by name as it always did. Nothing pulls yet.
The reconciliation plan records the digest spike, where compression at
export explained the archive trap above and the published digest
survived registry, archive, and layout routes alike, beside the
decisions pulling still waits on:
`ai_docs/plans/2026-12-20-farmd-image-reconciliation.md`.

A governed donor may run host profiles and Podman
`network: "none"` profiles in one config (`--cgroups=split` inside the
job cgroup, payload memory the declaration minus 128 MiB); Docker,
`oci-runner`, and `egress`/`host` containers refuse, `CONTAINER_HOST`
must be unset, and `doctor` names split support and the reserve before
a box is trusted with it. Split on other Podman/crun versions, a cold
store's runtime peak, and fuse2fs build performance are per-box trials,
not claims. One measured fuse2fs stack ignored `O_TRUNC` outright, so
`doctor` now mounts a minimum image under `state_dir` and probes
truncation (creating an absent state root mode 700 first, and
refusing an existing wider one as `state-permissions` rather than
probing under a root the worker would refuse), and every attempt
mount re-probes it: a box doctor refuses
for `disk-quota-unenforceable` runs no governed jobs until its stack is
fixed — ungoverned is the interim workaround, and no mount option
rescues that stack (`direct_io` is a libfuse 2 option it lacks, and
exits 0 mounting nothing; the mount identity proof refuses that) —
and its earlier governed builds are suspect (#3077
farmd-fuse-trunc-probe). The route back, where the system stack is
the affected one, is a pinned upstream fuse2fs: 1.47.3 fixed
`O_TRUNC` (`b022aca269a5`) and 1.47.4 `O_APPEND|O_TRUNC`
(`6c6ce2d0c3cb`), and `share/farmd/build-fuse2fs.sh` builds exactly
1.47.4 without root into a versioned prefix (pinned tarball sha256,
optional operator-supplied developer signature, libfuse 3 headers
from pkg-config or `FUSE3_PREFIX`; no packages downloaded, no
system path written, a prefix it did not build never overwritten).
Per box that is a supply chain to record at enrollment — tarball
hash, whether the developer signature was checked, where the
headers came from, and the prefix — and a config line,
`governor.fuse2fs_path`, absolute, refused by name at load and at
every mount if it is missing or unusable, with no `PATH` fallback.
`doctor` then probes that binary and prints its resolved path and
bounded `-V`; trust the probe, not the version, and re-run doctor
after any prefix or libfuse change. That route is measured, not
just written: on the affected host the recipe's 1.47.4 passed
doctor where the system 1.47.1 still refused, the semantics
matrix in the issue passed, and both governed suites ran full
with the pin required. Enrollment also records its costs there —
about 36 MiB of daemon RSS charged to every job's memory
declaration and uncached FUSE I/O far under the underlying
filesystem — so declarations and timeouts are sized from a trial
on that box, never carried over from an ungoverned one. Upgrading
the pin is a new prefix beside the old, doctor, then the config
line, drained like any other worker change.

## Upgrade and rollback

There is no rolling upgrade, no mixed-version claim, no state
migration command, and no proved backup or restore. The wire and the
state records are one prototype's, so the unit of upgrade is the whole
farm at once, drained. A worker left on the old binary is not a canary;
it is an untested combination, and the passive install named at the top
— an old binary put there by hand — is exactly the state this section
exists to leave deliberately rather than drift into. The `adv`
tiering isn't an exception that needs its own step in either
direction, because every moved command kept a byte-quiet top-level
alias and nothing farmd renders changed spelling, so an installed
unit runs on the new binary and would still run if you rolled back.

1. Record what is running: `farmd --version` on the server and every
   worker (a checkout install names its commit; an archive or plain
   Cargo build may not, which is why the enrollment record carries it),
   the unit files, the worker configs, and the image digests. Read the
   new version's changelog for breaking changes before draining
   anything — a config key that became required, or one the strict
   parser now refuses, is found on paper or found at restart.
2. Collect the results that matter. Retention deletes terminal jobs
   (below), and an upgrade is not a reason to discover that.
3. Drain every worker by veto, wait for no running attempt anywhere,
   then stop the workers, the tunnels, and the server. Queued jobs stay
   queued in the state directory; say in the record whether they are
   meant to run on the new binary or be cancelled first.
4. With the server stopped, copy its state directory aside, mode 700,
   on the same account: it holds the private identity and the token
   hashes, so the copy is a credential, not a snapshot to leave in a
   shared place. This copy is unproved as a restore — nothing here has
   restored one — but with no migration command it is the only rollback
   material there is. Keep each worker's old config beside its new one
   for the same reason: a strict parser refuses unknown fields, so a
   config written for the new binary may not load on the old.
5. Install the same new commit on the server and every worker
   (`rs/farmd/install.sh` from that checkout; it keeps one replaced
   binary as `farmd.prev`, drains and stops nothing, and a second
   install overwrites that one copy, so it is a convenience, not the
   rollback plan). Confirm `farmd --version` agrees everywhere before
   starting anything.
6. Start in enrollment order with vetoes still present: server, doctor
   on each worker, tunnel, ping, worker. A server that refuses its
   state by name, or a doctor that names a new gap, stops the upgrade
   here with the vetoes on — that is the point of them. Then remove one
   veto, run one small job end to end and collect it, and only then
   release the rest.

Rollback is the same sequence backwards: drain, stop, previous commit
and binary and configs everywhere, restart vetoed, one job. The hard
case is state. Do not assume an older binary can read a state directory
a newer one has written; if it refuses, or the changelog says the shape
changed, the choice is the pre-upgrade copy — losing every job, token,
and result recorded since, which must be said out loud to whoever
submitted them — or staying on the new binary and fixing forward.
Hand-editing records to make an old binary accept them is not a third
option. Tokens minted or revoked after the copy are likewise undone by
restoring it, including a revocation, so re-revoke before removing any
veto. Uninstall is drain, revoke, disable and remove the units, and
remove config, token, state, image store, and the SSH credential by
hand; there is no uninstall command and no ledger to check that list
against, so the enrollment record is the list. A server
older than 0.65.0 refuses a job record that has a category, so going back
past that version needs those records gone first. Turning the
installer's `tray_autostart` off removes only the managed tray pair,
which isn't an uninstall of anything else.

## The health poll, and a named watcher

`farmd health` prints one bounded, read-only `farmd/health/v1` JSON
snapshot: exit 0 ok, 2 degraded, 3 unavailable, JSON on stdout in all
three, and 1 for usage only — on stderr alone, or as one
`farmd/error/v1` document under `farmd --json health ...`, with the
snapshot and its codes unchanged either way. It is test-proven,
not live-pool-proven. A tray ships on Linux and Windows, and it's a
view for the person at that machine rather than monitoring: no daemon
or alerting ships, nothing pages anybody, and a red icon on a laptop
that's closed reports to nobody. A standing farm's poll therefore
stays operator machinery around one command, and a poll nobody reads
is not monitoring. Name the watcher in the
enrollment record — the person or roster a degraded farm is reported to
— before the first timer is enabled.

The tray and `adv tray --stream` keep the poll contract themselves, with
the dashboard single-flighting its tabs behind the same floor, so
they're not a reason to write a second poller at a tighter cadence.
Installing one doesn't start it, and status proves managed files
rather than a running tray — on Windows it can't even see Task
Manager's StartupApproved switch, while on Linux vanilla GNOME has
no watcher without an AppIndicator extension. No interactive Windows
shell click is proven yet, either, so don't write a Windows tray into
an enrollment record as somebody's warning path. A tray also carries
whatever token its client config names, which is the credential
question below in a new place: a submitter's tray needs no admin
token.

The contract the poll must keep (USER_GUIDE, Health and tray polling):
no oftener than every 5 s, never overlapping, back off on
`backend-busy`/`backend-timeout`, and treat exit 1 as the poll's own
bug rather than a farm state. A minute is a saner standing cadence than
the floor: the reference server reloads records per transaction and
health scans bulk entries under the transaction lock, and a client
timeout does not cancel a scan already holding it. One systemd user
timer driving one oneshot service gives the no-overlap property for
free, since a timer does not start a second copy of a running unit; the
oneshot's exit 2 or 3 marks the unit failed, which is a signal only if
something looks at failed units.

Poll from the server box, or from wherever the operator already holds an
admin token. Health is submitter-or-admin — a worker token refuses —
and storage and limits are admin-only, so polling from a worker means
putting an admin credential on every worker to save one hop. Do not.
The local governor section needs `--config` on the worker itself; read
that box with `farmd adv governor status --config FILE` when diagnosing it,
instead of widening the credential the standing poll carries.

```bash
# On the server box; substitute its socket, pinned key, and admin token.
farmd health --server unix:/run/user/UID/farmd/farmd.sock \
  --server-key HEX --token-file "$HOME/.local/state/farmd/credentials/admin.token"
```

Know what a green poll does not say. Health runs no doctor, presence
probe, or runtime call; image presence is not probed, image GC is
unwired, worker-process liveness is unknown (a fresh advertisement or
governor file is not a live process), and it does not prove a job can
run. Vetoed or frozen workers and stale records beside a fresh worker
are deliberately not problems, so a farm drained and forgotten can poll
okay. The watcher therefore also owns a periodic real check — doctor,
queue, and one small job collected end to end — at whatever interval
the farm's use justifies, and after every upgrade, image change, or
reboot anyone notices.

## Logs

Three logs, three owners, no farmd log file and no rotation of its own.

- **Unit journals** are the daemons' log, and thin ones. The server
  prints one JSON listening line and little else; the worker writes claim,
  renewal, report, custody, and disk-quota failures to stderr, with a
  down tunnel backing off to 30 s and one claim line per error streak,
  so silence in the worker journal is not health. The tunnel's `ssh`
  errors are in its own journal, every restart. Read them with
  `journalctl --user -u farmd-worker.service` (and its siblings);
  retention, size, and whether a user journal survives reboot at all
  are the site's journal policy, and a box whose journal is volatile
  loses the evidence for exactly the failures that reboot it.
- **Job logs** live on the server under the state directory, current or
  last attempt only — a fresh claim resets log and artifacts, while
  attempt history keeps the reasons — capped at 8 MiB by default with
  an explicit truncation marker. `farmd collect` writes `job.json`,
  `job.log`, and the hash-checked artifacts; that collected copy is the
  durable one, because retention deletes terminal records and logs and
  a failed final log push fails the job rather than succeeding on an
  incomplete log. Setup timings ride in the attempt reason, which is
  where a cold-versus-warm argument starts.
- **Attempt directories** stay on the worker, newest 20 finished ones
  (byte-bounded as well where governed, below), undeclared files
  included. They are diagnosis material with a short life, not an
  archive, and a host profile's attempt directory is same-UID trusted
  code's leavings; collect what matters through declared outputs.

There is no metrics endpoint, audit log, or log shipping. A token, key,
or bundle content in any of these is a bug or a profile's own doing —
health JSON carries counts and closed codes only — but job logs are
whatever the job printed, on a server other submitters' jobs also use,
so profiles must not print credentials and the state directory stays
mode 700.

## Disk budgets, quotas, and GC

Budget each box in writing before it fills, because the wired bounds
cover less than their names suggest, and the unwired one covers nothing.
Defaults here are the shipped ones (`farmd help adv serve`, USER_GUIDE);
a standing unit that changes one says so in `ExecStart`.

**Server.** `--max-state-bytes` (64 GiB by default) bounds committed
blobs plus logs, truncation markers included, and GC of orphan blobs
and logs, log bytes past their record, and crash temps runs before each
quota decision — inside the transaction, so a large state directory is
also a slow one. Records are bounded by counts instead
(`--max-queued-jobs 1000`, checked at submit, so requeues can pass it;
`--max-active-per-submitter 500`), in-flight staging by the connection
pools and per-verb caps rather than by those bytes, and blobs sit in RAM
under a 512 MiB wire cap, so the server box needs memory beside its
disk. `--retain-terminal-jobs 1000` deletes older records and logs and
the orphan blobs behind them, idempotency with them: a repeat key for a
job retention already took is a new job. Per job, logs default to 8 MiB
and artifacts to 64 MiB. Size the state filesystem for the byte cap plus
staging, records, and the pre-upgrade copy above, or lower the cap to
the filesystem — the quota refuses work by name only while the disk
under it still has room to record the refusal.

**Worker.** `disk_bytes` is asserted in config, not detected, and
admission accounting is not a quota. What is hard: a governed job's
`/work` is an ext4 image of its declared bytes (16 MiB minimum, ENOSPC
inside it), and a governed worker must declare `disk_bytes` and
`disk_quota: "ext4-image"` at all. What is not: ungoverned container
disk, the checkout, the attempt log, setup, and the image store, all
outside the declaration on every shape — a cold clone of a large tree
is disk no declaration counted. The opt-in bundle cache
(`bundle_cache_bytes`, default 0, at most `disk_bytes`) evicts
oldest-used-first on publish and at worker start, bounded by quota and
entry count, with no TTL: plaintext bundles persist until evicted or
the operator stops the worker and deletes `state_dir/bundles/`.
Admission does not reserve for it, so running declarations may still
fill `disk_bytes` beside a full cache; governed retention does reserve
the whole quota. Finished attempt directories are pruned to the newest
20, and where governed also inside the disk left by running declarations
and that cache quota; ungoverned, the bound is a count of directories
of any size, and an attempt whose custody was never proven removed is
never pruned away. One worker per `state_dir`: cache pins, retention,
and custody reap are in-process and race a second worker.
`doctor --config` now starts that budget from resolved facts: read-only
lines for `state_dir`, bundles, attempts, and each distinct profile
`storage_root` (a podman or docker profile without one named as the
runtime's resolved store, which that profile's report names when the
runtime answers, shared and unbounded; an oci-runner's store not
configured and not resolved by farmd), present or missing and never
created by the lines, `st_dev` and `statvfs` capacity and available bytes each, and
the worst case once — governed `disk_bytes + bundle_cache_bytes` with
running checkout, setup, and log, the image store, and unproven
custody outside it; ungoverned no hard disk quota. Available bytes
under the bounded sum are a named finding, not a refusal, and no
admission disk floor exists: whose free bytes a worker on a shared
filesystem may claim is still an owner decision, so read the finding
against the box's written budget rather than treating green as room.
Overlaps are refused rather than reported: a configured
`storage_root` overlapping `attempts/` or `bundles/` in either
direction, or nesting inside a distinct store, refuses the config
at load as `storage-tier-overlap` (resolved through existing
symlinks; a dangling one is `storage-tier-unresolvable`), because
retention would otherwise treat an image store under `attempts/`
as a finished attempt it may delete. A sibling under `state_dir`
shared exactly is ordinary; the runtime's own store, where no
`storage_root` is configured, remains doctor's to name. A
pre-existing symlink making `attempts/` and `bundles/` overlap in
either direction refuses by the same name even with no store
configured and the cache off (`attempts/` onto `state_dir` would put
`bundles/` under retention); `attempts/` on a separate scratch tree
is ordinary, and an unresolvable tree with no store to judge stays
doctor's unreadable finding.

`farmd adv storage audit [--state DIR] [--config FILE]` is how you size
what a farm actually holds before changing any of those numbers. It
walks each named tier under an entry cap that charges enumeration as
well as visits, attempts sharing one budget across every listing and
walk, and prints apparent beside allocated bytes with the bound each
tier really has — physical for a governed attempt image, accounting
for blobs, logs, and bundles, absent for staging, checkouts, and
ungoverned work. The reference-server half also splits blobs into
inputs, outputs, both, and unreferenced from the job records that pass
the loader's checks, and says whether staging and blobs still share
the filesystem their publish rename needs; an HTCondor coordinator's
`records/`, `cas/`, and `spool/` aren't priced, and the audit names
those markers rather than letting `logs/` read as a total. A named
tier root that's a symlink is followed and said so, so a scratch tree
outside `state_dir` prices as itself, and nothing nested is followed.
It's a separate command from doctor on purpose: governed doctor mounts
a probe image under `state_dir`, while the audit creates, mounts,
locks, and contacts nothing, never walks a Podman store, and never
reads token, identity, or credential content. A tier it couldn't
finish says `partial` or `incomplete` where that matters, custody it
couldn't prove is unknown, and no finding fails the report.

**Images are the operator's GC.** The image-GC policy module — thresholds,
hysteresis, pinned and in-use exclusions — is unwired: no runtime
adapter, pull path, or worker pass calls it, health reports it
`unwired` with no last run, and the worker never pulls or prunes. So the
store grows by every digest ever seeded until a person removes one.
Budget it for the current digest, the rollback digest, and the next
seed beside them, on a filesystem whose filling does not take the state
directory or the account's home with it where the box allows that
separation. Removal is a drained, stopped-worker act against a named
list: digests no profile in the config pins and no rollback still wants,
read from the enrollment record, never a runtime's prune-everything
flag against a store other work may share. Afterward, doctor and one
small job, because a digest removed by mistake is found by the next job
otherwise. The same discipline covers any compiler cache or scratch
tier a box already carries: farmd neither knows nor bounds it, one store
per filesystem with a budget that includes its own eviction trigger is
the box owner's arrangement, and a duplicate store is retired only after
its writers are found — deleting the store a stale environment still
writes to recreates it on the next build.

## Failure recovery

Recovery is reading records back, not a repair command. There is no
`fsck`, no state migration, no backup/restore proof, and no high
availability: one server, file-per-record state, and leases. In every
case below, preserve the journal and the records before changing
anything, and do not hand-edit state to make a refusal go away.

- **Tunnel loss.** The worker's claims back off and log once per streak;
  renewals fail, and a later server transaction expires the lease. An
  expired lease requeues while attempts remain, else ends
  `could_not_run`, and under a cancellation tombstone aborts. Expiry is
  not proof of death: the attempt may still be running on the cut-off
  box, its later logs and reports refuse as `stale-generation` and are
  recorded, and the job may therefore have run twice with one result
  accepted. Jobs whose effects cannot tolerate that do not belong here
  yet. The tunnel unit restarts itself; a stale worker-side socket is
  what the unlink `ExecStartPre` is for, and a host key that changed is
  verified out of band, never accepted by deleting `known_hosts`.
  Tunnel drop and rejoin as a standing unit is unproven — rehearse it
  on the first box (checklist below) rather than meeting it live.
- **Worker stop, crash, or reboot.** An abrupt stop abandons attempts to
  lease expiry, as above. On start the worker reaps recorded container
  and host custody and prunes attempts before claiming; a governed
  successor kills a dead predecessor's jobs, storage daemons included,
  and detaches its stale mounts. Unproven custody holds its slot until
  a restart reaps it, so a worker advertising less than its config may
  be telling the truth. After a reboot, check the units actually came
  back (linger, enablement), the runtime directory and sockets exist,
  rootless Podman answers without a login, and no recorded custody
  from before is still unreaped; then doctor, ping, one job.
- **Server stop or crash.** Queued jobs stay queued, running jobs live
  or expire by their leases, crash-left staging is cleared once the new
  server holds the state lock, and one flock keeps a second server off
  the same state. Only a refused connect unlinks a stale Unix socket; a
  live server is never clobbered. A corrupt live record refuses start
  by name — that refusal is the recovery interface, so copy the state
  aside, name the record, and decide with the job's owner rather than
  deleting records until it starts. Workers ride out a server restart
  as a tunnel loss, leases included, so restart the server drained
  where the choice exists.
- **A unit that will not stay up.** Ten starts in 60 s leaves the server
  or worker failed; read the journal before `reset-failed`, because the
  named refusal — state permissions, a config the strict parser
  refuses, an unavailable governor scope, a missing disk-quota tool, a
  token file of the wrong mode — is usually the whole diagnosis. The
  tunnel never reaches that state, so check its journal on any
  "worker vanished" report: strict host keys, an unusable credential,
  and a forwarding the server account refuses all look like a quiet
  worker from the queue.
- **Disk full.** Names first: which filesystem, and which of state,
  staging, bundle cache, attempt directories, image store, journal, or
  something farmd does not own filled it. Collect wanted results, then
  use the wired bounds — lower `--retain-terminal-jobs` in the unit and
  restart drained (a lower state cap alone frees nothing already
  committed; it only refuses more), purge a stopped worker's bundle
  cache, remove named image digests — rather than deleting blobs, logs,
  or records by hand under a running server, whose next transaction reloads them.
  A governed job meeting ENOSPC inside its own image is the quota
  working; the declaration was too small, which is the submitter's
  number to raise.
- **Credential loss or leak.** A token home directory sync, a shared
  filesystem, or an unchosen archive has carried is a leak, however
  tidy the local mode 600 looks: revoke and rotate it to the
  credentials directory above, never just move it. A lost token file
  is unrecoverable from
  its hash: drain, revoke, mint again, restart. A leaked worker token
  is revoked first and drained second if the leak is live, accepting
  that a running attempt's report then refuses; a leaked SSH credential
  is the server account owner's to revoke, and is a shell credential
  wherever the restriction was never proven. A compromised server
  identity has no rotation command: stop the farm and treat a new
  identity, and what state and tokens carry over, as an owner decision
  this runbook does not improvise.
- **Clock steps.** The server clock decides lease expiry, and a step on
  either box is among the unproven gates. A farm that misbehaves around
  a time correction is drained and restarted, and the episode recorded,
  rather than explained after the fact from lease arithmetic.

## Passive-worker checklist

A passive worker is a role, not a kind of machine: it only pulls and
runs farm jobs, with no interactive agents or lanes, no inbound
scheduling authority, a governed and capped envelope, and a named
operator and watcher. No box has yet been stood up this way as written,
so the checklist is also the acceptance record to fill in — each line
proved, departed from, or refused, with the departure named.

Before touching the box:

- [ ] Authority and status confirmed by its owner: whose it is, what
      envelope it may give, any date it goes away. A machine due to go
      away is a migration source, not a worker. Anything unlanded on it
      salvaged first.
- [ ] Operator and watcher named, and the health poll's reader decided.
- [ ] Storage arranged before anything is sized: local rather than
      network state where flock, fsync, sockets, and container storage
      need it; state, image store, bundle cache, scratch, and any
      existing compiler cache each with one owner, one byte budget that
      includes its eviction trigger, and one answer to what may be
      deleted by whom; duplicate stores' writers found.
- [ ] Decisions recorded, not discovered: linger permission, the SSH
      credential and whether its restriction is proven, host-key
      provisioning, governor profile and `allow_no_session_idle`,
      bundle cache on or off, and what work the box may take. No
      privileged flag: a profile's device grants are default-empty
      and allowlisted (`/dev/kvm` only, ungoverned rootless Podman),
      and a workload that needs one is its own go/no-go on this box —
      named workload, owner security call, and the recorded probe
      re-run here — not a flag flipped because the field exists. A
      subordinate identity profile is the same kind of call: governed
      Podman for named submitters, subordinate ranges that cover the
      size on this box, a `TMPDIR` ancestry crun can walk (doctor
      refuses a mode-700 ancestor by name; unset in a unit is fine),
      and the disposable mapping proof re-run here
      before a standing worker carries one. The writable root's overlay
      sits outside the disk declaration, so enabling one also wants a
      quota or a recorded decision with the image store on its own
      filesystem, a checkout the builder can actually read under
      this worker's umask, and memory declarations sized for both
      halves of the `/build` contract, since it's kernel tmpfs rather
      than declared disk: the tree fits the payload minus farmd's
      heap-and-init reserve (a third of the payload, at least 128
      MiB, and a governed payload loses the runtime reserve first),
      and heap, init, slab, and the other tmpfs bytes stay inside
      that reserve. Declaring the tree plus heap as a single sum
      isn't enough by itself, and a declaration the reserve would
      swallow refuses as `build-mount-memory-under-reserve` rather
      than planning.

Standing it up, each step from the sections above:

- [ ] Same binary commit as the server; worker token minted
      non-destructively, moved by SSH stdin, mode 600 in
      `~/.local/state/farmd/credentials/` (700, verified local and
      excluded from sync and unchosen archives, server state too);
      server key pinned
      out of band; non-empty `allowed_submitters`; veto present.
- [ ] Image seeded into the profile's own storage, the digest this box
      actually holds pinned in a versioned profile, config id and
      archive hash recorded where an archive was the route.
- [ ] Tunnel and worker units installed with real values and the
      worker-side unlink, enabled, linger checked; doctor clean, ping
      through the forwarded socket, vetoed advertisement seen in the
      queue, then one small job collected.
- [ ] Health poll running from the server side, and the watcher has
      seen the counts move when this worker stops — a stale record beside
      a fresh worker is not a named problem, so exit 0 alone is not that
      evidence.

Accepted only on evidence, at the 30 s connection deadline rather than
a raised one:

- [ ] Logout survival, and reboot survival where linger was granted:
      units back, rootless runtime answering with no login session,
      governor scope delegated, one job run after each.
- [ ] Tunnel loss and rejoin rehearsed: lease expiry observed, the
      requeued job's outcome named, no stale socket wedging the restart.
- [ ] Mixed placement: work placed by the farm across this box and
      another, not pinned to it by labels.
- [ ] One real job of the kind the box exists for, measured cold first —
      bundle bytes, setup timings from the attempt reason, peak scratch,
      what was warm said out loud — and zero residue, or residue named
      and bounded, across success, failure, timeout, and cancel.
- [ ] Upgrade and rollback rehearsed or explicitly deferred, with the
      state copy and old config where the record says they are.

Until a box has that record, call it what it is: a trial, a hand-run
worker, or an old binary running jobs — all useful, none of them a
standing deployment, a tier, or a speedup. Timings from one box or one
run claim no speedup; a breakdown that does not sum claims no rate. What
remains unbuilt is listed in OSS_HANDOFF.md, and the detailed rules,
defaults, and non-claims are in USER_GUIDE.md.
