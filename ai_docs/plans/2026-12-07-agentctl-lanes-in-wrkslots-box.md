# Agentctl lanes in the wrkslots box by default (#2889 agentctl-lanes-in-wrkslots-box-by-default)

Status: design, 2026-12-07. No code is authorized here; implementation
follows in the slices at the end, each landing with its documents.

## Summary

A lane launched with `agentctl start --slot` already runs inside the
wrkslots box. The box is opt-in, so a lane started with a bare `--cwd`
into a slot directory runs unboxed with the whole home directory
writable, and `agentctl status` never says which kind of lane it is
looking at. This design makes the box the team default: `agentctl
start` infers the slot from the working directory, launches the lane
inside that slot's box, grants the small set of extra writable paths a
working lane needs, and reports `boxed` or `unboxed` (with a reason)
for every lane. An unboxed lane becomes a visible, explicit exception.

The box itself is finished work and is not redesigned here. The gaps
are the launch default, the writable map beyond the slot, gate scope
placement, and honest status. A real-work trial (one Muse lane, one
Claude Code lane, a Codex lane only if approved) proves the map before
the default is turned on, and its breakage list feeds the recipe a
coordinator copies to adopt the default.

## Terms

- **Box**: the confined file-system view plus per-slot slice limits
  that `wrkslots run` builds (`py/wrkslots/sandbox.py`).
- **Boxed lane**: an agentctl lane whose pane shell was replaced by
  the `wrkslots shell-command` line, so the harness and everything it
  runs stay in the box.
- **Relay**: under `root` isolation, the boxed harness line runs in
  the pane directly behind the slot's root launcher, because the
  multiplexer cannot start an agent behind `sudo`; agentctl owns the
  lifecycle state.
- **Writable map**: the complete set of paths a boxed lane may write,
  and the mask set it may not read, for one launch.
- **Lane scratch**: the per-lane directory under the team's scratch
  root (`~/agent_scratch/<lane>` by convention), where a lane keeps
  logs, probes, and throwaway remotes.

## 1. Today, from the code

### The box

`wrkslots run SLOT -- COMMAND` needs no host configuration
(`py/wrkslots/sandbox.py`, module docstring; the user-facing text is
in `common/docs/wrkslots/USER_GUIDE.md`, "Running commands and agents
inside a slot's box"). The calling process joins a transient systemd
user scope in the slot's slice (`wrkslots-<slot>.slice`) and execs, so
the PID never changes and a terminal multiplexer keeps seeing the pane
shell. With `userns` or `root` isolation the command also sees the
view built by `build_view`:

1. A fresh `/tmp` tmpfs per launch (`tmp_size`, default `16G`),
   discarded at exit; `TMPDIR` is `/tmp`.
2. `$HOME` as the slot's persistent private layer. With `home: ro`
   (default) every real top-level entry is bound read-only into the
   layer; nothing is copied and new top-level files land in the layer.
   `home_private_files` (default `.claude.json`) are seeded once as
   private writable copies; `home_private` (default `.cache`, `.buck`)
   are per-slot writable directories; `home_shared` paths are bound
   read-write from the real home. With `home: hidden` only
   `home_expose` paths (default `bin`, `.local/bin`) are bound in,
   read-only.
3. The wrkslots control directory (registry, journals, other slots)
   read-only; other slots' private layers and images masked.
   Registry-writing commands therefore run outside the box.
4. The slot, its Git common directories, the project's `outputs`
   (default `ai_docs`, `experiments`), and `read_write` paths
   writable.
5. `home_hidden` masks (default `.ssh`, `.gnupg`, `.aws`, `.azure`,
   `.kube`, `.docker/config.json`, `.netrc`, `.git-credentials`,
   `.pgpass`, `.arcrc`, `.config/gh/hosts.yml`, `.config/gcloud`):
   directories appear as empty read-only directories, files read as
   empty.
6. With `protect_system` (default), every remaining mount read-only
   except `/proc`, `/sys`, `/dev`, and `/run/user`.

The network is not touched. `cgroup` isolation applies the slice
limits only. `root` builds the identical view through a short-lived
`sudo -n` launcher, drops to the user's identity, and seals with
`no_new_privs`, so setuid steps fail exactly as under `userns`; it
shares the host PID namespace, which is its stated limit.

`DEFAULT_HOME_SHARED` (`py/wrkslots/sandbox.py`) is `.claude`,
`.codex`, `.muse`, `.config/muse`, `.config/opencode`,
`.local/share/opencode`, `.local/state/herdr`, `.local/share/muse`,
`.cargo/registry`, `.cargo/git`. The comment there states the reason:
credentials, settings, and transcripts must stay shared with the host,
because a private copy would log the agent out and scatter its
history. The same file warns that these directories hold settings and
hooks the harness later runs outside any box.

### The launch

`agentctl start --slot SLOT` (interactive Herdr sessions only) asks
wrkslots for the exec-only line via `_slot_shell_command`
(`py/agentctl/subagents.py`), which runs `wrkslots shell-command SLOT
--format json` and returns the line, the slot path, and the effective
isolation. The pane shell is replaced by that line, the agent's record
and cwd become the slot directory, and the record stores `slot`,
`slot_project`, and `slot_isolation`, with the same fields in the
launch spec for revive replay. After launch, agentctl binds the
pinned harness process as the slot owner so ordinary owner-death
detection covers the slot.

Per-harness specifics, from the boxed-launch row of
`common/docs/agentctl/harness-support-matrix.md`:

- **Muse**: supported under `userns`. The adapter's boxed form runs
  the runtime beside the launcher with its shell sandbox disabled;
  the box is the sandbox. Verified live: start, send, read, stop.
- **Claude Code**: no `userns` form; its native binary performs the
  failing setuid step itself. `cgroup` boxing works (limits only).
  Mount-sandboxed launches use `root` isolation.
- **Codex**: same launcher failure under `userns`; `root` relay is
  the current mount-sandboxed route.
- **Root relay** (`RELAY_HARNESSES` = claude, codex, muse): the boxed
  harness line runs in the pane directly and agentctl tracks it
  without the multiplexer's agent start. Recorded limits: launch
  environment and masked paths are refused under the relay, goals
  are unavailable, and a relayed Muse can start and stop but cannot
  receive sends yet. An instantly failing boxed command takes its
  pane with it; the launch now names that.
- **Unknown TUI**: no boxed form. **tmux**: `--slot` boxing is not
  available. **Headless and remote workers**: outside the `--slot`
  path entirely.

`wrkslots shell-command` today passes through only `--isolation`,
`--shell`, and `--checkout-alias`; it cannot express per-launch view
additions. `agentctl status` builds its row from the record document,
so a boxed lane's row carries `slot` and `slot_isolation` when set,
but nothing states `boxed`/`unboxed` as a fact, gives a reason for an
unboxed lane, or verifies the live pane against the record.

### What a working lane writes today, outside the slot

Read from the tools' code, not from habit:

- Lane scratch and handoffs live under the home scratch root
  (`~/agent_scratch/<lane>`, `~/agent_scratch/handoffs`). Both are
  real home entries, so the box binds them read-only today.
- The validation gate keeps admission state in
  `~/.local/state/agent-utils/gate-admission` (with a legacy
  host-temp location while unmigrated, `scripts/gate.py`) and
  local-pass records in `~/.local/state/agent-utils/local-validate-passes`
  (`scripts/validate.py`). Both sit under the read-only home view.
- The gate's CPU containment wraps the command in `systemd-run --user
  --scope`, adding `--slice` only when an operator named one
  (`scripts/gate.py`); dagrun enters its own delegated scope
  (`py/dagrun/cgroup.py`). Neither nests under the slot slice today,
  so a boxed gate's scopes are siblings of the box, outside its
  limits and outside any stop that targets the box.
- `herdr-run` keeps run spools and its audit log in a spool directory
  (default `.herdr-run`, relative to the project root;
  `py/herdr_run/config.py`, `py/herdr_run/audit.py`) and executes the
  admitted command in a pane of a server that runs outside the agent
  sandbox (`py/herdr_run/client.py`). The client side needs the
  multiplexer socket under `/run/user` and writes the spool.
- The host disk-line tools keep booking records in a booking intake
  directory and take an exclusive claim lock per booking under the
  scratch root before a run starts; the run wrapper then watches the
  data filesystem's free space and stops the command's process group
  at the stop line. A child that leaves the process group (a
  `systemd-run` scope, a new session) is explicitly not stopped by
  that wrapper.
- The agentctl registry is the nearest `.agentctl` at or above the
  working directory (`py/agentctl/cli.py`), which for a slot lane is
  in the primary checkout: read-only inside the box today. The
  coordinator box already treats the registry as deliberately
  writable (`wrkslots box`); a slot box does not.
- Cargo writes `.cargo/registry` and `.cargo/git` when it fetches an
  uncached crate; both are `home_shared` already. A pinned toolchain
  install writes the toolchain manager's home, which stays read-only
  unless a project adds it to `home_shared`.

## 2. The launch design

### Resolution order

`agentctl start` resolves boxing once, before any pane is created:

1. An explicit `--slot SLOT` boxes to that slot; an explicit
   `--no-slot` (new) launches unboxed. `--slot-isolation` and
   `--slot-project` keep their current meaning and still require
   `--slot` (or an inferred slot, below).
2. Else the launch profile may declare `boxed: true|false` and an
   isolation. A profile declaration is part of the reviewed team
   configuration, like its other keys.
3. Else the team configuration may declare `slot_box: {by_default: true}`
   in the project agentctl configuration (the same file that already
   carries the wrkslots executable path and launch environment).
   This is the team switch the owner asked for; the code default for
   a project with no such declaration stays today's opt-in, so other
   consumers change nothing by upgrading.
4. Else unboxed, exactly as today.

With boxing resolved on and no explicit `--slot`, the slot is
inferred from `--cwd`: the directory must lie inside a registered
slot of the resolved project, and the launch refuses by name when it
does not, naming the directory and the `--no-slot` escape. Inference
never guesses across projects and never creates a slot.

### Per-harness isolation default

The effective isolation resolves as today (explicit flag, else
`configuration.sandbox.isolation`, else `userns`), then per harness:

| Harness | Default isolation | Reason |
| --- | --- | --- |
| Muse | `userns` | boxed form supported; strongest view (no host process reach) |
| Claude Code | `root` (relay) | no `userns` form; relay is the mount-sandboxed route |
| Codex | `root` (relay) | same launcher failure; relay is the route |
| Unknown TUI | refuse | no boxed form is declared |
| tmux session | refuse | `--slot` boxing is Herdr-only today |
| Headless | unboxed, reason recorded | boxing the wrapper is a later slice |
| Remote worker | unboxed, reason recorded | no slot exists on the worker's node |

A project configuration that pins `userns` for a Claude Code or Codex
lane refuses at launch naming the harness and the relay, instead of
dying inside the pane. A `root` launch without working passwordless
`sudo -n` refuses before the pane is created. Fail-closed is the
point of a default: a lane that cannot be boxed does not start
unboxed by accident; the operator re-runs with `--no-slot` and the
record says so.

The relay's recorded limits carry into the default and are stated at
launch: launch environment and masked paths refuse under `root`
isolation (existing refusals), goals are unavailable on relay lanes,
and Muse never takes the relay by default because its `userns` form
receives sends and the relay form does not yet.

### Per-launch view additions

`wrkslots shell-command` gains pass-through view options mirroring
`wrkslots run`: `--home-shared REL`, `--home-private REL`, and
`--read-write PATH` (repeatable, added to the configured lists).
agentctl computes the launch's dynamic additions and passes them
explicitly, so the printed line plus its JSON answer describe the
complete writable map for that launch:

- `--home-shared agent_scratch/<lane>` — the lane's own scratch
  directory, created by agentctl before launch (a missing
  `home_shared` path is skipped by the box, so creation is what
  makes the bind real).
- `--read-write <handoffs directory>` and
  `--read-write <booking intake>`, `--read-write <booking claims>`
  — team paths agentctl resolves from configuration (below).
- `--read-write <agentctl registry>` — the registry the launch
  itself uses.

Static team paths join the project's `configuration.sandbox` once
(`read_write` entries expand `~`, `$USER`, and `$HOME`; the booking
intake is an absolute path). Per-lane paths cannot be static, which
is why they travel per launch. No new templating language is added
to the configuration.

### Record and revive

The record gains a boxed state, written omit-when-absent so older
readers keep working, and the launch spec gains the same fields so
revive replays the boxed launch exactly:

- `boxed: {kind: "slot", slot, slot_project, isolation, source}` —
  `source` is one of `flag`, `profile`, `team-default`, naming which
  resolution step decided.
- `boxed: {kind: "project-box", name, writable, isolation, source}`
  for coordinator boxes, unifying today's project-box reporting.
- Absent means unboxed; `unboxed_reason` is recorded when the start
  knew one (`explicit-opt-out`, `headless`, `remote`, `adopted`,
  `no-team-default`). A legacy record with neither field reports
  `unboxed` with reason `legacy-record`, never a guessed box.

Owner binding after launch is unchanged: agentctl binds the pinned
harness process (the relayed program under `root`) as the slot owner.

## 3. The writable map

One launch's complete map. Everything not listed writable is
read-only; everything listed hidden is masked even though home is
otherwise readable.

| Path | Boxed lane sees | Mechanism |
| --- | --- | --- |
| The slot, its Git common directories | writable | box default (`build_view`) |
| Project `outputs` (`ai_docs`, `experiments`) | writable | box default |
| `/tmp` | writable, fresh per launch, capped | box default tmpfs |
| `~/.cache`, `~/.buck` | writable, per-slot private | `home_private` default |
| `~/.claude.json` | writable, per-slot seeded copy | `home_private_files` default |
| Agent settings and transcripts (`.claude`, `.codex`, `.muse`, `.config/muse`, `.local/share/muse`, herdr state) | writable, shared with host | `home_shared` default |
| Cargo package caches (`.cargo/registry`, `.cargo/git`) | writable, shared | `home_shared` default |
| `~/agent_scratch/<lane>` | writable | per-launch `home_shared` addition |
| Handoffs directory (`~/agent_scratch/handoffs`) | writable | per-launch `read_write` |
| Agentctl registry (`.agentctl`) | writable | per-launch `read_write` |
| Gate state (`~/.local/state/agent-utils`: admission, local passes) | writable, shared | team `home_shared` addition |
| `herdr-run` spool (`.herdr-run` in the project root) | writable | team `read_write` addition |
| Disk-line booking intake and claims | writable | team `read_write` addition |
| Rest of `$HOME` (configs, shell files, other projects, other lanes' scratch) | read-only | box default home layer |
| Wrkslots control directory, other slots, primary checkout beyond `outputs` | read-only; other slots' layers masked | box default |
| Harness install root and system paths | read-only | `protect_system` default |
| Credentials (`.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`, `.docker/config.json`, `.netrc`, `.git-credentials`, `.pgpass`, `.arcrc`, `.config/gh/hosts.yml`, `.config/gcloud`) | hidden (empty) | `home_hidden` default |

Three map decisions deserve their reasons stated:

- **Credentials hidden, harness login kept.** Masking the harness's
  own auth state would log the lane out, which is why `home_shared`
  exists. "Credentials hidden" therefore means the credentials a
  lane's tools would spend on the network — SSH keys, cloud tokens,
  Git credential files, the GitHub CLI host file — while the
  harness keeps the login it needs to run at all. The consequence
  is deliberate: a direct `git push` inside the box fails on
  credentials, and network Git goes through `herdr-run`, whose pane
  runs outside the box and holds the credentials there.
- **The registry is writable, like the coordinator box.** A lane
  sends, reads status, and files queue records through the registry;
  a read-only registry would push lanes to unboxed launches for
  ordinary coordination. The coordinator box set this precedent.
  The residual is stated: a boxed lane can write other lanes' queue
  records, as it can today unboxed. Narrowing the registry bind to
  per-lane queues belongs to #2917 team-contained-writes.
- **Booking paths are writable binds, not a broker.** A booking is
  atomic with the run it backs (check the line, book, run under the
  floor wrapper), and routing the booking through an outside pane
  would split that sequence across two views of the disk. The
  intake's own rules limit the damage a stray write can do: records
  are created once (`mv -n` refuses an existing name) and sealed
  read-only. Deletion stays possible, as with every writable bind;
  the box is an accident boundary (section 6).

The harness root stays read-only as a system property: the install
trees live under system paths or home entries the box binds
read-only. Per-user harness package directories inside a
`home_shared` tree (for example a harness's own `packages/`
directory) remain writable because the tree around them must be;
the trial records any self-update write it observes, and narrowing
those trees is #2917 work, not a launch blocker.

## 4. What breaks, and the answer for each

| Surface | Inside the box today | Design answer |
| --- | --- | --- |
| Validation gate (`make validate`, gate queue) | Admission and local-pass state under read-only home; gate and dagrun scopes escape to sibling slices, outside slot limits and outside a process-group stop | Bind gate state writable and shared (map above). The boxed environment names the slot slice (`WRKSLOTS_SLOT_SLICE`, beside the existing `WRKSLOTS_BOX`), and the gate wrapper and dagrun nest their scopes under it when present, so limits stay total and a stop can target the slice. The legacy host-temp admission location is not visible in the box's fresh `/tmp`, so the migration to the home state directory must be settled before the default turns on; the trial proves one admission domain. |
| Disk-floor wrapper stop | Stops the command's process group; scope children leave the group and survive | With scopes nested in the slot slice, the boxed stop targets the slice (`cgroup.kill` on the slot slice, or stopping the inner scope unit), which reaches every descendant. Until the wrapper learns that, the trial runs its gate with scope creation disabled by the run's own constraint and reports the scope-stop gap as the breakage it is. |
| `herdr-run` | Client needs the multiplexer socket (reachable: `/run/user` stays writable) and writes the project spool (read-only today) | Bind the spool writable (map). The command itself executes in the outside server pane by design, in the slot directory, which both views see at the same path. |
| `git push` via `herdr-run` | Works by design: the outside pane holds the credentials and the slot's Git directories are shared | Kept as the only push path. A direct push inside the box must fail fast on masked credentials, never hang on a prompt; the boxed environment sets `GIT_TERMINAL_PROMPT=0` through `configuration.sandbox.env` so the failure is immediate and named. |
| Disk-line booking (`booking start/end`, line check) | The line check is read-only and works; booking writes and the claim lock fail on read-only paths | Bind intake and claims writable (map). The line check reads the data filesystem's free space through the read-only mount, which reports the real filesystem, so its answer is unchanged. |
| Registry-writing wrkslots commands (`heartbeat`, `finish`, `write-handoff`, `create`, `remove`) | Refuse or fail: control directory read-only, nested `wrkslots run` refused from inside a box | Unchanged, by design. The lane writes its handoff file into the writable handoffs directory; the coordinator runs `write-handoff` and lifecycle commands from outside. `wrkslots status` reads work inside. |
| `agentctl send` / `status` from the lane | Registry read-only today | Registry bound writable (map). |
| `tg` task notes | Unprobed from inside a box | Trial probe (section 5). If its state lives under home, the probe names the path and it joins the map or the known-breakage list; no guess is shipped. |
| Cargo and toolchain installs | Package caches writable; a pinned toolchain install writes a read-only toolchain home | Unchanged: pre-install pinned toolchains, or add the toolchain home to the project's `home_shared` (the literate configuration already names this). The trial records which case the project is in. |
| Build daemons (per-checkout daemons, file watchers) | A daemon started outside the box keeps serving the slot; one started inside dies with the box | Per-slot daemons start inside the box and count against its slice, per the slot-containment rule that a daemon lives in exactly one slot container or keeps its slots on the slower proof. A shared daemon serving several slots is a named gap, not a trial blocker. |
| Tests writing `/tmp` | Fresh tmpfs, capped at `tmp_size` | Unchanged; the cap is the contract. A suite that needs more names it in `tmp_size`, and the trial reports any suite the default cap breaks. |
| Editors and human shells pointed at the slot | Outside access, unboxed | Unchanged. The box governs agentctl-launched lanes, not a person's shell; such a slot's release proof stays the existing one. |
| Network and proxy | The box does not touch the network; a boxed Muse runs with its own shell sandbox off | Stated plainly: shell children of a boxed lane get the user's network, as they do under the harness's own sandbox today only where that sandbox restricts it. Site egress policy stays with the host and with `herdr-run`'s allowlist for Git. This is an accident boundary, not egress control. |

## 5. Status: boxed or unboxed

`agentctl status NAME` and `agentctl list` gain one field, in JSON
and in the human row:

```text
boxed: slot at-1234 (userns, team-default) — verified
boxed: slot at-1234 (root, flag) — recorded, pane not in slice
unboxed: explicit-opt-out
unboxed: headless
unboxed: legacy-record
```

- The JSON row carries `boxed` as an object (`kind`, `slot` or
  `name`, `isolation`, `source`, `verified`) or `null`, plus
  `unboxed_reason` when `boxed` is null.
- `verified` is computed on a live probe: the pane process's cgroup
  path contains the slot slice (`wrkslots-<slot>.slice`, or
  `wrkslots-box-<name>.slice`). A record that claims a box the pane
  is not in reports `verified: false` and keeps the claim visible;
  status never upgrades a record into a fact. A `--no-probe` row
  reports the record with `verified: null`, labelled recorded-only.
- The fleet list shows the same field, so one list answers "which
  lanes are unboxed and why" without opening records.

## 6. Limits, stated plainly

The box stops accidents, not a process that sets out to leave it
(`py/wrkslots/sandbox.py`; the user guide's "Limits of the box"):

- `/run/user` stays writable, so a boxed process can ask the user
  manager to start a service outside the box. Scope-based work
  (`systemd-run --user --scope`) stays inside; a service does not.
- `root` isolation shares the host PID namespace: `/proc/<pid>/root`
  of an outside process reaches the real file system. `userns`
  closes that and is preferred where the harness allows it, which
  is why the per-harness default table is not uniform.
- `home_shared` settings and hooks, and Git hooks in the shared
  common directory, are writable inside the box and run later
  outside it. The map grants them because lanes must keep their
  login and commit; the trial does not pretend otherwise.
- The box's identity is partly an environment variable
  (`WRKSLOTS_BOX`); a process that forges it changes how some
  commands classify it. Real slot use is still found either way.

Default-on raises the value of these limits being written down: a
team that believes lanes are contained when they are merely boxed
will stop checking. The recipe repeats this section in short form.

## 7. The trial

The trial runs after the launch plumbing lands (slice S1 below),
before `slot_box.by_default` is turned on for the team. Two legs run;
the third is held.

**Leg A — Muse, `userns`.** Create a trial slot, launch a Muse
lane boxed by explicit `--slot` with the full writable map, and give
it real work: a small code change in its slot. The lane then, from
inside the box: runs the write probe (slot, scratch, handoffs,
registry, gate state, spool writable; primary checkout, rest of
home read-only; masked credentials empty; a new top-level home file
lands in the slot layer, not the real home); runs a `herdr-run`
command; commits and pushes to a throwaway local bare remote
through `herdr-run`, and shows the direct push failing fast; books
disk space, runs the validation gate under the floor wrapper, and
ends the booking with its measured draw; writes its handoff file.
The coordinator registers the handoff from outside, reads
`agentctl status` (boxed, verified), stops the lane, and revives it
to prove the boxed replay. Every failure is a breakage entry with
the exact error, the path or mechanism involved, and a disposition:
fix in this issue, map addition, or known limitation for the recipe.

**Leg B — Claude Code, `root` relay.** The same work and probes,
plus the relay specifics: send delivery by screen verification, the
instant-failure pane message, and the recorded refusals (launch
environment, masked paths, goals) each observed once so the recipe
states behaviour, not documentation.

**Leg C — Codex, held.** The Codex leg runs only with explicit
approval for an agentctl-launched Codex trial lane. Without that
approval the recipe states that Codex is untested under the default
and the per-harness table keeps its `root` relay route marked
unproven by this trial. No silent substitution: a Muse leg is not
evidence about Codex.

Disk discipline for every leg: announce the run, check the disk
line before booking, book with an expected end, run under the floor
wrapper, end the booking with the measured draw. The gate leg runs
under the run constraint the coordinator names for the trial (no
extra scope-creating wrappers beyond the one named route), and the
breakage report states exactly which gate invocation ran, so its
verdict is never read as broader than it is.

**Trial exit criteria.** Both legs complete their work or every
incomplete step has a named breakage; the writable map in section 3
matches the probe results exactly (no writable path unlisted, no
listed path unwritable); status reports both lanes boxed and
verified; the push target shows the trial commits; bookings are all
ended. Only then does `slot_box.by_default` turn on.

## 8. The recipe, in outline

The shipped recipe is a short document a coordinator copies:

1. Configuration: the `configuration.sandbox` additions (gate state
   in `home_shared`; spool, booking intake and claims in
   `read_write`; `GIT_TERMINAL_PROMPT=0` in `env`), and
   `slot_box: {by_default: true}` in the project agentctl configuration.
2. Launch: `agentctl start NAME --cwd SLOTDIR` and nothing else;
   `--slot` for an explicit slot, `--no-slot` for the visible
   exception, `--slot-isolation` to override the per-harness
   default.
3. Verify: `agentctl status NAME` shows `boxed … verified`; one
   write probe per new host.
4. Work: gates booked and run under the floor wrapper; pushes
   through `herdr-run`; handoffs written by the lane, registered
   by the coordinator.
5. Known breakages, from the trial report, each with its
   disposition; the Codex line stating tested or untested.
6. The limits section, in short form.

## 9. Implementation slices

- **S1 — launch plumbing.** `wrkslots shell-command` view
  pass-throughs; agentctl computes and passes the dynamic additions,
  creates the lane scratch directory, and refuses a `userns` pin for
  Claude Code and Codex by name. Tests: shell-command JSON shape,
  boxed start binds (fake wrkslots), scratch creation, refusal
  cases. No default changes yet.
- **S2 — the default and status.** Resolution order, `--no-slot`,
  slot inference from `--cwd`, the boxed record and launch-spec
  fields, status and list fields with slice verification, revive
  replay. Both editions, kept at parity; the harness support matrix
  boxed-launch row updated in the same commit.
- **S3 — gate nesting.** The boxed environment names the slot
  slice; the gate wrapper and dagrun nest their scopes under it;
  the disk-floor stop learns the slice route. Tests: a boxed gate's
  scopes sit under the slot slice; a stop leaves zero descendants.
- **S4 — trial and documents.** Run the trial (section 7), fix or
  record breakages, turn on `slot_box.by_default` for the team, write
  the recipe, and update the wrkslots and agentctl user guides and
  quickstarts in the same commits as the code they describe.

## 10. Follow-on

#2917 team-contained-writes takes the writable map as its starting
point and narrows it: all agent writes contained to the team's
project roots, managed per-team registries for caches, podman
images, transcripts, toolchain state, temporary files, and lane
scratch, and a nightly leak report that names writes outside the
map. The per-lane scratch bind, the registry bind, and the
`home_shared` trees are the seams that work replaces with managed
stores; nothing in this design presupposes their final shape.
