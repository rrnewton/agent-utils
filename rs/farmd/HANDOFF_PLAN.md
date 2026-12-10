<!--
Redacted public copy of the December 9, 2026 hand-off plan.
Per agent-utils policy (no consuming-project names or private host/repo details in the public tree):
- Primary consuming project -> `consumer-a`; secondary test project -> `consumer-b`
- Pool central manager -> `farm.example.net`
- Private development hosts -> `linux-desktop` (Fedora), `windows-desktop` (Windows/WSL2), `desktop-3`
- Unredacted original lives in the originating consumer's private harness repository
  (`ai_docs/transient/FARMD_AGENT_UTILS_HANDOFF_PLAN_20261209.md`).
-->

# farmd: hand-off plan for moving the job farm into agent-utils (December 9, 2026)

Author: planning agent, linux-desktop consumer team. Written December 9, 2026, about 8:30pm ET.
For: the owner's agent-utils team, who take the work from here, and the owner.

**What this is.** The linux-desktop team built a prototype "job farm": a small program on each desktop
that lends the machine's idle time to a shared job queue without getting in its owner's way. The owner
decided on December 9 (11:16am to 11:20am ET) to rename it, move it into `rrnewton/agent-utils` as
generic infrastructure, and have the agent-utils team develop it until it works on our Fedora desktop
(linux-desktop). This document is the plan for that move. It is self-contained; the sources are linked
at the end.

**Marks.** "Checked" means verified today against the named file, command or web page. "From memory"
means my background knowledge, not re-checked: test it before relying on it. "Estimate" is judgement.
I ran no farm code, changed no host, and wrote only this document.

## 0. Summary and the decisions that need the owner

1. **Name: `farmd`.** It is free on every package registry checked (section 1). Alternatives are listed.
2. **Shape:** one static `farmd` binary per box (`bootstrap`, `register`, `run`, `uninstall`), for Linux
   and Windows. HTCondor (the job scheduler we chose on December 7) runs its worker daemon inside a
   container that farmd starts and stops. Nothing of HTCondor is installed on the host. Every kill is
   dry-run (logged, not done) until the owner audits the log (section 2).
3. **Split:** all code goes to agent-utils and names no project. Everything about consumer-a is
   configuration files in our repository (section 3, with the schema).
4. **First step:** a branch `farmd-handoff-20261209` in agent-utils, one commit, holding the prototype
   code, its tests and a copy of this plan (section 4). Branch only: no pull request, no push to `main`.
5. **Then six phases** for the agent-utils team, each with a test that can run on linux-desktop and
   that can fail (section 5).
6. **Risks** (section 6): leaked containers and processes; the December 7 incident where every process
   of the login got a termination signal (cause still open); Windows; and the rule against running
   agent-utils tests in a team's login.

**Decisions and requests for the owner.** None of these blocks the first commit.

| # | Question | My recommendation |
|---|---|---|
| D1 | Confirm the name `farmd`. | Keep `farmd`. |
| D2 | `rrnewton/agent-utils` is a **public** repository (checked: GitHub reports `private=false`). The prototype code and a copy of this plan become world-readable. | Fine for the code, which is generic. The copy of the plan is scrubbed first (section 4.3). Say no if any of it should stay private. |
| D3 | A separate Unix user on linux-desktop (say `farmtest`) for the agent-utils team's live tests, with its own systemd user manager and rootless containers. Creating it needs root once. | Yes. It is the cheapest protection against a repeat of December 7: a stray signal from that user cannot reach the team's processes (section 6.2). |
| D4 | The HTCondor trial had a decision point of December 17 (set in the December 7 review). The move to agent-utils will not finish by then. | Keep HTCondor (no blocker was found; two of ten trial checks passed, none failed) and replace the date with the phase gates in section 5. |
| D5 | When may farmd run on Windows again? windows-desktop is the only Windows machine and is where the December 7 incident happened. | Not before phase 6, and only after the incident is explained or the owner accepts the risk in writing (section 6.3). |

## 1. The name

`farmd` is the default: the owner likes it, it is short, it reads as "the farm daemon", and it matches
the `d` suffix agent-utils already uses for daemons (`wrkslotsd`, `wrkvizd`).

**How I checked (December 9, about 8:00pm ET).** For each name: the crates.io, PyPI and npm registry
APIs (HTTP 404 means no such package); the Debian source-package API; the Fedora package API; Repology,
which indexes a few hundred distributions including nixpkgs, Homebrew and the Arch user repository; and
GitHub's repository search, counting repositories whose name is exactly the candidate among the 100
most-starred results. One general web search for `farmd`. As a control, `htop` showed as present on
every channel, so an "absent" answer means something.

**Limits.** These are exact-name checks. Distributions prefix some names (`rust-…`, `python-…`). The
GitHub count covers the top 100 results only. I did no trademark search. Nothing is reserved: if the
team will publish the crate, reserve the name on crates.io early.

| Name | Reasoning | Registries (crates.io, PyPI, npm, Debian, Fedora, Repology incl. nixpkgs) | GitHub | Verdict |
|---|---|---|---|---|
| **`farmd`** | The farm daemon. Short; the owner's pick. | Free on all | 1 exact-name repository: `Dotz0cat/farmd`, "half of a farm game", 9 stars, last pushed June 2023 | **Use it.** Near-names found by web search: `moogfarmd` (a Moogsoft monitoring daemon) and `farmingd` (a Tendermint blockchain module). Neither is the same string or the same field. |
| `wrkfarmd` | Matches the agent-utils family (`wrkslots`, `wrkslotsd`, `wrkviz`). | Free on all | 0 results of any kind | Best alternative if a house-style name is wanted. Harder to say aloud. |
| `backfilld` | "Backfill" is HTCondor's own word for work that runs only on idle capacity. | Free on all | 0 results of any kind | Clean, but too narrow: the program also governs GPU jobs and yields to CI. |
| `fieldhand` | A worker on someone else's farm, which is what each box is. | Free on all | 7 exact-name repositories; the largest is a dormant Ruby library (12 stars, 2019) | Usable. No `d`, so it reads less like a daemon. |
| `idlefarm` | Says what it does: farms idle time. | Free on all | 18 exact-name repositories, all idle-farming games | Avoid: every search for it returns games. |
| `lendbox` | You lend your box. | Free on all | 8 small exact-name repositories | Avoid: also the brand of a lending company (from memory). |

Rejected for a real clash: `farm` (taken on crates.io, PyPI and npm; it is the prototype's current binary
name, which is one more reason to rename), `farmhand` (npm), `gleaner` (PyPI, npm), `fallow` (crates.io,
npm, Homebrew, Arch), `yieldd` (GitHub `juhokoskela/yieldd`, "Turn your idle Mac into a CI runner",
pushed December 3, 2026: the same idea) and `sparecycles` (GitHub `colmeabhi/sparecycles`, a volunteer
computing platform, pushed December 3, 2026).

## 2. The target architecture (owner-approved, December 9)

```
 the pool's server (central manager + submit point; for us: farm.example.net)
        ^   outbound connections only; one token per box; no inbound port on the box
        |
 +------+------------------------------- one box ------------------------------------+
 |  farmd  (one static binary, runs as the user, no root)                            |
 |    bootstrap   check the host, install one user service, pull the pinned image    |
 |    register    measure the box (CPUs, memory, disk, speed), install the token     |
 |    run         the governor loop + start and supervise the worker container       |
 |    uninstall   remove everything bootstrap and run created; refuse if work is live|
 |                                                                                   |
 |  container started by farmd:  HTCondor's execute daemon + the job it is running   |
 +-----------------------------------------------------------------------------------+
```

**What stays from the prototype.** The governor: a loop that reads how busy the box is (a person at the
keyboard, a game, CI, a busy hook) and decides one of three levels, Idle, Desktop or Gaming. It applies
CPU and memory limits and tells HTCondor whether the box may take work. It reads only totals the kernel
already keeps (Linux control-group files; one counter read per second on Windows), never a scan of
every process. Measured cost on windows-desktop: 0.55% of one CPU.

**What changes.**

| Today (prototype) | Target |
|---|---|
| Three programs: a Rust binary `farm`, a 492-line Bash installer, a 230-line PowerShell helper | One Rust binary, `farmd`, built for Linux and Windows |
| HTCondor unpacked from a tarball into the user's home directory, started by a hand-written service unit and wrapper scripts | HTCondor's execute daemon inside a container image pinned by digest; farmd starts, watches and removes it |
| Kills (when live) wrote `cgroup.kill` on a whole shared slice | A kill may only ever target a container farmd itself created, by its recorded ID |
| consumer-a host names and project names in code and templates | No project name anywhere; all of it in configuration |

**Host kept clean: the whole footprint.** After `bootstrap` a Linux box holds exactly: the `farmd`
binary; one configuration file; one state directory (decision log, ledger, registration result, the
token at mode 600); one systemd user service and one slice (a control group farmd owns); and container
images and containers labelled `farmd`. On Windows: the binary, the same two directories under the
user's profile, and one logon entry. Every item is written to a ledger as it is created, and `uninstall`
removes exactly the ledger's contents. Logs are kept unless `--purge` is given.

**Safety rules (owner, December 7, 2:06pm ET; they bind the new code).**

1. **Kills are dry-run by default.** `kill_mode = "dryrun"` writes a `WOULD kill …` record and a
   warning, and does nothing else. HTCondor's own eviction is off (`PREEMPT = False`). When the governor
   says no, the box only refuses new jobs. Live kills return only after the owner audits the `WOULD`
   records.
2. **Throttle before killing.** The live levers are CPU caps, idle CPU priority and a soft memory limit
   at 80% of the hard one, with swap disallowed.
3. **Kill only what farmd started.** When kills go live: a container farmd launched, named by ID. Never
   a unit, process, process group or control group it did not create.
4. **No secrets in git, command lines, output or logs.** Tokens arrive on standard input or from a
   mode-600 file.
5. **Experiments run on linux-desktop first**, announced to its team beforehand, then on other hosts.

**One open design question, for phase 2.** The owner's rule 3 needs each job to be separately killable.
Two ways:

- **A. One container per slot (recommended starting point).** A "slot" is one job's worth of the box.
  farmd starts one container per slot; a slot runs at most one job, so "the job" and "the container
  farmd started" are the same thing. No containers inside containers. Stopping a job is: ask HTCondor
  inside that container to give the job back, then stop that container after a short grace. Cost: the
  job's software must be in the worker image or brought by the job.
- **B. A container per job, launched by farmd on HTCondor's request.** More flexible (each project
  brings its own image) but farmd must proxy the job's input, output and exit code. More code.

Start with A; move to B only if a project cannot live with a shared base image.

## 3. The split: generic code in agent-utils, consumer-a in configuration

Owner, 11:19am ET: *"farmd lives in the agent-utils submod and we install it and configure it for our
purposes... everything project-specific should be part of the local configuration files."*

**The rule.** If a string names consumer-a, our server, our hosts, our queue paths or our jobs, it is
configuration and lives in our repository. If it is logic, it is farmd and lives in agent-utils. farmd
reads configuration; it never contains a default that names us.

### 3.1 Where our configuration lives (proposal)

A directory `farm/` in the consumer-a project repository (our team settles the exact path in step N1):

```
farm/
  pool.toml                    which pool to join (shared by every box)
  boxes/linux-desktop.toml     one file per box: its name, projects, slot size, overrides
  boxes/windows-desktop.toml       …
  projects.toml                project shares and job classes
  hooks/busy-validate-queue.sh the "our validate queue is busy" check
  jobs/selfplay-chunks.sh      job scripts and submit templates
  server/                      the central manager's own settings (cm.conf, cm-groups.conf)
  runbooks/                    S1-MEASUREMENTS.md, the per-host change log
```

`farmd bootstrap --config farm/pool.toml --config farm/boxes/<box>.toml --config farm/projects.toml`
merges the files (later ones win), validates them, and writes the merged result to the box
(`~/.config/farmd/farmd.toml`). `farmd doctor` reports when the installed copy differs from its sources.
The token is never in any of these files; only its path is.

### 3.2 The schema

Written as TOML. The key names are the contract; the agent-utils team may choose the parser. Values
shown are ours and appear only in our repository. Renames from the prototype: `selfplay` becomes
`backfill` and `train` becomes `batch` (the two job classes from the December 7 design).

```toml
schema_version = 1

[pool]                                   # farm/pool.toml
host = "farm.example.net"               # central manager; was hardcoded in three files
collector_port = 9618
trust_domain = "farm.example.net"
uid_domain = "farm.example.net"
identity_template = "farm-{box}@farm.example.net"   # the name the box's token is issued to
execute_image = "<registry>/farmd-execute@sha256:<digest>"  # pinned by digest, never by tag
token_file = "~/.local/state/farmd/token"            # mode 600; never committed
token_ttl_days = 30
enrollment = "ssh"                       # "ssh" today; "request" once phase 7 exists

[box]                                    # farm/boxes/linux-desktop.toml
name = "linux-desktop"
projects = ["consumer-a"]                  # allow-list; a job for any other project is refused. "any" is rejected.
cpus = 4                                 # slot size; small on a shared development box
mem_mb = 8192
disk_gb = 50                             # scratch space offered to jobs
gpu_allowed = false
scratch_dir = "~/.local/state/farmd/scratch"

[governor]                               # defaults live in farmd; a box overrides what it needs
log_only = true                          # decide and log, change nothing (first days on any box)
kill_mode = "dryrun"                     # "live" only after the owner's audit and phase 3
listen = "127.0.0.1:47811"
poll_ms = 200
idle_threshold_s = 300
helper_expected = false                  # true where a desktop-presence signal must exist
helper_stale_s = 10
desktop_cpu_pct = 50
gaming_cpu_pct = 10
gpu_demand_pct = 25
gpu_demand_mb = 3072
cpu_demand_pct = 25
free_ram_min_mb = 4096
restore_after_s = 30
vacate_grace_s = 3                       # was htc_grace_s
memory_max = "25%"
memory_high_pct = 80                     # swap is always 0 and is not configurable
ci_slice = "farm-ci.slice"               # optional: where this box's CI runners live
ci_idle_procs = 3
report_tz = "UTC"           # was hardcoded in the report command

[[busy_hooks]]                           # zero or more; run off the main loop
name = "validate-queue"
cmd = "/path/to/checkout/farm/hooks/busy-validate-queue.sh"   # exit 0 + a reason on stdout = busy
interval_ms = 1000
timeout_ms = 500

[benchmark]                              # phase 4
reference_score = 0                      # set once, from the reference box; 0 = not calibrated, register refuses
min_multiplier = 1.0                     # a fast box never shrinks a timeout
max_multiplier = 10.0                    # slower than this: flag the box, do not register it
ad_attr = "FarmSpeedMultiplier"

[projects.consumer-a]                      # farm/projects.toml
quota_share = 0.75                       # server side; rendered into the central manager's settings
submit_owner = "consumer-a"
env_aliases = { FARMD_SPEED_MULTIPLIER = "VALIDATE_SPEED_MULTIPLIER" }

[projects.consumer-a.jobs.selfplay]
class = "backfill"
script = "farm/jobs/selfplay-chunks.sh"
max_retries = 5
mounts = ["<checkout>:/farm/repo:ro", "<results dir>:/farm/out"]
```

farmd must **refuse to start** on an unknown key, a missing required key, `kill_mode` other than the
two legal values, a `projects` list containing `any`, or a token file that is not mode 600.

### 3.3 Every inventory file: which side it lands on

"agent-utils" means the hand-off branch. "Ours" means our repository's `farm/` directory. Line counts
and the strings to remove are from the inventory (checked against `farm-join-20261208` at `262518dc01`).
I ran agent-utils' own client-name pattern over the tree: **63 lines in 14 files** name us; 32 of those
lines are in the 7 files that go to agent-utils and must be scrubbed, the rest are in files that stay.

| Prototype file | Side | What happens to it |
|---|---|---|
| `farm/src/policy.rs` (264 lines, 10 tests) | agent-utils | Copied as is. Phase 0 renames `selfplay`/`train` to `backfill`/`batch`. |
| `farm/src/main.rs` (908 lines, 2 tests) | agent-utils | Copied as is. Phase 0 fixes the hardcoded time zone and the CI log churn. |
| `farm/Cargo.toml`, `Cargo.lock` | agent-utils | Copied; the crate has no dependencies. |
| `farm/setup/farm-setup.sh` (492 lines) | agent-utils, as reference | Kept under `prototype/` as the behaviour to port into `bootstrap`, `doctor`, `uninstall`. One line (349) names our server: scrub. |
| `farm/windows/farm-helper.ps1` (230 lines) | agent-utils, as reference | Kept under `prototype/` as the behaviour to port into the Windows build. |
| `farm/htcondor/execute.conf.in` | agent-utils | Template. Three lines name our server: replace with placeholders filled from `[pool]`. |
| `farm/htcondor/htc-start.sh`, `htc-job-wrapper.sh` | agent-utils, as reference | Superseded by the container; kept under `prototype/` until phase 2 lands. |
| `farm/htcondor/farm-level-probe.sh` | agent-utils | Goes into the worker image (it publishes the governor's decision to HTCondor). |
| `farm/htcondor/cm.conf`, `cm-groups.conf` | **Ours** (`farm/server/`) | Our server's settings. agent-utils gets a scrubbed example of each for the local test pool. |
| `farm/htcondor/README.md`, `farm/README.md` | Both | Generic text to agent-utils, scrubbed (20 lines name us). Our worked examples to `farm/runbooks/`. |
| `farm/tests/test-leave.sh` (9 cases) | agent-utils | Copied as is. |
| `farm/tests/test-join-htc.sh` (21 cases) | agent-utils | Copied; five lines use our project name as a sample: replace with `proj-a`. |
| `farm/tests/test-measure.py`, `start-time.py`, `share-report.py` | agent-utils | Copied; three lines hardcode our project, group and 0.75 share: scrub now, turn into flags in phase 0. |
| `farm/tests/accept.sh`, `real-ci-watch.sh`, `htc-evict-timing.sh` | agent-utils | Copied as is (live-host measurement harnesses; not run by the stub suites). |
| `farm/tests/S1-MEASUREMENTS.md` | **Ours** (`farm/runbooks/`) | Our runbook. |
| `farm/jobs/idle-burn.sh`, `test-load.sh`, `gpu-hold.sh`, `gpuhold.c` | agent-utils | Synthetic test loads. Copied as is. |
| `farm/jobs/s1-7/consumer-a.sub`, `consumer-b.sub` | **Ours** (`farm/jobs/`) | Our submit files. |
| `consumer-a-jobs/busy-validate-queue.sh` | **Ours** (`farm/hooks/`) | Our busy hook. Broken on linux-desktop today (step N2). |
| `consumer-a-jobs/selfplay-chunks.sh` | **Ours** (`farm/jobs/`) | Our job. |
| `NOTES.md` | **Ours** (`farm/runbooks/`) | Per-host change log. |

### 3.4 Every capability: status today, side, and phase

| Capability | Today | Side | Phase |
|---|---|---|---|
| Decision policy (Idle, Desktop, Gaming) | Done, tested (10 unit tests; live on two hosts) | agent-utils | carried |
| Dry-run kill default | Done, tested (2 unit tests; live on linux-desktop) | agent-utils | carried |
| Linux CPU and memory throttling | Done, tested live | agent-utils | carried |
| Decision log, snapshots, labels, report | Done, tested live; time zone hardcoded | agent-utils | 0 |
| Refusing `leave` while CI or jobs are live | Done, stub-tested (9 cases); never run live | agent-utils | 1 |
| Join in log-only mode, with `doctor` | Done, tested (21 stub cases; live on linux-desktop, December 9, 12:00pm ET) | agent-utils | 1 |
| Token hand-over (standard input, mode 600) | Done, stub-tested; never run live on linux-desktop | agent-utils | 1 |
| Windows presence and demand detection | Done in PowerShell, tested live on windows-desktop | agent-utils | 6 |
| Fair-share settings and measuring scripts | Stub-tested only; never applied to the server | Ours (settings), agent-utils (scripts) | N4 |
| **One static binary, four subcommands, two systems** | **Missing** | agent-utils | 1, 6 |
| **HTCondor's daemon in a farmd-managed container** | **Missing** | agent-utils | 2 |
| **Per-job kill isolation** | **Missing** | agent-utils | 3 |
| **Register the box's resources; speed benchmark; multiplier** | **Missing** | agent-utils | 4 |
| **Timeouts scaled by the multiplier in our validate runner** | **Missing** | **Ours** | N3 |
| **Presence detection on a native Linux desktop** | **Missing** | agent-utils | 5 |
| **Busy hook that works across our dev container** | **Broken** | **Ours** | N2 |
| Decision log floods during CI (a process count in the cause string) | Missing fix | agent-utils | 0 |
| Enrolling a donated or rented box without root SSH | Missing | agent-utils | 7 |
| `submit` and `status` wrappers | Missing | agent-utils (later) | 7 |
| Reaction time to a real CI job | Never measured (the watcher died on December 7) | Ours | N4 |

## 4. The migration: the first commit

Owner, 11:20am ET: *"make the initial handoff commit to an agent-utils branch. The other team can take
it from there and implement the rest of the plan."*

### 4.1 What the branch is

- Branch `farmd-handoff-20261209` in `rrnewton/agent-utils`, cut from the current `main`, one commit.
  It does not exist yet (checked: GitHub returns "Branch not found").
- Pushed as a branch only. No pull request, no merge, no push to `main`. agent-utils normally lands
  straight on `main` and keeps no branch backlog; its guide allows a branch for "handing work to
  another machine", which is this. The agent-utils team lands it their own way and then retires the
  branch.
- Our side then posts the branch name and the link to this plan to the lead team.

### 4.2 What is in the commit

A **faithful transplant**: the prototype as it stands, with our names removed and nothing else
changed. The rename to `farmd` inside the code (binary, service names, paths, configuration keys) is
phase 0, done by the agent-utils team in one mechanical commit. Reason: a transplant whose test counts
equal the inventory's can be verified by the people handing it over; a transplant plus a rename cannot.

```
rs/farmd/                      a standalone crate, NOT yet a member of the rs/ workspace
  Cargo.toml  Cargo.lock       from farm/
  src/main.rs  src/policy.rs   from farm/src/, unchanged
  README.md                    from farm/README.md, scrubbed
  HANDOFF_PLAN.md              this plan, scrubbed (section 4.3)
  htcondor/                    execute.conf.in (placeholders), farm-level-probe.sh, README.md (scrubbed)
  examples/                    cm.conf.example, cm-groups.conf.example, farmd.example.toml (section 3.2 with placeholder values)
  prototype/                   setup/farm-setup.sh, windows/farm-helper.ps1, htcondor/htc-start.sh, htcondor/htc-job-wrapper.sh
  tests/                       test-leave.sh, test-join-htc.sh, test-measure.py, start-time.py, share-report.py,
                               accept.sh, real-ci-watch.sh, htc-evict-timing.sh
  jobs/                        idle-burn.sh, test-load.sh, gpu-hold.sh, gpuhold.c
```

Not in the commit: `consumer-a-jobs/`, `cm.conf`, `cm-groups.conf`, `jobs/s1-7/`, `S1-MEASUREMENTS.md`,
`NOTES.md`, any token, key, IP address or real host name of the server.

Why outside the workspace for now: agent-utils denies undocumented public items across its workspace,
selects every check for a path it has not classified, and verifies that each crate is publishable on
its own (checked in its `rs/Cargo.toml`, `AGENTS.md` and `scripts/`). Adopting the crate under those
rules is real work that belongs to the team that owns them (phase 0). Keeping the crate standalone in
the first commit means the branch cannot redden anything that exists.

### 4.3 Rules the commit must meet (agent-utils' own, checked in its `AGENTS.md`)

1. **No client names.** agent-utils rejects the name of any project that consumes it, in every tracked
   file, comments and dated records included (`scripts/check_client_names.py`). So the copy of this plan
   that goes into the branch is scrubbed: our project name becomes `consumer-a`, the dummy second
   project `consumer-b`, our server `farm.example.net`, and a note at the top says these are
   redactions and where the full version lives. This file, in our private repository, stays complete.
2. **The repository is public.** No server address, key name, token or account name.
3. **Commit title** `farmd: <plain sentence>`; **commit body** starts with the agent's identifier in
   square brackets (the model that wrote it), as agent-utils requires for anything published.
4. **Evidence in the commit body:** the five commands below, run from `rs/farmd/`, with their counts.
   They are the prototype's own stub suites (temporary directories and fake `systemctl`, `podman` and
   `cargo` on the path; they change nothing on the host) and must match the inventory exactly:

   | Command | Must print |
   |---|---|
   | `CARGO_BUILD_JOBS=4 CARGO_TARGET_DIR="$PWD/target" cargo test` | 12 passed, 0 failed |
   | `bash tests/test-leave.sh` | 9 passed, 0 failed |
   | `bash tests/test-join-htc.sh` | 21 passed, 0 failed |
   | `python3 tests/test-measure.py` | 2 passed, 0 failed |
   | `mypy --strict tests/start-time.py tests/share-report.py tests/test-measure.py` | no issues in 3 files |

5. **Two name checks before the push,** run from the agent-utils checkout:
   `python3 scripts/check_client_names.py` and `python3 scripts/check_confidential_names.py`. Both are
   read-only scans. Do **not** run agent-utils' `make validate` in our login (section 6.4).
6. **Verify the push** by reading the branch back from GitHub, not by the exit code.

## 5. Phased work

Phases 0 to 7 are the agent-utils team's. Steps N1 to N4 are ours and run alongside. Every gate is a
test that can fail; where a phase adds a guard, the gate includes the case the guard must refuse.
"On linux-desktop" means as the dedicated test user (decision D3) or in a throwaway container, after
the usual announcement to the linux-desktop team. Thresholds marked "estimate" are starting points to
tune.

The owner's host order is unchanged: linux-desktop, then windows-desktop, then desktop-3 and the fourth
desktop, then a cheap rented spot machine, then donated machines.

### Phase 0. Adopt the crate under agent-utils' rules

Work: make `rs/farmd` a workspace member (documentation on public items, the component registry, a user
guide). Rename the binary, units, paths and keys to `farmd`. Rename the job classes to `backfill` and
`batch`. Make the report's time zone a setting (`governor.report_tz`). Stop the decision-log flood
during CI: the cause string carries a process count that changes on every fork, so each change writes
a line; compare without the count. Turn the hardcoded project, group and share in the two measuring
scripts into flags.

**Gate (anywhere; no host change).** The five commands of section 4.3 still pass with the same counts or
more, plus three new tests: (a) a CI job whose process count changes 50 times produces exactly one
decision line, and the same test fails on the unfixed code; (b) the report prints the configured zone
and a different zone when the setting changes; (c) the client-name check passes on the tree.

### Phase 1. One binary on Linux: `bootstrap`, `doctor`, `uninstall`, the token half of `register`

Work: port the Bash installer into the binary. Load and validate the configuration of section 3.2.
Keep the ledger. Keep both refusals of the old `leave`: never proceed while CI runners or jobs are
live, and fail closed when that cannot be determined. Governor only at this stage; no HTCondor yet.

**Gate, stub level (anywhere).** The 9 `leave` cases and the 21 join cases, re-expressed against the
binary with fake `systemctl` and `podman`, all pass. New refusal cases, each asserting a non-zero exit
and no file written: unknown key; `projects = ["any"]`; token file not mode 600; `kill_mode = "banana"`.

**Gate, live on linux-desktop.** The host still has the Bash prototype installed (its ledger is
`~/.local/state/farm/installed.txt`), so `farmd bootstrap` must refuse while that ledger exists; test
the refusal, then test as the dedicated user. There: `farmd bootstrap --log-only`, then `farmd doctor`
(every line ok), then `farmd uninstall`. Pass when a listing of the user's home directory, systemd user
units and containers taken before `bootstrap` equals the one taken after `uninstall`, apart from the
kept log directory. Run the cycle twice.

### Phase 2. HTCondor's execute daemon in a container farmd manages

Work: a build recipe for the worker image (HTCondor's execute daemon plus the level probe), pinned by
digest. `farmd run` starts one container per slot inside farmd's own slice, watches it, restarts it on
failure with a back-off, and removes it on stop. Outbound-only networking through HTCondor's
connection broker. The token is mounted read-only. Settle the design question of section 2.

Build the image ourselves from HTCondor's pinned release rather than using the project's Docker Hub
images directly: Docker Hub describes `htcondor/execute` and `htcondor/mini` as a "technology preview"
(checked today). They remain useful for the test pool below.

**The local test pool.** So that this gate needs neither our server nor any consumer-a setting, the test
starts a second container holding a central manager and submit point (built from the same recipe, or
`htcondor/mini`), on a private container network, with a throwaway token made for the run.

**Gate, live on linux-desktop.** Against the local test pool:
1. `bootstrap`, `register`, `run`; within 60 seconds the pool lists the box's slot with its box name
   and project list.
2. A job for an allowed project runs and completes.
3. A job for a project **not** on the box's list is still idle after 120 seconds (it must never start).
4. With the governor forced to "busy" (a busy hook that exits 0), a new job stays idle, the running job
   is untouched, and the decision log gains exactly one `WOULD kill` record.
5. Host stays clean: no file named `condor*` exists outside farmd's state directory and the container
   store.
6. **Leak check:** 20 cycles of start, run a job, stop. After each cycle the number of containers, of
   control groups under farmd's slice, and of processes owned by the test user returns to the
   pre-cycle count. Then `kill -9` the farmd process itself mid-job (its own PID, read from its service)
   and restart it: it must find and adopt or remove the container it left, never start a second one.
7. `uninstall` restores the before-and-after listing of phase 1.

### Phase 3. Per-job isolation and an auditable kill trail

Work: every `WOULD kill` record names the exact container ID and job it refers to. Implement the live
path behind the dry-run default: ask HTCondor in that container to give the job back, then stop that
container after the grace period. No other mechanism: no signal to a host process or process group, no
`cgroup.kill`, no `systemctl stop` of anything farmd did not create.

**Gate, static (anywhere).** A test scans farmd's source and fails if any of these appear outside one
small, named module: a call to `kill` in any form, `pkill`, `killall`, `cgroup.kill`, `wsl --shutdown`,
`wsl --terminate`. Prove the test can fail by adding a forbidden call and watching it go red.

**Gate, live on linux-desktop, only as the dedicated user and only against the local test pool.** With
`kill_mode = "live"` set in that throwaway configuration: two slots each running a job, plus one
unrelated container started by the test, not by farmd. Trigger a stop for slot 1. Pass when slot 1's
container is gone and its job is back in the queue as idle; slot 2's job and the unrelated container
are still running; and no process outside slot 1's container received a signal (the unrelated
container logs any signal it gets). Production stays on `dryrun` until the owner's audit.

### Phase 4. Fleet registration: resources, speed benchmark, speed multiplier (owner's fleet design)

Owner, December 8, 10:44pm ET (consumer-a fleet tracking record): a worker must plug in, register its
shape (CPUs, memory, disk) and start pulling jobs; registration includes a tiny single-thread speed
benchmark that sets a speed multiplier; timeouts scale by it on slow machines.

Work in farmd:
- `farmd register` measures logical CPUs, memory, free disk on the scratch directory, architecture and
  whether a GPU is present, and writes the result to its state directory.
- **The benchmark:** fixed, deterministic, single-threaded work of about 1 to 3 seconds that exercises
  both arithmetic and memory (a hash loop plus a walk over an array larger than the CPU cache, since
  compiling and testing are memory-bound). Take the best of three runs. Record the governor's level at
  the time, and refuse to register a score measured while the box was not Idle.
- **The multiplier:** `reference_score / score`, clamped to `[min_multiplier, max_multiplier]`. A box
  half as fast as the reference gets 2.0. The reference is one number in configuration, measured once
  on linux-desktop by the same binary.
- **Publishing:** the box's advertisement to the pool carries its resources, the raw score and the
  multiplier. Every job's environment carries `FARMD_SPEED_MULTIPLIER`, plus any alias a project
  configures (ours: `VALIDATE_SPEED_MULTIPLIER`).
- The slot size offered comes from `[box]`, never above what was measured.

**A limit to state plainly.** The multiplier describes the hardware, not how loaded the box is. A job
running under the Desktop cap (50% of CPUs) is slower than the multiplier says. So a job with hard
timeouts should require an Idle box, and the multiplier must not be sold as a cure for timeouts on a
contended machine. Both December 8 timeout failures we know of were contention, not slow hardware.

**Gate (anywhere).** Unit tests of the arithmetic: score equal to the reference gives 1.0; half gives
2.0; both clamps hold; a zero, negative or missing score or reference is refused, not defaulted.

**Gate, live on linux-desktop.**
1. Five runs on the idle box differ by at most 5% from their median (estimate).
2. **The benchmark can see slowness:** run it under a 50% CPU quota (a transient systemd scope for that
   one process); the multiplier must come out between 1.8 and 2.2 (estimate). If it reads about 1.0,
   the benchmark is measuring the wrong thing.
3. A job in the local test pool prints `FARMD_SPEED_MULTIPLIER`, and it equals both the registered
   value and the value the pool shows for the box.
4. A configured disk or memory figure larger than the measured one is refused at `register`.

### Phase 5. Presence on a native Linux desktop

Needed before desktop-3 and the fourth desktop, where a person sits at a Linux session. Today a native
Linux box always reads as idle unless CI or a busy hook fires. Work: read the session's idle state from
the login manager (its "idle hint"; from memory, test it on a real desktop session), plus non-farm CPU
and GPU demand from control-group totals.

**Gate.** Stub: recorded login-manager answers (active, idle, no session, error) give the expected
level, and "error" gives the named `helper_lost` state with the Desktop cap, never "idle". Live on
linux-desktop: log-only for at least 24 hours with every level change carrying a cause.

### Phase 6. The Windows build

Work: build `farmd.exe` as a static binary. Port the PowerShell helper's detection into it: input idle
time, the full-screen signal, and the per-second process and GPU counter reads, with the same exclusions
the prototype measured (the virtual-machine processes; the desktop compositor's bogus GPU memory
figure). Decide how the Linux side runs on a Windows box; the options are a container inside the user's
existing WSL guest (what the prototype did) or a dedicated WSL guest that farmd imports and removes.
farmd must never restart WSL and never edit `.wslconfig`: it prints those steps for a person.

Windows system calls need `unsafe` Rust or a bindings crate; agent-utils forbids or denies `unsafe` in
several crates (checked), so agree the policy for this one before starting.

**Gate on linux-desktop (no Windows needed).** The Windows target cross-compiles. The shared logic
passes its tests. A replay test feeds helper lines recorded on windows-desktop on December 7 through the
policy and gets the decisions the prototype logged.

**Gate on windows-desktop (cannot run on linux-desktop; entry condition is decision D5).** In an announced
window with every lane checkpointed and pushed: detection only, log-only, for a day; then the phase 2
gate; then the three checks the December 7 review set for Windows: it survives sleep and resume, reboot
and logon, and a WSL shutdown without hand repair.

### Phase 7. Later: boxes we do not own

Enrolling a rented or donated machine without root SSH to the server (the box asks for a token; the
owner approves it with one command). Prebuilt, checksummed `farmd` binaries, since a donor will not
compile agent-utils. Thin `submit` and `status` wrappers. Gate for enrollment, on linux-desktop against
the local test pool: a request that is not approved yields no token and no slot; an approved one yields
a token that can advertise a worker and cannot submit a job.

### Our steps (linux-desktop team), alongside

| Step | Work | Test |
|---|---|---|
| N1 | Create `farm/` in our repository with the files of section 3.1, moved from the prototype branches. | `farmd` (phase 1 onward) loads it without error; a grep of agent-utils for our names finds nothing. |
| N2 | Fix the busy hook across the dev container. Found live on December 9: on linux-desktop the validate queue's tickets are written inside the dev container to a path the host cannot see, and the process IDs in them are the container's, so the host-side hook reported "not busy" through two real validates. Point the queue at a directory mounted on both sides, and judge liveness by a file lock or a fresh heartbeat time, not by a process ID. | Start a real validate in the dev container: the host hook prints busy within 2 seconds. Kill the validate uncleanly: the hook prints not-busy within 10 seconds. |
| N3 | In our validate runner, add one speed multiplier (default 1.0, never below 1.0) that scales **every** step timeout, the default and the per-step ones, and the browser-shard timeouts. Today the override scales only the default. | With the multiplier at 2, a step that takes 1.5 times its timeout passes; at 1 it is killed. |
| N4 | Bump our agent-utils pin, install farmd on linux-desktop with our configuration, join the real pool (the step we called "C"), then the measurements never done: fair share between two projects, start time on an idle box, reaction to a real CI job. | The existing runbook, with dry-run kills throughout. |

Until phase 2 passes, the Bash prototype stays installed on linux-desktop in log-only mode, and its
source stays on the consumer-a private harness repository branches. I recommend no further investment in the Bash installer.

## 6. Risks

### 6.1 Leaked slots, containers and processes

What can leak: a worker container that outlives farmd; a job that outlives its container's HTCondor
daemon; a slot the pool still lists after the box left; a control group that is never removed; a
container record left behind after a hard kill (seen in the prototype: a `cgroup.kill` left a stale
container entry); the image store growing with each new digest; and a job the pool holds for a
vanished box (HTCondor waits out a lease before rerunning it elsewhere; 40 minutes by default, from
memory).

What the plan does about it: farmd owns exactly one slice and labels every container, so "what is
ours" is one query; the ledger records everything created; on start farmd reconciles what it finds
against the ledger before starting anything; `uninstall` refuses while work is live; old image digests
are pruned on upgrade. The tests are phase 2's leak check (20 cycles back to baseline, and a hard kill
of farmd itself) and the before-and-after listing in phases 1 and 2. `doctor` should count containers
and control groups and fail on any it does not recognise. Shorten the job lease for backfill work.

### 6.2 The December 7 login-wide termination (cause still open)

On December 7, at 1:26pm and 3:24pm ET, every process of our user on windows-desktop received a termination
signal in the same instant, twice. It took down the whole team. It is tracked in
[agent-utils issue #378](https://github.com/rrnewton/agent-utils/issues/378) (still open, last updated
December 7). What is known: agent-utils' own tests were running both times, but they are weeks old;
HTCondor logged the sender as process 0, user "nobody", which points to a sender outside the Linux
guest, at the level of the WSL virtual machine; the farm prototype and its Windows helper had been
installed that morning. Our own notes call the farm prototype the leading suspect. **Nobody has
identified the sender.** The same signature has not been reported on linux-desktop, which has no WSL.

What follows for farmd:
- farmd must be unable to do this. It signals nothing except through the one module of phase 3, which
  acts only on container IDs it recorded. The static test in phase 3 enforces that.
- The agent-utils team's live tests run as a separate user (decision D3). A signal sent to "every
  process I may signal" from that user cannot reach the team's login.
- Windows comes last (phase 6), in an announced window, detection first.
- Kills stay dry-run. The prototype's live-mode results from December 7 (eviction in about 1.5 seconds,
  backstop kill 0.55 seconds) describe a mode that is now off.
- Open question worth an hour of someone's time before phase 6: whether anything the prototype did
  from inside WSL to start the Windows helper (it launched a hidden PowerShell through WSL's Windows
  interop) can make Windows tear down the guest's session. That would fit the evidence, and I have not
  tested it.

### 6.3 Windows

- One Windows machine exists, and it is the lead team's home. Every Windows experiment risks that team.
- A Windows box contributes only while its user is logged in, and WSL runs only while it has a reason
  to: the prototype needed a keep-alive. A change to `.wslconfig` needs a WSL restart, which kills
  every agent on that machine.
- Detection that counts only keyboard and mouse misses controller-only play; the prototype measures
  what non-farm programs use instead. Keep that.
- "Static binary" on Windows means linking the C runtime statically; the cross-compile gate catches a
  build that quietly needs a runtime library.
- GPU jobs in containers under WSL are untried.

### 6.4 No agent-utils tests in a team's login

Our standing rule since December 7: agent-utils' `make validate`, its `scripts/validate.py` and
agentctl's `cargo test` run only in a throwaway container or as a separate user, never in the team's
login on windows-desktop or linux-desktop. Building is fine. The agent-utils team's own audit after the
incident found 11 tests that signal processes they cannot prove they started, and skipped them.

What follows for farmd:
- farmd needs a test entry point that runs **only farmd's tests** (for example
  `cargo test --manifest-path rs/farmd/Cargo.toml`, or `-p farmd` once it is a workspace member), so
  nobody working on the farm ever has a reason to run the whole workspace's tests in a live login.
- farmd's own tests must follow the rule the audit enforced: a test may only signal a process it
  spawned and can prove it spawned. The stub suites today signal nothing.
- Once farmd is in agent-utils, agent-utils' full validation will include it. That full run still
  belongs in a container or under the separate user.
- For the first commit, our side runs only the five farm commands and the two name scans of
  section 4.3.

### 6.5 Smaller risks

- **Our pin of agent-utils.** We consume agent-utils as a pinned submodule that moves only when our CI
  is green. A farmd fix therefore reaches our boxes one pin bump later. The December 7 review preferred
  a small repository of its own for this reason; the owner chose agent-utils. Mitigation: boxes install
  a released farmd binary by version, not whatever the pin holds.
- **Rootless containers and control groups.** The design assumes the user's systemd manager may manage
  CPU and memory limits (standard on current Fedora and Ubuntu) and that rootless podman can place a
  container under farmd's slice. Phase 2's gate finds out on linux-desktop; a box where it fails needs
  `doctor` to say so plainly.
- **Version drift on boxes we do not own.** `bootstrap` must double as the upgrade command, and each
  box should advertise its farmd and image versions.
- **Two supervisors.** HTCondor and farmd both want to start and stop jobs. The rule from December 7
  stands: HTCondor starts and stops jobs; farmd publishes the box's level, sets limits, and is the
  timed backstop.
- **An unmeasured claim.** "A gate validate is at most 5% slower with the farm on" was never measured.
  It should be, before the farm runs beside real validates.

## 7. Sources

- Inventory of the prototype: [FARM_INVENTORY_20261209.md](<consumer-a-private-harness>/ai_docs/transient/FARM_INVENTORY_20261209.md) (linux-desktop team, December 9).
- The December 7 design review (in the consumer-a private harness repository).
- The prototype's hand-off notes and per-host change log (in the consumer-a private harness repository).
- The linux-desktop host steps: [FARM_FEDORA_HOST_STEPS_20261208.md](<consumer-a-private-harness>/ai_docs/transient/FARM_FEDORA_HOST_STEPS_20261208.md).
- Owner decisions of December 9, 11:16am to 11:20am ET, quoted above from the coordinator's notes; the owner's rules of December 7 are sections 4.1, 4.2 and 4.4 of our owner-directives file.
- Fleet design: consumer-a fleet tracking record, "Job farm: get it operational across all 4 desktops, then spot and donated machines" (owner, December 8, 10:44pm ET).
- Code: the consumer-a private harness repository branches `farm-prototype-20261207` (at `1fb97c044a`) and `farm-join-20261208` (at `262518dc01`), the latter being draft pull request [#19 (farm-join)](<consumer-a-private-harness>/pull/19).
- The incident: [agent-utils issue #378](https://github.com/rrnewton/agent-utils/issues/378).
- agent-utils' rules: its `AGENTS.md`, `rs/Cargo.toml` and `scripts/check_client_names.py`, read at its `main` on December 9.
- HTCondor's container images: https://htcondor.readthedocs.io/en/lts/getting-htcondor/for-docker.html and https://hub.docker.com/r/htcondor/execute .
- Name checks: crates.io, PyPI, npm, sources.debian.org, src.fedoraproject.org, repology.org and GitHub search, queried December 9, about 8:00pm ET.

## 8. Not verified

- Anything about HTCondor inside a rootless container on linux-desktop: untried. Phase 2 is where it
  is found out.
- The 40-minute default job lease, the login manager's idle hint, and that a job's environment can
  carry the matched box's values: from memory.
- The 5% and 1.8-to-2.2 benchmark thresholds: estimates.
- What desktop-3, the fourth desktop and a rented spot machine look like: I inspected none of them.
- Whether `lendbox` is a registered trademark: from memory, not searched.
