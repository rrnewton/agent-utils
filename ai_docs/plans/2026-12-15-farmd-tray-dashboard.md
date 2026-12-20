# farmd tray and dashboard

Design and living plan for #3105 farmd-tray-dashboard, under #3008
job-farm-prototype. [galaxy-preview] Written 2026-12-15 while a gate
was running; [galaxy_preview_int] the gate-free proof pass below has
since compiled, tested and screenshotted the slice. Updated
2026-12-20 (ET): the dashboard, both tray adapters, the handoff, the
installer, and the Windows client have all landed in code, through
farmd 0.38.0. Nothing here has run against a live farm, and no
interactive Windows shell click is proven yet — the paragraphs below
keep landed and proven as different words on purpose.

The owner asked for a tray that goes red when the farm is broken, an
"Open dashboard" entry on Linux and Windows, and a localhost page
showing health, CPU and GPU caps, jobs and compute donated, storage
buckets and filesystem usage, VM install statistics, and running and
queued work. It's all Rust, it's typed, and it lives in the farmd
binary rather than beside it.

## Start from the health snapshot

`rs/farmd/src/health.rs` already is a tray model, deliberately. A
`farmd/health/v1` snapshot carries the backend and its reachability,
named problems with farmd-authored counts, job counts by state and
class, worker capacity and capped worker items, storage buckets,
limits, the local governor with its caps, and a `tray` derivation
with an icon word, a summary, and read-only action ids. Its
discipline is the valuable part: unknown knowledge is `null` with a
named reason, free text closes to codes before it leaves, and no
token, path, address, job id, submitter, profile, cgroup path, probe
argv, or tool stderr appears anywhere.

So the dashboard doesn't poll the backend a second way, and it
doesn't restate health fields under new names. `farmd/dashboard/v1`
wraps one health snapshot whole, which keeps two surfaces from
disagreeing about the same poll, and adds only what health lacks:

| Addition | Why health lacks it |
|---|---|
| configured local capacity | a tray poll didn't need slots and totals |
| typed local storage tiers | `doctor` prints lines, and lines carry paths |
| GPU, VM, donated panels | no data exists; see below |
| `source: live\|fixture` | a replay must never look live |

Wrapping also settles scope for free. The reference health verb is
submitter-or-admin with jobs scoped exactly as `queue` scopes them
and storage and limits admin-only, so a submitter's dashboard shows
their jobs and an admin-only storage panel that says so. HTCondor
keeps its own honesty, jobs as last reconciled included.

One consequence is worth stating plainly, because someone will ask
for it: the dashboard shows counts, not job rows. Health carries no
job id or label on purpose, and a queue table would put submitters
and labels on a web surface. `farmd queue` remains the job view. If
the owner wants rows, that's an admin-scoped endpoint with its own
design, not a field added here.

## Three panels have no data

I'd rather ship a page that names its gaps than one with three
convincing zeros, since a zero reads as a measurement.

GPU caps come back unavailable as `no-gpu-model`. A search of the
crate finds no GPU anywhere: the device allowlist holds exactly
`/dev/kvm`, the governor caps CPU, memory, and pids, and nothing
probes a device. Filling this in means an allowlist entry, a probe
that proves identity the way the KVM probe does, a cap mechanism
worth the name, and only then numbers.

VM installs are `no-vm-records`. A profile may receive `/dev/kvm`
inside a rootless Podman container, and after that the guest is the
profile program's business — farmd never creates a VM (the probe
asks `KVM_GET_API_VERSION` and stops), so it records no install,
image, boot, or guest exit. The count of local profiles holding a
KVM grant is a real configured fact, so the panel shows it. Real VM
statistics need either a farmd-owned VM executor or a structured
report a profile may return, and the second one needs a trust story
for numbers a job wrote about itself.

Compute donated is the subtle one, because something close exists.
Terminal counts are real but they sit inside a retention window
(`retain_terminal_jobs`, 1000 by default), so they're labelled
`retained-terminal-only` and the page never calls them a lifetime
total. CPU time is `no-cpu-time-ledger`: the governor reads cgroup
`usage_usec` to price external CPU each tick and persists none of
it, and a job record carries attempt start and last update, which
isn't CPU time and isn't even clean wall time once retries and
admission refusals enter it. The ledger slice looks like this: the
worker reports a cgroup usage delta per attempt where a job cgroup
exists and says unavailable where one doesn't, the server credits it
once per (job, generation) so a retried report can't double-count,
and the totals live outside job retention. Ungoverned host profiles
have no cgroup to read, so any total there stays partial and must
say which workers it covers.

## The local storage tiers

`doctor --config` already resolves the tiers a config names —
state, bundles, attempts, and each distinct image store — to a
filesystem apiece, with presence, `st_dev`, and `statvfs` capacity
and available bytes. Those are lines for a terminal, though, and
they carry paths and profile names.

The slice adds a typed snapshot beside the lines in
`doctor_storage.rs`, sharing the one probe so the two can't drift.
A tier carries its kind, a closed status, whether the filesystem
came from the path or its nearest existing ancestor, `st_dev`,
capacity, used, and available bytes, a quota where one is
configured, and how many profiles share it. No path and no profile
name crosses. That costs something real — `st_dev` is opaque when a
disk fills — and `doctor` is where the operator gets the path, in a
terminal they already own.

Two doctor decisions carry over unchanged, and they carry over as
code rather than as prose: doctor's line and the dashboard's typed
finding come from one derivation, so the page can't show the sum
without the caveats that made it trustworthy. Nothing walks a tier
to price present bytes, because an unbounded tree can't be priced
honestly by a bounded walk, and available bytes under the bounded
worst case are a finding rather than a failure. Running checkout,
setup and log, the image store, and an attempt whose custody was
never proven removed sit outside the sum, and the snapshot names
them as closed codes beside it. The dashboard shows the worst case
where a governor bounds one, and says ungoverned declarations are
accounting — retention is 20 directories of any size — where it
doesn't. A relative `state_dir`, veto file, or storage root warns
at the top of the page, too, since the worker resolves it against
its own directory and the dashboard may have read another one.

The probes need a deadline of their own. `--timeout-ms` bounds the
backend, and a backend that spends its whole bound timing out mustn't
also spend the time this machine's panels need, so storage gets two
seconds after it, on a thread the snapshot can stop waiting for.
One probe runs at a time, because a metadata read on a hung mount
can't be cancelled and a fresh stuck thread every poll helps nobody,
and a probe that answers after its deadline gets discarded: its
tiers were read across the hang, so no moment made the result true.
The tray doesn't probe storage at all.

## Serving it: loopback isn't a boundary

A browser needs TCP, so a Unix socket won't do, and that's the whole
security problem. The reference queue prefers a Unix socket partly
so another local user gets no port to knock on; a dashboard gives
that up. What's behind the port isn't a credential, but it is job
counts, capacity, storage, and — the sensitive one — whether the
donor is at their desk, since the governor publishes presence. On a
shared development machine that's other people's business only if we
make it so.

Three callers matter:

| Caller | What stops them |
|---|---|
| another local user | the bearer token |
| a website in the donor's browser | no CORS, an auth header, GET only |
| DNS rebinding to 127.0.0.1 | exact Host check, then the token |

The server is `std::net::TcpListener` and hand-rolled HTTP, with no
new dependency. Farmd already hand-rolls its wire, and this surface
is four GET routes; an HTTP crate would bring a dependency tree, a
lockfile change, and an async question for very little. Numeric
loopback only, refused by name otherwise, and port 0 by default so a
tray needs no port policy and a squatter can't predict the address.

The token is 256 bits from the operating system's generator
(`/dev/urandom`, or `BCryptGenRandom` on Windows, behind the one
`random_bytes` both secret sites share), minted per process and
never written to disk. It travels in the URL fragment, which a
browser doesn't send, so it stays out of any request line and any
log; the embedded script reads the fragment and sends an
`Authorization: Bearer` header from then on. Cookies would be worse
here, since a cookie rides cross-site requests and turns a read-only
page into a CSRF question. The static shell, script, and stylesheet
carry no data and need no token, which they couldn't have anyway,
because the fragment never reaches the server.

Details that matter more than they look:

- Authentication happens before the snapshot is touched. An
  unauthenticated caller mustn't be able to make farmd poll the
  backend, which on the reference server means a transaction lock.
- The Host header must equal the bound address exactly, an Origin
  header must match it when one is present, and a doubled header
  refuses rather than picking one — among the five headers the
  server reads, since a header nobody reads can't smuggle anything.
- A strict CSP (`default-src 'none'`, script and style and connect
  from `'self'`, no base, no form action, no framing) plus
  `nosniff`, `no-referrer`, and `no-store` on everything.
- Requests are small and bounded: a capped head under one overall
  five-second deadline, no body, GET only, one request per
  connection, and a connection cap past which the server sheds
  rather than queueing threads. The deadline covers the whole head
  rather than each read, because a byte trickled inside every
  per-read window would otherwise hold its connection forever; the
  response gets a fresh deadline once it exists, so a slow fetch
  doesn't spend the time the page needs to arrive. This bounds the
  damage rather than preventing it, and the plan shouldn't imply
  otherwise: another local user can hold all sixteen slots with
  trickled heads and renew them, so they can deny the page even
  though they can't read it. One shed runs at a time off the accept
  loop, a slot frees even when a handler panics, and a persistent
  accept error backs off, so they can't stall accepting or grow
  threads either.
- The printed URL is a credential. Interactively that's fine, but a
  unit that logs stdout would put it in the journal, so the guide
  says not to run this slice under one. (As built, the tray spawns
  the dashboard with `--handoff` and reads a single-use code from
  its piped stdout, so no token reaches a log or another program's
  argv; see the handoff below.)

### One poll, however many tabs

Health's contract says poll no oftener than every five seconds,
never overlap, and back off on `backend-busy` or `backend-timeout`.
A web page can't be trusted with that, since tabs multiply and a
reload isn't a poll schedule. The server owns it instead: one cached
snapshot, a single flight for the fetch, a five-second floor between
fetch starts, and a longer floor after a busy or timed-out backend,
up to a minute. The page's own timer is a courtesy. A client that
ignores it gets the cache, with `generated_ms` telling the truth
about age.

Where the fetch is timed decides whether that floor is real. Booking
it to a request's arrival meant a tab that queued five seconds into
a ten-second fetch refetched at ten, the cache called that fetch
five seconds old, and the next tab fetched at once — three fetches
against an absolute floor. The cache reads its clock after the lock
is held, and the test seam is a clock rather than an instant passed
in, because an instant supplied on arrival can't tell a queued
request from a prompt one.

A fetch that fails outright is cached too, as the closed
`dashboard-snapshot-failed` code and never as the raw error. It
stands for the five-second floor first, and repeats double that to
the same minute's ceiling, sharing one sick-fetches count with busy
answers so the two can't reset each other. Dropping the failure
instead would let every tab refetch at once, which would break the
contract exactly while the farm was sick.

### Rust renders the page

The HTML comes from the typed model in Rust, escaped in one function,
and the embedded script only fetches a fragment and swaps it in.
That's what "all Rust, typed" should mean in practice: the rendering
logic is compiled, unit-tested, and provable with a canary worker id
without launching a browser. Formatting also lives with the data, so
bytes and
millicores read the same way the guide writes them.

I first wrote that the script stayed too small to hold a bug worth
naming, and that was wrong in the way that mattered most: it kept
the last snapshot on a failed fetch and said nothing, so killing the
dashboard left a green page forever. Keeping the snapshot is right,
since a dated page beats a blank one, but dated has to mean labelled.
The shell now puts a disconnected banner with the age in words over
a snapshot it can't refresh, calls a live snapshot past fifteen
seconds stale, runs that banner on a timer of its own so a hung
fetch can't suppress it, and aborts a fetch after 40 seconds. The
age comes from `generated_ms`, because a busy backend's cache can
hand back a minute-old snapshot in a fetch that just landed. Those
cases have their own suite in validation, in a fake DOM with a
manual clock, since a browser isn't needed to prove a timer.

## The tray

The typed state comes first, because both adapters consume it and
neither should re-derive it. `tray.rs` maps a snapshot to a colour,
a tooltip, and a menu:

- Red when the backend doesn't answer. Amber when it's degraded,
  because degraded work is still work and pinning it red would teach
  people to ignore red. Green while jobs run, grey when idle.
- The tooltip is health's own summary, so the tray and the page
  don't tell different stories.
- The menu holds "Open dashboard" as the default entry, "Refresh",
  and "Quit tray". Quitting the tray stops no worker, and there's no
  veto, cancel, or drain entry; a tray is a view, and mutating
  actions on a surface with no confirmation story can wait for one.

Icons are drawn in code as RGBA, a filled circle in the state's
colour. StatusNotifierItem wants pixmaps and Windows wants an icon
handle, and a generated circle avoids shipping binary assets for
four colours.

`farmd tray --once` prints that state as JSON from one snapshot,
`--stream` polls it as JSON lines with the floor and backoff inside
farmd, and a bare `tray` now runs the platform adapter. The first
slice refused by name instead, because a command that says the
adapter doesn't exist beats one that starts, draws nothing, and gets
reported as done; a platform with neither adapter, a Linux box with
no watcher, and a Windows shell that refuses the icon still refuse
that way. Actions happen at click time while the floor governs
fetches, so Refresh — or a spoofed activation — can't drive health
requests faster than the dashboard may.

### Linux: StatusNotifierItem, and a dependency decision

The modern Linux tray is `org.kde.StatusNotifierItem` over the
session bus, with `com.canonical.dbusmenu` for the menu. KDE and
most bars speak it natively; vanilla GNOME doesn't, and needs an
AppIndicator extension, which the guide must say rather than letting
a donor conclude farmd is broken. The old XEmbed tray isn't worth
carrying.

The workspace had no D-Bus crate, so this was a real decision and
not a detail, and it landed hand-rolled: a bounded D-Bus wire in
`tray_dbus.rs` and the adapter in `tray_linux.rs`, spoken directly
over the session bus socket, with no libdbus, no GTK, and no new
dependency. We own that protocol implementation now, which is the
cost the plan named; the return is that a headless box loads nothing
and this one verb refuses by name (`tray-no-session-bus:`,
`tray-no-watcher:`) while the server and worker run untouched. Only
an exact menu "clicked" event counts, replies match by serial, and
the pump drains in bounded batches so a flood can't strand its 65th
message behind a wake that may not come.

One thing didn't land as written, and it's worth saying plainly. The
adapter doesn't run in the dashboard's process. The tray polls on its
own contract and spawns one tracked dashboard child when somebody
clicks, so a tray and three tabs aren't one cache — the tabs still
share the dashboard's, and the tray's floor bounds the rest. That
kept the tray a small process that holds no token, at the price of
one more poller than the plan wanted.

### "Open dashboard" mustn't leak the token

Opening a browser means handing a URL to another program, and argv
is world-readable on Linux. Putting the bearer token in
`xdg-open`'s arguments would publish it to every user on the machine
for as long as that process lives, which undoes the point of having
one.

The handoff landed as designed: the dashboard mints a single-use
code that lives sixty seconds, the tray opens the page with that
code in the fragment, and the script exchanges it once for the
bearer token over the same loopback connection. A code someone reads
out of argv is worth one race against the browser that's already
starting, and nothing after that. Only the tray asks for one
(`--handoff`); a dashboard you start yourself still prints the token
URL to a terminal you own. Clicks within five seconds coalesce into
the tracked child and a later click replaces it afresh, because
coalescing forever would leave the tray pointing at a tab somebody
closed. The installer walkthrough reuses the same server, guards,
and handoff.

### The installer, which the plan didn't have

`farmd install plan|apply|status|gui` landed beside the Linux tray
(0.37.0) and carries Windows in 0.38.0. One typed request whose paths
the caller supplies — farmd generates no home layout and expands
neither `~` nor `%LOCALAPPDATA%` — self-copies the binary, writes
`client.json`, and manages tray autostart transactionally, with a
journal, rollback, recovery, and a repeat that changes nothing.
Credentials stay out, status executes nothing, and the page's six
steps end in real health through the config just written, so "done"
means the farm answered. Installing doesn't start the tray on either
platform.

### Windows was a port, and the port landed

This section used to say Windows was a port before it was a tray,
and that was true when I wrote it: `std::os::unix` ran through the
crate and a `cfg(windows)` stub would have looked like progress
while proving nothing. Farmd 0.38.0 took the first of the two routes
the plan offered, in the shape that keeps one crate and one binary.
The server, worker, governor, HTCondor, and the rest of the Linux
machinery simply aren't built there, the wire client dials numeric
loopback TCP alone, and the dashboard and health models came across
with their local sections exactly `not-configured` rather than
filled from a fake config. It isn't the thin tray over a VM's
dashboard, so no token has to cross a boundary we didn't design.

Scope is the client and only the client: the job verbs, health,
dashboard, tray, install, and the embedded guides, reaching a farm
through an SSH forward in practice and adding no TLS. Everything
else refuses as `windows-client-only:`, HTCondor and worker configs
included wherever they're named, and `unix:` servers refuse as
`unix-socket-unsupported:` — the prefix is load-bearing, since health
maps it to a red tray. Those refusals aren't politeness. A client
that silently ignored a worker config would show local panels for a
machine that runs no worker, which is worse than saying no.

The dependency decision went the same way Linux's did. The GUI
choice named `windows-sys`, this plan left raw FFI open, and the code
declares its few Win32 calls in the tree with `kind = "raw-dylib"`,
because the farm builds offline and no import library then has to
exist; `libc` isn't built for that target at all. A token file is
judged by its DACL — no null DACL, no broad owner, no read-ish allow
beyond the owner, SYSTEM, and Administrators — and that judgement is
pure byte parsing, so the Linux suite runs the one security decision
here against synthetic descriptors instead of leaving it to a
machine the tests don't have.

Two corrections to what this plan sketched. The window is a hidden
top-level window behind a registered class, not message-only,
because a message-only window never sees the `TaskbarCreated`
broadcast and the icon would stay gone after Explorer restarts. And
the adapter asks for the legacy callback encoding on purpose: a left
button-up opens the dashboard, a right button-up shows the menu, and
version 4's keyboard selection waits for a run that can prove it.
The procedure only records, the pump does the shell work under a
deadline that sent messages can't slip, and only the deadline reads
as a poll that's due.

Autostart is two ordinary files — a launcher beside `client.json`
and a Startup stub in the folder the caller supplies — which is what
keeps the journal, rollback, recovery, and all four autostart states
true under the same v1 schemas. A Run key wouldn't be in the
transaction at all. The one schema combination Linux never produces
is written down in the guide: `token_file_mode` is null and no
`token-file-mode` problem fires. Status proves exact bytes, not Task
Manager's StartupApproved switch, and the docs say farmd won't fight
the reader for that switch.

**Evidence, and what's still owed.** The evidence for the Windows client is a cross-build and an import check on the farm, plus a `windows-latest` CI smoke, and no interactive shell click is proven yet.
The pure parts run everywhere, which is real evidence about
truncation, classification, layouts, and DACLs and no evidence at
all about a notification area. The runner's half asks for what a
runner can actually answer — the artifact's imports and embedded
guides, a token DACL accepted and refused, a stub cmd really runs,
and a tray window that answers a sent message and quits on close
rather than merely staying alive — because a hung pump stays alive
too, and a pass that can't fail isn't evidence. A real Windows desktop still owes:

- the icon, tooltip, left click, right-click menu, and quit in an
  actual shell, beside a dashboard the click opened;
- keyboard selection, which is also the gate on moving to notify
  version 4;
- an Explorer restart, to see `TaskbarCreated` bring the icon back
  rather than trusting the pump's reasoning;
- display scaling at more than one DPI, and a scaling change while
  the tray lives;
- logon through the Startup stub, including whether a console
  flashes before `--detach-console` takes it away, and what Task
  Manager's switch does to a setup status calls enabled;
- a non-ASCII profile path end to end on a desktop — the CI smoke
  now installs into a tree with spaces, an ampersand, and non-ASCII
  in its name and runs the stub through cmd until the tray dials a
  local listener, which measures `chcp 65001` and the quoting, but a
  real profile, its DACL, and the dashboard child are still a
  person's machine.

Until then the guides, the changelog, and this plan shouldn't call
any of it proven, and a green CI smoke shouldn't be dressed as a
click.

## Emulation, tests, and screenshots

`--fixture FILE` replays a saved `farmd/dashboard/v1` snapshot, forces
`source` to `fixture`, and puts a banner on the page. That's the
emulation seam: the same server, token, cache, and rendering run
against checked-in snapshots of a busy farm, a degraded one, and a
backend that doesn't answer, with no farm and no credential anywhere.
It also gives an operator a way to look at a snapshot someone sent
them, which is a fair reason for the flag to exist in the binary.

The slice writes unit tests for the model as built output rather than
as typed fixtures, the escaping, the cache floor and backoff
including a request queued behind a slow fetch, a hung storage
probe, a trickled head and an over-cap one against the whole-head
deadline, the request parser, the tray state, and the shell's
staleness story, plus integration tests that start the real binary
and speak raw HTTP to it — no token, wrong token, a rebound Host, a
foreign Origin, a POST, the CSP, a non-loopback bind refused by
name, the connection cap, IPv6 loopback, a dead backend, and a
healthy reference server serving the page and the tray.
`rs/farmd/dashboard-screenshots.py` drives headless Chromium through
Playwright against the three fixtures at desktop and narrow widths,
then kills the server under a loaded page, and fails if a panel or
the disconnected banner isn't there, so neither a blank picture nor
a silently green one can pass for a screenshot.

[galaxy_preview_int] That proof pass has run gate-free. The library
(78), dashboard integration (10), shell (7), doctor-storage and
health tests pass with clippy clean, after fixing a connection reset
that could discard an over-cap refusal. The first screenshots showed
clipped tables, so workers and tiers stack now and the script checks
for clipped elements. I opened the final eight pictures — three
fixtures and the disconnected page, each at desktop and narrow
widths — and they read cleanly, with the stale banner naming the
snapshot's age and the storage finding beside the bounded sum. A full
validation gate and a live farm remain owed. Later slices added their
own tests in the same spirit — a fake session bus that registers the
Linux tray, installer rollback and recovery, the walkthrough in a
real browser against a disposable server, and the Windows pure
parts — and none of them is a live farm or a real desktop either.

## Slice order

1. Landed: the model, the server, the page, the tray state, the
   fixtures, and the tests. Farmd 0.14.0.
2. Proof: done for fixtures, as above; a live farm is still owed, and
   health hasn't become live-pool-proven by acquiring a tray.
3. Landed: the handoff code and the hand-rolled Linux adapter, the
   installer and its walkthrough beside them, through 0.37.0. There's
   no dependency audit to record because no dependency arrived.
4. Landed in code, not proven on a desktop: the Windows client by the
   client-core route — tray, installer, DACL tokens, named refusals —
   in 0.38.0. The real-machine list above is what remains of it, and
   keyboard selection decides notify version 4.
5. The CPU-time ledger, which is the panel donors will actually ask
   about, then GPU and VM records if the hardware and the executor
   story justify them.
