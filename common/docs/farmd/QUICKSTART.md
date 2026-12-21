# farmd quickstart

Work stays on the machine that wanted it, even when another machine is
idle. `farmd` spreads whole runs over pull workers that only dial out. The
farm decides placement. Each worker decides admission from its config,
veto file, current accounting, and, for governed profiles, foreground
presence. Jobs name a worker-configured profile, never a command. Fenced
leases, capped durable logs, and declared artifacts bring the result back.

This is an experimental trusted-machine prototype. The farm itself —
server, workers, governor, HTCondor — is Linux, while Windows gets
the client only: the job verbs, health, dashboard, tray, installer,
and uninstaller, talking to a reference server directly over HTTPS
(using a pinned Ed25519 server key and one-time `farmd1_` connection
codes) or over numeric loopback TCP via an SSH forward ("The tray, the
dashboard, and Windows" below). Local queue,
bundle, container, and governor paths have local proof; HTCondor's
shipped demo is one loopback container job, beside a scratch loopback
run of 3 simultaneous container jobs on HTCondor 26.1.0 (HTCONDOR.md).
The reference server listens on numeric loopback or a Unix socket and
can optionally expose an authenticated HTTP bridge (`--http-listen`)
behind a TLS reverse proxy; every request still verifies the server's
pinned Ed25519 identity before sending a bearer token. A
worker is trusted to run the job and report the result honestly. Submitted
code is trusted too: a profile name is not provenance, and a container
does not make hostile code safe. Do not use this for public or untrusted
donors.

A bundle job runs one committed tree. Dirty files, submodule contents,
and LFS objects are not fetched. The server assigns the bundle hash at
submit; the worker checks that hash, then HEAD, tree, and cleanliness. A
mismatch is could-not-run, not a test failure. Keep the first bundle
small. The wire cap is 512 MiB, artifacts default to 64 MiB per job, logs
default to 8 MiB, bulk blobs sit in RAM, and there is no streaming or
resume. Every attempt's reason times setup (`fetch`, `hash`, `clone`,
`checkout`, `verify`); `bundle_cache_bytes` in a worker config (default 0,
off, at most `disk_bytes`) opts a trusted pull worker into a quota-bounded
cache under `state_dir/bundles/`, where plaintext bundles then persist
until evicted or purged — see the user guide before turning it on. No
wall-clock A/B for that cache was measured and the per-attempt clone
remains, so it is not a speedup claim. The server connection deadline bounds each ordinary transfer
phase; it defaults to 30 seconds.

To build and run the farm you need Linux, Git, Bash, GNU coreutils, a linker, and Rust 1.85 or
newer; `install.sh` is that Linux from-checkout path, and it isn't a
way to get a Windows binary. There is no crates.io package or static binary release yet, and
no distribution has a clean-clone, clean-prefix install record yet —
the steps here are the known requirements, not a tested clean install.
Ubuntu 24.04's apt Rust is 1.75, below the floor, so take Rust from
[rustup](https://rustup.rs) there (toolchain 1.85.0 or newer) rather
than from apt; the system packages are the linker and its headers, Git,
and certificates:

```bash
sudo apt-get update
sudo apt-get install -y git gcc libc6-dev ca-certificates curl
# then install rustup from https://rustup.rs; afterwards, in this same
# shell, put it on PATH and select 1.85.0 or newer:
. "$HOME/.cargo/env"
rustup toolchain install 1.85.0
rustup default 1.85.0
rustc --version
```

Other distributions need the equivalents. A first build needs the
locked crates in a cache or on the network. The install script pins its
target directory and the rustc host triple, so Cargo configuration
cannot move the binary it copies.

```bash
git clone https://github.com/rrnewton/agent-utils
cd agent-utils
FARMD_COMMIT=$(git rev-parse HEAD)
printf 'farmd commit %s\n' "$FARMD_COMMIT"
rs/farmd/install.sh
export PATH="$HOME/.local/bin:$PATH"
farmd --version
farmd quickstart >/dev/null
```

Record that commit. On every other machine, check out the same commit
before installing. An install from a checkout names its commit, and a
dirty tracked tree, in `farmd --version`; an archive or a plain Cargo
build may say the commit is unknown, so record it either way.

The bundled demo needs no container runtime. It starts one loopback server
and two host workers, submits eight synthetic one-second jobs, collects
each output and log, and prints the split and wall time. It proves neither
SSH nor a container nor the governor. Use a fresh directory for every
run, as here; a reused directory already holds the demo token IDs.

```bash
"$HOME/.local/share/farmd/demo.sh" "$(command -v farmd)" "$(mktemp -d)"
```

There is deliberately no copy-and-paste manual farm here: a server, a
worker, a strict-JSON worker config naming a real profile program, a
container image chosen and seeded by exact digest where one is used, and
tokens each live in their own terminal or unit, and the one
second-machine trial used a harness over an existing interactive SSH
master, not a manual sequence anyone followed end to end; no tested
one-box manual sequence ships either, so an unrun copy-paste would be a
guess. OPERATIONS.md is the enrollment runbook, labelled with what that
trial did and did not prove; USER_GUIDE.md has the config shape, whose
totals are examples to lower, not detected facts. Two profile traps are
worth knowing before you assemble one: argv placeholders are
`{checkout}`, `{work}`, and `{job_id}` only, so an inline script
containing any other `{...}` or an unclosed `{` refuses (a lone `}`
passes) — bake the runner into the image or a script file — and OCI
`save`/`load` archive seeding changed the manifest digest in both
recorded trials (OPERATIONS.md), so record the digest on the box that
will run it.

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
(OPERATIONS.md has the migration).

When you follow it, mint tokens non-destructively — a plain
`farmd adv token mint ... > me.token` truncates the only copy before a rerun
is refused:

```bash
STATE="$HOME/.local/state/farmd/server"
mint_token() {
  local id=$1 role=$2 file=$3 tmp
  if [ -e "$file" ] || [ -L "$file" ]; then
    echo "refusing to replace $file" >&2; return 1
  fi
  install -d -m 700 "$(dirname "$file")" || return 1
  tmp=$(mktemp "$file.tmp.XXXXXX") || return 1
  if farmd adv token mint --state "$STATE" --id "$id" --role "$role" >"$tmp"; then
    chmod 600 "$tmp" && mv "$tmp" "$file"
  else rm -f "$tmp"; return 1; fi
}
mint_token me submitter "$HOME/.local/state/farmd/credentials/me.token"
```

The helper creates (or tightens) the destination directory to mode
700 regardless of umask. Call it once per identity, with that
identity's role and file under `~/.local/state/farmd/credentials/`, and run
mints for one destination sequentially: the check-then-rename is not
atomic against a concurrent writer of the same file.

If a token file is lost, the token cannot be recovered from its hash.
Drain the worker, revoke that ID, mint a new token, and restart the client
with the new file.

On Linux, the same six client verbs also run on HTCondor, picked by one config file
(`--backend-config FILE` instead of the reference options), with the
execute box running only its own configured profiles through
`farmd htcondor wrapper` — protocol that HTCondor starts, so its
spelling hasn't moved under `adv` and running it there refuses. The
shipped demo is one real container job on
a loopback IDTOKENS pool, keyless execute box, observed on HTCondor
25.0.15; scratch loopback runs on 26.1.0 ran 3 container jobs
simultaneous and found two defects measured at 0.5.1, the
exiting-window wedge fixed in 0.5.2 and the impersonator queue view
filtered in 0.6.0, both fake-schedd tested and not live re-proven,
with residuals named (HTCONDOR.md).
The demo needs rootless Podman, `cc`, Python 3, and an unpacked
upstream HTCondor tarball at the last argument
(`usr/{bin,sbin,lib64,libexec,share}` and `etc/condor`). Bring your own
tarball: no fetch URL, version pin, or hash for it ships here yet,
unlike the digest-pinned official images in HTCONDOR.md. It builds a
scratch guest image locally and pulls nothing:

```bash
python3 rs/farmd/htcondor-demo.py ~/.local/bin/farmd "$(mktemp -d)" /path/to/condor
```

common/docs/farmd/HTCONDOR.md has the wiring, data path, and gaps
(the intended network first). Those loopback runs are wide-area-shaped,
not wide-area proof.

## The tray, the dashboard, and Windows

A bare `farmd adv tray` runs a real tray on both platforms, from the one
typed state `adv tray --once` prints and `adv tray --stream` polls as JSON
lines. It keeps health's poll contract (five-second floor, backoff
while the farm is sick), goes red when the backend doesn't answer,
amber degraded, green busy, and grey idle, and its menu holds "Open
dashboard", "Refresh", and "Quit tray" and nothing that mutates the
farm. Refresh can't break the poll floor, since repeated clicks
shouldn't drive health requests faster than the dashboard may, and
quitting stops only the tray. On Linux the tray is
`org.kde.StatusNotifierItem` with a D-Bus menu, spoken directly over
the session bus socket, so a headless box loads no toolkit and the
verb refuses by name where no session bus or no watcher answers;
vanilla GNOME has no watcher without an AppIndicator extension. On
Windows it's `Shell_NotifyIconW` in the legacy callback encoding,
chosen on purpose: a left click opens the dashboard, a right click
shows the menu, the code re-adds the icon when Explorer announces it
restarted, and a shell that refuses the first icon is a named
refusal rather than a process drawing nothing, while a refusal after
the icon has landed once keeps the tray running and trying again,
since a Startup stub restarts nothing. Keyboard selection
isn't claimed, because that's exactly what the newer encoding would
need a real machine to prove.

Opening the dashboard doesn't put its bearer token in another
program's arguments. The tray starts one dashboard child — another
click within five seconds coalesces into it, a later one replaces it afresh —
and hands the system opener (`xdg-open` on Linux, `ShellExecuteW`
on Windows) a URL whose fragment carries a single-use code that
lives a minute. The page exchanges that code once, over loopback,
for the token, so a code somebody reads in passing is worth one
race against the browser that's already starting.

`farmd install gui --request FILE` is the visible installer: a
loopback walkthrough in the browser, reached by the same kind of
single-use code, that draws the plan and then six steps as they happen —
copy farmd, write the client config, write the tray file, enable
the tray, ask the farm how it is through the config just written,
and read the finished setup. It applies only when you click;
`--yes` applies headlessly, and `install plan|apply|status` is the
same transaction without the page. A failure partway restores the
exact previous set, a repeat with the same request changes nothing,
and credentials stay out: the request names a token file you already
hold, the backend never mints or copies one, and plan, apply, and
status don't read it, though the walkthrough's health step does,
because that's real health and health has to authenticate. The
installer self-copies the binary you ran it from, so on Windows you
start from a Windows binary you already have; nothing here
downloads one. Directories that overlap until two of the four files
would be one path refuse by name — on Windows that includes a Startup
folder that's really the config directory, however you spell its case
— and installing starts and stops nothing, so a tray that's already
running keeps the old binary and the old config, dashboard clicks
included, until you quit it and start it again.

Every path in the request is yours to supply, absolute and already
expanded — farmd generates no home layout and expands neither `~`
nor `%LOCALAPPDATA%`. Typical Linux values are a prefix under
`~/.local`, a config directory under `~/.config/farmd`, and
`units_dir` at `~/.config/systemd/user`, where autostart is a
`farmd-tray.service` user unit plus its enabled link under
`graphical-session.target.wants`. Typical Windows values put the
prefix and config under `%LOCALAPPDATA%\farmd`, with `units_dir`
naming the per-user Startup folder
(`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Startup`), where
autostart is a managed `farmd-tray.cmd` launcher beside
`client.json` and a small Startup stub that calls it; the launcher
passes `--detach-console`, which both platforms accept and Linux
ignores. Those installer-written files keep the old `tray` spelling
for this cycle, because machine argv outlives a downgrade and a
hidden alias carries it; a tray you start yourself is `farmd adv
tray`. Status is read-only and executes nothing. On Linux it
reads the enabled link rather than asking systemd whether anything
runs, and on Windows it proves the managed files' exact bytes, not
Task Manager's StartupApproved switch — a tray you disabled there
still reads enabled here, and that switch stays yours.

Windows scope, plainly: there's no Windows worker and no Windows
server. The job verbs (`submit`, `status`, `queue`, `cancel`,
`hold`, `release`, `reorder`, `wait`, `collect`), health, dashboard,
`mode`, `config`, install, uninstall, `machine-service`, the
embedded guides, and an `adv` that runs `ping` and `tray` speak
directly over HTTPS
(`https://host/farm-api/v1`, verifying the pinned Ed25519 server key
before sending a token) or over numeric loopback TCP through an SSH
forward as an advanced option.
The usage and the `adv` listing name the farm's own commands as
absent beneath the ones that run. Server and worker commands,
governor and storage, token and identity, and HTCondor refuse
as `windows-client-only:` under either spelling, and `doctor`, which
stayed at the top level, refuses the same way by its own name, though their help
stays readable behind that refusal, as do
`--backend-config`, `--config`, and a `worker_config` or
`backend_config` in `client.json`; a `unix:` server refuses as
`unix-socket-unsupported:`. A token file is judged by its DACL
instead of a mode: no null DACL, and no allow entry beyond the
owner, SYSTEM, and Administrators may carry a way to read it.
The user guide's "Dashboard and tray" and "The installer" have the
exact rules.

## What to know next

- Every farmd connection starts with the server signing a fresh client
  nonce. The client verifies the pinned `--server-key` before sending a
  token. That stops a squatter acting alone. It is not channel binding:
  an attacker who can also reach the genuine server can relay the nonce
  and then read the plaintext connection.
- A non-loopback, non-Unix `--listen` or `--server` refuses by name. Use
  loopback TCP only on an effectively single-user machine. On a shared
  machine, use a Unix socket in an own mode-700 directory, carried by SSH
  stream-local forwarding; Windows hasn't got that option, which is a
  reason to keep its forwarded loopback to machines you trust with
  the token. The SSH host key, SSH key authority, token
  custody, and worker config are part of the boundary.
- Tokens are 256-bit, hash-stored, and role-bound. They do not expire, bind
  capacity, encrypt traffic, or stop a running attempt when revoked.
- If a worker stops renewing, a later server transaction expires its lease.
  The job requeues only while attempts remain and it was not cancelled;
  a worker still has to fit and admit it. Logs, uploads, and reports
  from a stale generation are refused and recorded. Lease expiry does not
  prove every process on the old worker is dead.
- A Podman profile runs one recorded, digest-pinned container per attempt.
  The job must declare CPU and at least 8 MiB of memory. Network `none` is
  the default, no runtime socket is mounted, `/work` is writable,
  `/checkout` is read-only, the image root is read-only by default, and `/tmp` is a
  bounded tmpfs. Ungoverned container disk has no hard quota. The shipped worker
  never pulls or prunes an image (the image-GC policy module is unwired),
  so the operator seeds the exact digest first. Docker is unproved live,
  egress is experimental; governed Podman `network: "none"` runs
  `--cgroups=split` in the job cgroup over the ext4-image `/work`, and
  governed Docker/egress/`host` containers refuse by name.
- `farmd doctor --config FILE` starts no job or container and pulls
  nothing. It inspects configured runtimes and images and names the gaps
  it can see, and prints read-only storage lines for the config's tiers
  (present or missing, filesystem, capacity and available bytes, and
  the worst-case arithmetic; available bytes under the bounded worst
  case are a finding, not a failure). It does not prove SSH, the
  server, Git, a profile program, or a real job.
- `farmd adv storage audit --state DIR --config FILE` (either role alone is
  fine) prints what each storage tier actually holds, apparent beside
  allocated bytes, and whether its bound is physical or only
  accounting, following a symlinked tier root and saying so. The audit
  mounts and creates nothing, so it's the safe way to size a live farm;
  doctor's governed probe isn't. `--state` covers the reference server
  only, not an HTCondor coordinator.
- `farmd health`, with the reference options (or, on Linux, `--backend-config FILE`),
  prints one bounded, read-only `farmd/health/v1` JSON snapshot (exit 0
  ok, 2 degraded, 3 unavailable, 1 usage). Poll it no oftener than every
  5 s and never overlap polls. Health is test-proven rather than
  live-pool-proven, and it does not prove a job can run.
- `farmd dashboard`, with health's options, serves that snapshot as a
  read-only loopback page in the binary: running and queued, caps,
  workers, storage (a Windows client has no local worker tiers to
  show, and says so), and the panels farmd can't fill yet, named
  rather than zeroed. The printed URL
  is a credential, since its fragment carries a per-process token, and a
  tab that stops hearing from farmd says how old its last snapshot is
  instead of staying green. A bare `farmd adv tray` draws that state in the
  Linux session bus tray or the Windows notification area, and
  `--once`/`--stream` print it instead (above).
- `farmd --help` keeps the top level to the two first days —
  submitting work, and running a machine, beside these guides — and
  says the same thing this page does about maturity. The operator
  commands live flat under `farmd adv`: `serve`, `worker`, `token`,
  `unit-templates`, `storage`, `governor`, `tray`, `ping`,
  `identity`, `accept-cache` and `htcondor`, and bare `farmd adv`,
  `farmd adv --help` and `farmd help adv` print one listing.
  `hold`/`release`/`reorder`, `mode`, `config`, `uninstall`,
  `machine-service` and `doctor` stay at the top. Every moved command
  keeps its old spelling as a hidden alias that never touches stdout
  and notes the new spelling on stderr only at a terminal, so units,
  the portal, installers and captured streams don't break; rendered
  units, templates and installer files therefore still show the old
  spelling on purpose, while a command you type uses `adv`. Inside
  `adv` alone, the shortest unambiguous prefix works and an ambiguous
  one lists its candidates and exits 1, though scripts spell commands
  in full and neither the top level nor a subcommand prefixes.
  `adv htcondor` teaches `attrs`, `pool-templates` and `pool-check`;
  the wrapper, launcher, launch client and cron ad are protocol other
  programs start, so they refuse the `adv` spelling and their argv
  hasn't moved.
- Help stands in command position only, so `farmd <command> --help`
  and `farmd adv token mint --help` work while a
  `--help` late in a line is an unknown option and `--label --help` is
  simply a label. An unknown command gets one line rather than the
  whole usage. For a script, the global `--json` stands before the
  command, and before `adv` where there's one
  (`farmd --json adv token list ...`), and it turns a usage or runtime
  failure into one `farmd/error/v1` document on stdout naming the
  command by its bare name however you spelled it, with exit codes
  unchanged and commands that already printed JSON printing the same
  document. Documents — a bare `farmd --json adv` among them —
  daemons, `adv unit-templates`, `adv htcondor`, `install gui` and
  `adv token mint` haven't got a JSON form and refuse the flag before
  doing anything, so a refused mint mints nothing; the user guide has
  the list, the reasons, `mode`'s pause aliases, and which `FARMD_*`
  variables are yours to set.
- `farmd userguide` has the detailed rules, defaults, limits, and
  non-claims. `farmd help <command>` and `farmd help adv <command>`
  have the exact options for one command.
