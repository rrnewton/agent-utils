# farmd changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.85.0] - 2027-01-02

### Changed

- The reason "all fitting workers full or vetoed" goes on to name for every machine what keeps the job away: a missing label, too little memory, CPUs or disk (free or at all), no free slot, a veto.

## [0.84.0] - 2027-01-02

### Fixed

- A worker that restarts while container jobs run reports them as lost at once. The server used to count them as running until their leases ended, and gave the whole computer no work for those minutes.

## [0.83.0] - 2027-01-02

### Added

- `assigned-labels.json` in the server's state directory gives a label to chosen workers without a change on those machines, so a job can name a group such as "either of these two".

## [0.82.0] - 2027-01-02

### Changed

- A background or backfill job whose result its submitter has read may go an hour later, not a day. Self-play results made several gigabytes a day on a small server.

### Fixed

- A job of negative priority no longer gains priority or a reserved worker by waiting. After some hours self-play of priority -100 stood before ordinary builds.

## [0.81.0] - 2027-01-02

### Changed

- A job of priority 900 or more is a gate. Room that comes free goes to it before any job of lower priority, without a pause, also when the other job is older or short. Before, every job whose time limit ended before the last running job's could pass, and limits are far longer than most jobs take. Only the server needs the update.

## [0.80.0] - 2027-01-02

### Added

- A failed job whose process the kernel killed for the memory limit says so first: "out of memory, booked 8 GiB: exit ...". This covers containers without a governor, where a build tool can hide the killed compiler.

## [0.79.0] - 2027-01-02

### Changed

- A busy worker asks for a newer release too. If there is one it finishes its running jobs, takes no new ones, and updates. Before, it put the check off until it was idle, which a worker in steady use never is. The pause note names the version.
- `farmd serve --keep-ended-ms` defaults to a day. The input of a job is deleted soon after the job ends; its record, log and results stay.

## [0.78.0] - 2027-01-02

### Added

- `holds` on a worker profile: a name for the lasting folder each of its jobs holds for itself, such as a checkout behind a lock. Of all profiles naming the same folder one job runs at a time; the next stays queued with the reason `cache in use` instead of sleeping with its processors reserved. Update the server first, and a worker's binary before its config names `holds`.

### Changed

- Waiting no longer puts a job before every other one. Each protection bound (30 minutes) of waiting adds 50 to its priority in the line, so a job of priority 100 passes one of 120 after half an hour and one of 400 after three and a half hours.
- A foreground job of priority 200 or more that no worker has room for has one worker drained for it from the start, not only after the protection bound.
- A worker that drains for a job still starts a job of higher priority, one with a better place in the line, and one whose time limit ends before the room can be free. A job holds room for half an hour, then lets everything pass for half an hour.
- `protected job ahead` names the job and the worker.
- `submit` warns when a job asks for more than half the memory of the largest machine that can run it.

## [0.77.0] - 2027-01-02

### Added

- A running job that used less than two seconds of processor time in ten minutes is named in the queue: its reason and its progress note begin with `idle for N min`. Such a job sleeps, for example on a lock, and holds its processors and memory. The worker measures it in the job's own control group, also without a governor; a job paused by the machine's owner doesn't count. Linux only.
- `farmd serve --keep-ended-ms` (default six hours): every ended job stays at least this long, also a collected one.

### Fixed

- Since 0.75.0 a collected job was deleted at once when more uncollected jobs than the retention bound were on the server; its state could not be asked and a second collection failed.
- A worker on the web address (`https://`) can fetch a job's input up to 64 MiB. The worker refused answers over 8 MiB and the server cut each blob there, so a source bundle over 6 MB ended as `could_not_run: response exceeded cap` after all attempts.

## [0.76.0] - 2027-01-02

### Added

- `max_writers` on a cache pool (`oci_runner.cache_pools.NAME`): at most so many jobs on that worker hold the pool `:rw` at once. A job beyond it stays queued, with the reason `cache in use`, and other jobs go on. Before, all started together, and all but one slept on the cache's lock with their processors and memory reserved.

### Fixed

- `protected job ahead` is also given to a job that is protected itself but must wait for an older one; it read `eligible` before.

### Upgrading

- Update the server first: an older server refuses a worker that advertises the limit. Update a worker's binary before its config names `max_writers`.

## [0.75.0] - 2027-01-02

### Added

- `farmd serve --hold-uncollected-ms` (default one day): an ended job stays until its submitter has collected it, or this time has passed since its end.

### Fixed

- Retention deletes the jobs that ended first, not those submitted first. A job that had waited behind a thousand others was deleted in the moment it ended, and its result was lost.

## [0.74.0] - 2027-01-01

### Added

- `farmd queue --active` leaves out jobs that have ended. The server filters, so a remote client reads the open jobs of a busy farm in one page instead of a dozen.

### Changed

- A protected job reserves one worker, the one nearest to having room, instead of every worker it could ever run on. Whole machines no longer stand idle behind one large job.
- `protected job ahead` is given as the reason only when the workers that have room for the waiting job are really held back.

### Upgrading

- Update the server first. An older server refuses `--active` with `bad-request`; plain `farmd queue` works with both.

## [0.73.0] - 2026-12-30

### Added

- `farmd-portal` supports an optional one-time contributor NDA gate (`--nda-text-file`, `--nda-title`, `--nda-exempt-email`, `--nda-exempt-emails-file`, `--nda-email-webhook-url`, `--nda-email-webhook-token-file`, `--nda-email-subject`). When enabled, non-exempt users must review the agreement and sign with their typed full name before registering a machine or minting a connection code; signed records persist atomically (`0600`) per email and NDA version SHA-256, and optionally post a copy to the configured email webhook.

## [0.72.0] - 2026-12-30

### Added

- A worker with no governor takes background jobs through its OCI runner, in a lane of their own: `background_jobs` (default 1) and `background_memory_bytes` (default half of `memory_bytes`). A background job holds no foreground slot or CPU, so foreground jobs run beside it, and its container gets every CPU the worker offers at nice 19 in an idle cgroup.

### Upgrading

- Update the server first. An older server refuses the lane; a worker then runs without it until it restarts.

## [0.71.0] - 2026-12-30

### Added

- `farmd fleet <view> --human` prints `now`, `summary`, `machines`, `load` and `jobs` as tables: worker state, CPU model, cores and foreground, background and farm CPU, RAM, disk, GPU, running jobs, warnings and pause reasons, 24-hour averages and alarms. JSON stays the default for every view but `summary`, so existing callers are unaffected.
- `farmd fleet machines` JSON carries `average_24h` for each machine.
- `-h` and `--help` work after every fleet view.

## [0.70.1] - 2026-12-30

### Changed

- `/farm` is split into four tabs (Machines, Utilization, History, Finished jobs) with the tab kept in the address. Each worker's warnings moved from one long list into a warning button beside its name, which opens its details at the warnings.

### Fixed

- Tapping the 24-hour CPU chart in a Machine utilization row now opens the machine's details; it used to do nothing. `/farm` is also sent with `no-cache, must-revalidate`.

## [0.70.0] - 2026-12-30

### Added

- Clickable per-machine hardware and live details drawer on `/farm` (`rs/farmd/portal/fleet.html`), accessible by mouse click or keyboard (Enter/Space, Escape to close) from both the Workers and Machine utilization tables, with sibling-daemon grouping and quick-switching for multi-daemon physical hosts (`ds-vcct5e7`).
- `farmd fleet now` worker rows now include backward-compatible hardware, live utilization (`utilization`), physical host grouping (`machine_id`, `peers_on_machine`), `active_jobs`, `oci_capabilities`, `governor`, `pause_note`, `disk_bytes`, `free_*`, and `gpu_model` fields.
- Worker host utilization (`HostLoad`) and advertisements (`Advertisement`) optionally report `cpu_model`, `memory_total_bytes`, `disk_total_bytes`, and `gpu_model` (from config, idle `cuda_probe`, or passive `/proc/driver/nvidia` reads without spawning `nvidia-smi` during active CUDA work). Upgrade the server first so older servers do not reject workers sending the new fields.

## [0.69.0] - 2026-12-29

### Added

- Generic `podman-oci` runners now support worker-declared named cache pools (`oci_runner.cache_pools`, with `ro`, `rw`, or per-slot `flock`-isolated `slot-rw` max modes and optional `write_submitters`), submitter-scoped `egress_submitters`, `/scratch` in `oci_runner.empty_mounts`, and flat `runtime_digests` in `OciRunnerAd` without exposing host filesystem paths on the wire (#735).
- Jobs targeting `podman-oci` can request declared caches explicitly via `SubmitBody.caches` / `farmd submit --cache NAME[:ro|:rw|:fresh]` (with `:fresh` mounting an isolated empty per-attempt directory for cold hermetic runs), routed by `static_fit` and re-verified fail-closed at worker execution time.

## [0.68.1] - 2026-12-29

### Fixed

- Approved worker credentials can upload native-sized artifacts over HTTPS. Other workers retain the ordinary request limit. Uploads still require a live lease and a declared output.

## [0.68.0] - 2026-12-29

### Added

- Each computer says whether the drive with the farm's data is encrypted: yes, no or unknown. The fleet page shows it. On a Windows PC without encryption the worker says how to turn it on and to save the recovery key first. farmd changes nothing itself. The Windows part asks Explorer, because Microsoft's documented way needs an administrator; anything but a clear yes is not counted as one.
- A laptop whose drive is not encrypted takes no jobs, as if its owner had paused it, and says why. "Unknown" only shows a warning, and a failed look doesn't undo an earlier clear answer.
- New computers can wait for approval: `adv token mint` and `mint-pairing` take `--waiting`. Such a computer can only `ping`; it gets no job, image or file until `adv token approve --id ID`; `adv token revoke --waiting` refuses it. The server log and the fleet page name those that wait. Computers registered earlier stay as they are.
- `reserved-labels.json` in the server's state directory maps a label to the worker ids that may carry it, so no computer can name itself, say, a build machine. The server drops the label from all others.
- A job that no owner allows says "waits: no machine takes this team's jobs".
- The server log names a request that kept the farm waiting for more than a second.

### Fixed

- Requests the server was too busy for are also counted when they come over the web address, and an absent web address counts as `backend-unreachable`.
- When a computer already holds a job's image in another packing, the worker says so and what to do.

## [0.67.6] - 2026-12-28

- The Windows program builds again: 0.67.4 and 0.67.5 had a server-only type that Windows never uses. Nothing else changed.

## [0.67.5] - 2026-12-28

- A worker that reaches the farm over its web address also asks again while the server is away: when the web server in front answers 502, 503 or 504, when an answer takes too long, and when it breaks off. In 0.67.4 only workers on a direct connection did. A wrong server key is still refused at once.
- All outputs of a job together wait at most one lease for a silent farm, not each of them.
- The farm server writes to its log how many requests it was too busy for, at most one line a minute.

## [0.67.4] - 2026-12-28

- The farm server keeps the job records in memory and changes them with each write; every 10 seconds it compares them with the files. Before, every request read and checked all of them, and with 1,000 finished jobs the server was too busy to answer in time.
- A worker asks again while the farm gives no answer, until its lease ends. A short restart of the server no longer costs a finished job its results.

## [0.67.3] - 2026-12-28

- **What your computer takes, replacing the rule of 0.67.1:** every computer with Podman runs any farm job that fits the limits its owner set, always in a sealed container without network. A list of job kinds (`profiles`) adds kinds of its own and no longer keeps the others out. The limits for CPU, memory and disk stay as you set them, and so does your pause file. The worker says so in one sentence in its log, with your limits and how to pause. `"farm_containers": false` still says no to these jobs.
- **Graphics card:** a computer whose owner set `gpu_memory_bytes` also takes container jobs that need its NVIDIA card, inside Windows (WSL) without any further setup and on Linux once NVIDIA's container toolkit is installed. Without that setting the card is never used.
- `farmd adv image public --digest HEX` lets every registered worker have that one image; `private` takes it back. All other images still go only to workers of trusted owners.
- The fleet page says for every machine which jobs it runs, and how to pause it.

## [0.67.2] - 2026-12-28

- The operator can hold back updates for single computers: `update-holds.json` in the server's state directory is a JSON list of token ids, for example `["office-pc"]`. A computer on the list is offered no release and keeps its program; it needs no change on that computer and works with every older version. The server reads the file at each request. If the file can't be read as such a list, nobody is offered a release until it is repaired.

## [0.67.1] - 2026-12-28

- The program that starts a container finds the job's submitter in `FARMD_JOB_SUBMITTER`, so a machine's owner can keep a cache of its own for each submitter. The container does not see it.
- **What your computer takes:** a worker whose settings list job kinds (`profiles`) takes those and nothing else, also after an update. Only a worker without any list takes the farm's general container jobs, if Podman is installed: inside the CPU, memory and disk limits its owner set and without network. In 0.66.0 and 0.67.0 a machine with a list took the general jobs as well. The new setting `"farm_containers"` decides it explicitly: `true` adds the general jobs to a list, `false` never takes them. Versions before 0.67.1 don't know the setting and refuse to start with it.
- Submitters take turns (reference server, until the HTCondor backend takes over): between jobs of equal priority the submitter whose last job of that class started longest ago goes first, however long the other's queue is. Each submitter's own jobs keep their order, and background work still comes last.
- A Linux worker that updated itself keeps the previous program until the farm has answered the new one. After three starts without an answer it puts the previous program back and does not take that release again. Until now only the Windows service did this. The step from an older version to 0.67.1 itself is still made by the older program, without this protection.

## [0.67.0] - 2026-12-27

### Added

- `adv fleet summary` prints one line per machine with a verdict (has room, full, blocked or silent) and the reason: CPU use, run queue, time spent waiting for CPU, memory and disk, free memory and disk, and offered, granted and really used CPUs side by side. `--json` gives the same as a document.
- Workers measure every 15 seconds instead of every 60, and add pressure, run queue, processes, throttled time and what the farm's own control groups really used.
- `submitter_limits` in the worker configuration bounds one submitter: job classes, profiles, CPU, memory, time limit and jobs at a time. The worker enforces it itself, and the server names the limit when a job waits or cannot run.
- A pause file whose first line starts with `farm:` shows the rest of that line in the farm. Any other text stays on the machine.
- `farmd queue` lists other submitters' open jobs under `others`, with number, state, class, size and submitter, and without label or profile.

### Fixed

- Over HTTPS a submitter may send a request of up to 32 MiB, so that the first git bundle of a new client fits. The limit was 4 MiB. At most two requests over 4 MiB are read at the same time.
- Over HTTPS a submitter's authenticated requests have their own allowance of 600 per minute and no longer use up the 60 per minute of its address.

### Changed

- Upgrade the server before the workers: a server older than 0.67.0 refuses a worker that sends the new measurements.

## [0.66.0] - 2026-12-27

### Added

- A desktop CPU worker can reserve threads automatically while the local GPU training lock is held. Backfill jobs start at nice 19.

- The fleet page and `adv fleet machines` show a day of CPU use by machine with background work separate, memory, disk and GPU readings where available, and configurable alarm thresholds.

- Workers with Podman can run digest-pinned images using only machine limits. Only workers approved on the server for a trusted owner may receive private images or run their jobs. Downloads resume after interruption and respect pause, free space, the image cache limit and the owner's speed limit.
- The fleet page and the local `--show-report` command show the worker version, update check, release key presence, Podman and WSL status.

### Changed

- Upgrade the server first to accept the new worker fields. Web workers pace polling and downloads to leave room for lease renewals. Authenticated worker requests now have a separate allowance from the 60 unanswered challenges per minute per address.
- Registration installs a worker. The Linux installer checks startup, and the SSH installer stores the release key. The separate PowerShell installer has been removed.

## [0.65.3] - 2026-12-25

### Fixed

- The dashboard identifies the Windows machine worker account and the signed-in viewer when they differ. Server Connection shows the server and the age of its last successful dashboard poll separately from job activity.
- Windows all-users tray autostart also runs at sign-in, console connect (including Fast User Switching), and unlock. Duplicate launches in the same session exit successfully, and uninstall removes the scheduled task.

## [0.65.2] - 2026-12-25

### Fixed

- The Windows all-users service starts a tray in each active session when tray autostart is enabled, including sessions that were already signed in during install or update. Public tray files grant interactive users read access, and the installer and tray show when automatic updates are off.

## [0.65.1] - 2026-12-25

### Fixed

- The Windows reinstall wizard defaults to reusing a detected farm connection. Choose **New connection or worker rename** to show the connection-code box.
- Use a native absolute path in the Windows redirected-install test and make the Linux container and launcher fixtures portable across CI runners.

## [0.65.0] - 2026-12-24

### Added

- The Windows all-users service updates `farmd.exe` in place from the signed `releases.json`. It keeps the replaced binary, puts it back when the new one doesn't start, and does nothing without a pinned release key.
- `farmd submit --category NAME` labels a job with a name of the submitter's choosing (1 to 64 of `a-z A-Z 0-9 . _ -`). It's kept in the job record and its receipt, and never sent to workers. Jobs without one read as `uncategorized`.
- `farmd adv fleet now|load|jobs` for the operator: every worker, the load over the last 24 hours or 7 days, and job statistics by category. `farmd serve` records a load sample every five minutes for eight days, and keeps summaries of jobs that retention removes. Reference server only.
- A fleet dashboard on the portal at `/farm`, with a paged worker list, load charts, and statistics for each category.
- Optional `gpu_tflops` in a worker config, for the fleet's GPU total. farmd never estimates it.
- The dashboard's Settings choose what the farm may use while you're away (Full or Light) and while you're present (Full, Light, or None). `farmd config` has the same keys: `when_away` and `when_present`.
- The dashboard's job list sorts by any column, and filters by text, state, class, profile, category, and GPU use.
- The tray menu shows this machine's running and queued jobs.
- The installer finds a farmd that an app sandbox such as Claude Desktop's put under `%LOCALAPPDATA%\Packages`, and moves it to the normal place, so an upgrade leaves one tray.

### Changed

- **Breaking for observers:** a worker or client token's `health` covers its own worker and that worker's jobs. Submitter and admin tokens are unchanged.
- The Full and Light choices left the tray menu. The pause entries stay, and so do the command-line actions.
- Full has no default CPU cap below the machine's own size. Foreground jobs start at `nice 5` with a CPU weight of 50, below the owner's own work.
- Low-memory background jobs are on by default on every governed worker, at `nice 19`, and may use all CPU cores whatever the foreground limits are. One setting, off by default, holds them to the foreground limits. A pause still stops them.
- The local dashboard no longer shows other machines.

### Upgrade notes

- Update the server before any worker that sets `gpu_tflops`, or any submitter that uses `--category`: an older server refuses the new field.
- Going back to an older server isn't possible while its state holds a job with a category, because the older one refuses that record.

## [0.64.1] - 2026-12-21

### Fixed

- Preserve legacy terminal reports, fence and recover owned attempt cgroups, and keep governed pause and drain independent of the governor's desktop freeze.
- Bound stale pauses and server pause credit. Confirm requeues from Linux desktops and preserve the owner-requeue cause on wall-timeout-only profiles.

## [0.64.0] - 2026-12-21

### Added

- Pause running payloads in their owned cgroups or drain them before pausing. The tray and CLI can confirm requeues for configured classes and profiles. Resource accounting distinguishes owner requeues.

### Fixed

- Preserve resident job memory through a pause and defer lowering the slice memory cap until it fits.

## [0.63.1] - 2026-12-21

### Fixed

- Bound reads of optional GPU usage receipts, omit empty groups from memory-loss reports, and prune crash-left accounting files.

## [0.63.0] - 2026-12-21

### Added

- Reference farms retain typed terminal causes and resource measurements alongside the existing job record. `farmd memory-loss` reports 24-hour and seven-day memory-limit losses by profile and class, with evidence coverage and per-job receipts.

### Fixed

- Keep the last log bytes when a short-lived payload exits while the worker or HTCondor wrapper is waiting for its next log read.

## [0.62.0] - 2026-12-21

### Added

- `farmd adv <command>` carries the operator surface, flat and with no groups to guess at: `serve`, `worker`, `token`, `unit-templates`, `storage`, `governor`, `tray`, `ping`, `identity`, `accept-cache` and `htcondor` (#3353 farmd-cli-slice2). The top level keeps the two first days — the job verbs including `hold`/`release`/`reorder`, beside `install`, `uninstall`, `health`, `dashboard`, `doctor`, `mode`, `config`, `machine-service`, the guides and `adv` — because the verbs that postdate the plan's sketch are daily ones, and a listing that pretends otherwise helps nobody. Bare `farmd adv`, `farmd adv --help` and `farmd help adv` print one listing, rendered from slice 1's one command table on both platforms. Inside `adv` alone the shortest unambiguous prefix works, in `farmd help adv <command>` too: an exact name always wins, an ambiguous prefix lists its candidates and exits 1 rather than guessing, and neither the top level nor a subcommand prefixes at all. It's a typing aid, so scripts spell commands in full. On Windows `adv` runs `ping` and `tray`, the farm's own commands are named as absent beneath them, and their help stays reachable behind the `windows-client-only:` refusal.

### Changed

- Every moved command keeps its old top-level spelling as a hidden alias, and nothing farmd renders or prints changed spelling this cycle. The alias is byte-quiet — stdout never changes, a pipe or a captured stream sees exactly what it saw before, and a note naming the `adv` form goes to stderr only when stderr is a terminal — so rendered units, the portal, which upgrades separately from the binary it's pointed at, installer-written launchers, print-only templates naming an operator-chosen binary, the cache-custody caller and anything capturing both streams all keep working through an upgrade and a downgrade alike. The guides say so where a reader meets it: machine argv such as the HTCondor wrapper's `exec` line and unit examples stays old deliberately, while a command a person types uses `adv`. No agentctl, gate or wrkslots code changed, and nothing reads another process's farmd argv.
- `adv htcondor` teaches `attrs`, `pool-templates` and `pool-check`, the three an operator runs, while `wrapper`, `launcher`, `launch` and `capacity-ad` are protocol other programs start: they stay off the listing, running one under `adv` refuses it by name, and their old argv hasn't moved at all, the wrapper's retry bit included. The command's help still documents the whole surface. Hidden helpers aren't scanned either, since their arguments belong to whoever spawned them.
- `--json` still stands only before the command, which now means before `adv`, and an option in the middle is a usage error rather than something the scan places by guessing. A `farmd/error/v1` document keeps naming the canonical bare command however the caller spelled it, a bare `farmd --json adv` refuses as a document while the commands under it answer the flag as they always did, and an unknown command answers in one line instead of carrying the whole usage inside its error, which mattered most under `--json`. Output, schemas, wire verbs, config fields and exit codes didn't change anywhere.
- `mode`'s `paused`, `pause-1h` and `pause-4h` are aliases in the command table now, so help works after them and the guide documents them beside the durations `pause` already read — `indefinite`, `60m` or `60`, and `240m` or `240`. `FARMD_UPDATE_CHECK_SECS` (the self-update interval, 10800 seconds by default) and `FARMD_WSLCONFIG` are named in the help of the commands that read them and in the guide, `FARMD_SCOPED_GPU_DUTY=1` and `FARMD_GOVERNED_CONDOR_PROOF=disposable` keep their operator documentation, and every other `FARMD_*` name is an internal seam that setting by hand doesn't support. Nothing about state, credentials, classification or profiles changed; the paved paths and the guard audit are still a later slice, and no alias retires before a clean caller grep that includes units and installers on other machines.

## [0.61.0] - 2026-12-21

### Added

- The global `--json` stands before the command, and a usage or runtime failure under it prints one `{"schema":"farmd/error/v1","command":<name or null>,"error":<message>}` document on stdout with the message still on stderr, so a caller doesn't parse prose on the unhappy path (#3352 farmd-cli-slice1). Exit codes don't move — an error is 1, `health` keeps 0/2/3 with a usage error still 1 and now carrying the error document instead of no JSON, and the HTCondor wrapper's retry bit stays outside this. A command that already printed JSON prints the same document byte for byte; `--version` answers `farmd/version/v1`, while `identity`, `token list`/`revoke`/`bind-worker-view`, `doctor` and `storage audit` answer one versioned document each, including where farmd prints and then fails, since an unhealthy `doctor` and a `wait` over a job that didn't succeed each print their document and nothing after it. Documents, daemons and long-running surfaces, `unit-templates`, `htcondor`, `install gui` and `token mint` haven't got a JSON form and refuse the flag before any effect, with the refusal as the error document — a refused mint mints nothing, because a secret shown once doesn't acquire a second machine-readable copy of itself, while `mint-pairing` keeps the JSON it already had.

### Changed

- Breaking: `--help` and `-h` work in command position only. `farmd --help`, `farmd <command> --help` immediately after the command or a known subcommand, and `farmd help <command>` still print documentation, but the flag anywhere else now belongs to the parser that's already running, so `--label --help` is a job labelled `--help` and a `--help` late in the line refuses as an unknown option rather than printing help over the rest of the command. Anyone who learned to append `--help` to a long line gets an error naming the option instead; the installer's probe and the existing `submit --help` callers already used the command position and didn't change.
- One command table drives both platforms' usage rows, the Windows client-only refusals, the subcommand lists in usage errors, and which commands have help, with a test that renders and judges both usages on Linux. The help groups commands by audience — submitting work, running a machine, operating a farm, learning more — without renaming or moving any of them, and the stale counts are gone: `htcondor` lists its seven subcommands where the usage named four, and a `token` usage error names five verbs instead of three. The hidden helpers stay hidden with their arguments untouched.
- Maturity reads the same on every surface a new user meets first. Both platforms' usage now says what the quickstart and user guide already said, and the registration portal, which claimed nothing at all while walking a stranger through enrolling a machine, carries the same experimental trusted-machine prototype line. Nothing about state, the wire, credentials, classification or profiles changed, and there's no `adv`, prefix matching or alias here; tiering is a later slice.

## [0.60.11] - 2026-12-21

### Fixed

- Bound renewal retries to the last confirmed lease window and report a redacted authentication reply shape on malformed responses. A fenced GPU attempt leaves scoped duty available after verified thaw and cleanup. An actual cgroup failure still disables it.

## [0.60.10] - 2026-12-21

### Fixed

- The Windows all-users service counts input, fullscreen and GPU signals only from active console and Remote Desktop sessions. A switched-away tray can no longer keep the farm in Light. Missing idle evidence keeps the mode conservative.
- Require explicit opt-in for WSL VM priority changes so installing the all-users presence service does not change host priority.

## [0.60.9] - 2026-12-21

### Fixed

- The signal fixture TERMs the wrapper child the test spawned and recorded, with the runtime shim only blocking the probe, so no test signals its parent and no allowlist exemption papers over it.


## [0.60.8] - 2026-12-21

### Fixed

- The readiness gate takes one `LaunchArrival` — scratch, spawn risk, client and declarations — instead of eight loose parameters, which clippy refused after the state recheck added the eighth. Nothing about the gate's answer changes.


## [0.60.7] - 2026-12-20

### Fixed

- The duplicate-refusal guard has a deterministic fixture beside the blocked-probe race. A declared scratch with a torn transfer answers duplicate and keeps its live result, while the undeclared control beside it writes its refusal, so the case can't pass by writing nothing anywhere.


## [0.60.6] - 2026-12-20

### Fixed

- Every launcher refusal ahead of declaration rechecks the scratch under the state lock, not only the ones beside a manifest probe. Config, transfer, start, custody, bundle, vacated, veto, bounds and quota refusals all answer duplicate when another arrival declared the scratch meanwhile, while the governor refusals after this arrival's own declaration still write their own attempt. The readiness helper also declares the state parameter its callers were already passing, so the code compiles.


## [0.60.5] - 2026-12-20

### Fixed

- A slow manifest probe can't write into a scratch another arrival declared meanwhile. Every giveback and the refusals beside it recheck the declaration under the state lock and keep that lock across the write, so the raced arrival answers duplicate and the live attempt's result stands.


## [0.60.4] - 2026-12-20

### Fixed

- The pool refusal table counts thirteen cases. Readiness and manifest each added a veto-path case to the same eleven-case array, and the union kept the old cast, so the test code didn't compile.


## [0.60.3] - 2026-12-20

### Fixed

- The queue-control fixture expects the attempt history the coordinator actually keeps: only the newest giveback stays, since the shared validator allows one, while the giveback count beside it reads two.

## [0.60.2] - 2026-12-20

### Fixed

- A reorder's survival across a giveback now has a fixture that can fail. The fake schedd parses `priority=` from the submit file it was handed and reports it back, so a resubmission that drops the recorded value reads at the class default instead of hiding behind the record; one continuous case reorders a pinned job, gives it back, holds and reorders the new epoch, releases it without freeing the node, and gives it back again.


## [0.60.1] - 2026-12-20

### Fixed

- The signal fence gets its fixture. The shipped tool doesn't change; the test now proves the shape it names.

## [0.60.0] - 2026-12-20

### Added

- The envelope carries the whole expected manifest claim, and both
  execute-side processes re-derive it (#3146
  validate-spool-typed-request-design), dark. Mode, leased,
  fingerprint, and image digest travel in one typed field, kept in
  the coordinator record beside the giveback holds and copied into
  every spool, because a giveback rewrites the spool from that
  record and a pin living only there would return unpinned. The
  launcher judges the claim after the bundle hash and before the
  admission wait, so background work isn't reclaimed for a job the
  box can't prove, and the wrapper -- the authority, since the
  config and image store had the whole wait to change in -- derives
  it again from its own single config load just before the executor
  plan. A mismatch whole, a deleted image or profile, and a config
  that won't load are a typed `manifest_claim_mismatch` giveback
  with nothing spawned, while a veto beside a claim the box still
  proves, a broken or background pin, custody in doubt, and an
  eviction all keep their ordinary refusals. Both launcher
  readiness gates ask the same question first, so a pinned claim
  the box can't prove gives back typed instead of spending the
  start a cold digest would have cost, while an unpinned job
  resolves nothing and keeps the readiness refusal word for word. No submit path pins a
  claim, static fit doesn't judge one, and no requirement renders
  one, so the coordinator's record fence keeps a standing pool
  from accounting a giveback nobody pinned; the matching
  requirement and the disposable proof beside both startds, reuse
  and leftovers included, still stand between this and any live
  pin. An ordinary envelope and record serialize nothing new, so
  an older wrapper's refusal of the field can only meet a
  hand-written disposable pin.

## [0.59.2] - 2026-12-20

### Fixed

- Held reclaim gets its fixture. The shipped tool doesn't change; the test now proves the shape it names.

## [0.59.1] - 2026-12-20

### Fixed

- Custody comes from launcher state. A retained record, uncleared spawn risk, or a populated job cgroup turns either attempt-free shape back into an ordinary refusal on every exit, and the fences can fail where they should.

## [0.59.0] - 2026-12-20

### Added

- Typed givebacks on the HTCondor backend, dark (#3146
  validate-spool-typed-request-design). The wrapper result carries
  a closed `giveback` kind, today only `manifest_claim_mismatch`
  beside the claim the box did re-derive, instead of a reason
  prefix anyone could reword into spending attempts again. The
  wrapper exits 0 for one, since exit 75 would let `max_retries`
  rematch the job inside the cluster before the coordinator saw
  it, and the coordinator records a `given_back` attempt that
  counts against neither `max_attempts` nor the epoch allowance.
  The resubmission holds only the refusing node, in Requirements,
  until that node republishes its manifest fact or a backoff
  passes -- five minutes, doubling to the fifteen-minute staleness
  cap -- so a stale ad can't be rematched hot and doesn't cost the
  job the rest of the pool. Sixteen givebacks end a job as
  `givebacks-exhausted`. An ordinary `could_not_run` still spends
  its attempt exactly as before, the background reclaim keeps its
  proved path, and nothing emits a giveback yet, because the
  envelope carries no expected claim. The coordinator upgrades
  first, as with the timings field: an older coordinator refuses a
  result carrying the field, and a record carrying holds or a
  `given_back` attempt won't load on one either.

## [0.58.3] - 2026-12-20

### Fixed

- A truncated manifest bound doesn't spend the turn. The profile the total cut short heads the next pass, so a wedged neighbour can't starve it pass after pass.

## [0.58.2] - 2026-12-20

### Fixed

- The manifest fact writer gets a name, since clippy rightly called its type overly complex. Nothing behaves differently.

## [0.58.1] - 2026-12-20

### Fixed

- Manifest claims describe the advertised profile. The pass rotates its starting profile and meets HTCondor's scheduler refusals on every reload, every successful capacity-cron run carries the current static identity beside the claims, and a claim joins only where the profile tokens, labels, tier, and governed identity still equal the installed static ad. A config that won't load prints nothing, so the old terms stale out, and the veto can't be the fact's own path.

## [0.58.0] - 2026-12-20

### Added

- The HTCondor launcher advertises manifest claims (#3146
  validate-spool-typed-request-design). A dedicated slow thread
  publishes `capacity/manifests.json` through the hermetic producer
  alone — one claim or its reason per profile, bound to the exact
  config bytes it judged, twenty seconds per profile and two minutes
  a pass — and it clears the old fact only after the launcher proves
  ownership, so a restart can't resurrect stale eligibility and a
  second launcher can't erase a live node's. The capacity cron always
  emits `FarmManifests` with its observation time and config digest,
  empty where the fact is missing, torn, stale, future-dated,
  mismatched, or misshapen, and ordinary capacity never vetoes on it.
  The ad parser fills `ProfileAd.manifest` from the foreground
  partitionable ad alone, judging the set whole; background and
  dynamic ads carrying the same cron string contribute nothing.
  Nothing matches on a claim: there's no `START` term, no submit
  requirement, and no lease, and a real cron beside both startds
  still owes the disposable proof. A mixed pool degrades to no
  claims in either direction, since an old cron publishes none of
  the terms and an old parser never asks for them; `queue` JSON gains
  the claim on a profile that has one, so a strict reader of that
  output should upgrade with the coordinator. A veto file may no
  longer be named `manifests.json`.

## [0.57.1] - 2026-12-21

### Fixed

- Keep fractional GPU duty active for governed host jobs. A job's private duty cgroup stays inside its governed payload, separate from the governor's desktop freeze and thaw.

## [0.57.0] - 2026-12-21

### Changed

- Put HTCondor background placement in its own lowest job-priority band. Queue reordering stays within the job's placement, and foreground capacity reclaim still belongs to the worker launcher.
- Apply configured desktop mode limits to the governor's shared job cgroup and to background matching. Background fills remain under the mode's CPU and memory envelope alongside foreground jobs.

## [0.56.2] - 2026-12-21

### Fixed

- Resume a job log append when a worker lost the acknowledgement for bytes the server already committed. Verify the overlapping bytes, append only new output, and preserve the truncation marker and lease fence.

## [0.56.1] - 2026-12-20

### Fixed

- Show Full now with the machine's Full CPU/RAM caps, configured away timeout, and active check in the tray and dashboard. List the temporary override in general and tray command help.

## [0.56.0] - 2026-12-20

### Added

- Temporarily use Full during the current desktop presence session from the tray, dashboard, or `farmd mode full --now`. The override clears when the configured away timeout elapses and preserves the persistent away choice.

### Fixed

- Use the observed desktop presence in the tray menu when it opens. Opening the menu no longer forces a different status.

## [0.55.1] - 2026-12-20

### Fixed

- Begin renewing job leases as soon as attempts start and retry transient renewal failures before the normal interval. Verify setup renewal by observing the server extend a lease while checkout is deliberately blocked.

## [0.55.0] - 2026-12-20

### Added

- The elevated Windows machine service applies Below normal priority to the WSL VM process in Light and Normal priority in Full. The service rechecks after VM restarts, records the result in the mode transition log, and exposes the live readback in Settings and the CLI.

## [0.54.7] - 2026-12-20

### Fixed

- Allow a paired client to read its dashboard's worker-scoped running jobs with `farmd queue`. Queue modifications still require a submitter or administrator.
- Announce actual allocated and offered resources on accessible meters, including when allocations exceed the current offer.

## [0.54.6] - 2026-12-20

### Fixed

- Use the same worker-aware connection summary in the installer GUI and CLI, including work reported by fresh workers.
- Give fleet allocation meters accessible names and accept a credentialed client config in `farmd queue`.

## [0.54.5] - 2026-12-20

### Fixed

- Support cgroup-only GPU duty cycle on delegated Linux host workers with `FARMD_SCOPED_GPU_DUTY=1`. Freeze and thaw only worker-owned job cgroups below `farm.slice`. Pause errors and failed or timed-out jobs disable the limiter, persist the reason, and withdraw the advertised fractional compute cap.

## [0.54.4] - 2026-12-20

### Fixed

- Load dashboard mode hints from the machine policy, give the local CPU meter an accessible name, and show the basis of the development reserve using live WSL totals when available.
- Prefer the bound worker roster for connection summaries and show the fleet's reported running count when the connection has no worker view.

## [0.54.3] - 2026-12-20

### Fixed

- Show farm CPU and memory allocations independently from the current offer, and use the machine's running jobs in the install completion summary.

## [0.54.2] - 2026-12-20

### Fixed

- Use the dashboard's local job roster for the tray count and icon, open the dashboard with the installed connection by default, and explain connection reuse during upgrades.

## [0.54.1] - 2026-12-20

### Fixed

- Allow administrators to bind a dashboard client to its worker and show every job running there, with matching summary counts and CPU allocations.
- Report exact worker mode offers, read live WSL memory from `MemTotal`, record initial and changed presence modes, and ignore generic Windows busy-state verdicts as full-screen activity.
- Record manual upgrades, label same-version installs as repairs, and load the installed client config for tray menu inspection.

## [0.54.0] - 2026-12-20

### Added

- Hold, release, and reprioritize queued jobs from the CLI or API on the reference scheduler and HTCondor. Job IDs and attempt history survive queue changes.

## [0.53.0] - 2026-12-20

### Added

- **HTCondor Coordinator HTTPS Gateway (`farmd serve --backend-config FILE`, `#425` Step 3)**:
  - Enabled `farmd serve` to front an `HtCondorScheduler` over the existing pinned-key `/farm-api/v1/{challenge,redeem,wire,releases}` HTTPS API (`ping`, `health`, `queue`, `status`, `cancel`, `queue-health`, `graph-status`, `submit-graph`, `worker-jobs`) so existing Windows and Linux trays and dashboards connect to an HTCondor pool with zero client changes.
- **HTCondor Dual Revocation (`#425` Section 5.3)**:
  - Added `--htcondor-revoke-file FILE --htcondor-domain DOMAIN [--condor-reconfig PATH]` to `farmd token revoke`, atomically revoking both the `farmd` API token + pending pairings and writing `<id>@<domain>` + `<id>-bg@<domain>` into the HTCondor `DENY_ADVERTISE_STARTD` / `DENY_ADVERTISE_MASTER` / `DENY_CLIENT` / `DENY_READ` drop-in (and invoking `condor_reconfig` when provided).

## [0.52.4] - 2026-12-20

### Security

- Closed **MED-1** (domain-separated `/challenge` + `verify_strict`) and **MED-2** (hardened `self_update.rs` swap lifecycle) from `#426 farmd-security-medium-low`:
  - **MED-1**: Signed `domain_signature` over `farmd/https-challenge/v1\n<challenge>` in `server.rs` `/challenge` (preserving legacy `signature` during transition) and upgraded `https_wire::verify_server_challenge` to `VerifyingKey::verify_strict`, verifying `domain_signature` whenever present.
  - **MED-2**: Serialized concurrent self-updaters with `.farmd-update.lock`, staged with `create_new(true)` + unique suffix, probed staged binaries with a 15 s per-command timeout BEFORE replacing `target_exe`, swapped via single atomic `rename` on Unix, validated `manifest.schema`, rejected control characters in signed fields, implemented SemVer 2.0 pre-release comparison, and added optional signed `expires_ms` (`farmd/release/v2`) to prevent freeze attacks.

## [0.52.3] - 2026-12-20

### Security

- Closed five additional items from `#426 farmd-security-medium-low`:
  - **MED-3**: Validated `ssh_tunnel` fields in `install::validate_client` (rejecting leading `-`, whitespace, and control chars), passed `--` before `tunnel.target` in `spawn_ssh_tunnel`, removed silent `StrictHostKeyChecking=accept-new` TOFU fallback in favor of strict host-key checking, enforced `-SshFingerprint` verification in `portal/install-worker.ps1`, and failed closed in `portal/install-worker.sh` when host-key pinning fails.
  - **MED-7**: Validated Windows launcher paths via `install::batch_path()` and generated Startup stubs via `install::tray_stub()` in `toggle_autostart()`; validated `$Distro`, `$LinuxUser`, `$SshHost`, and `$SshUser` against strict allowlist regexes in `portal/install-worker.ps1`.
  - **MED-8 (portal allowlist)**: Required full `local@domain` email entries in `portal/auth.py` `Allowlist.from_file()` (refusing bare usernames unless explicit `allowed_domains` are provided).
  - **LOW-4**: Switched `worker.json` and `known_hosts` writes in `cli.rs` to atomic mode-`0600` / owner-only writes.
  - **LOW-5**: Shortened dashboard one-time handoff code TTL from 60 s to 15 s.

## [0.52.2] - 2026-12-20

### Security

- Closed six security review items from `#426 farmd-security-medium-low`:
  - **MED-4**: Rejected control characters and internal whitespace in `read_token_file()`, HTTPS `Authorization: Bearer` headers (`https_wire.rs`), and `write_private_token_file()`; validated `entry.platform` against `safe_id` in `fetch_release_binary()`.
  - **MED-5**: Hardened `--http-listen unix:<path>` in `server.rs` with `claim_http_unix_path` (own non-symlink parent with no world bits `mode & 0o007 == 0`, refuses regular files, symlinks, and live sockets, holds an exclusive `O_NOFOLLOW` lock file).
  - **MED-6**: Delegated Linux `write_private_token_file()` to `atomic_write()` (`create_new(true)`, unique temp name, `0o600`, `sync_all`) and failed closed on parent `chmod 0700` errors; opened `read_token_file()` with `O_NOFOLLOW` and verified `fstat` (`is_file`, `uid == geteuid()`, `mode & 0o077 == 0`) on the open file descriptor.
  - **LOW-1**: Replaced `ct_eq` `u8` length-diff truncation in `server.rs` with non-truncating constant-time comparison.
  - **LOW-2**: Rejected malformed/duplicate `Content-Length`, duplicate `Authorization`, and `Transfer-Encoding` headers with HTTP `400` in `server.rs`, and returned `400` (not `401`) on duplicate `Authorization` on `dashboard.rs` `/api/handoff`.
  - **LOW-3**: Returned a uniform `pairing-invalid` error on `/redeem` for unknown, used, and expired pairing tokens, and checked role conflicts at `mint_pairing` time.

## [0.52.1] - 2026-12-20

### Fixed

- Reconciled active DAG node jobs inside `HtCondorScheduler::graph_status` (`farmd status --graph`) by fetching `condor_q` ads for non-terminal graph nodes (adopting DAGMan-submitted clusters via `FarmdJobId`) before resolving node states (`#425 htcondor-primary-backend`, `#424 farmd-dagman-dependencies`). Proven end-to-end on a live local loopback HTCondor 26.1.0 + rootless Podman pool (3-stage happy DAG `p1+p2 -> consumer -> eval` all succeeded; failed-parent DAG reached `bad_parent=failed, blocked_child=blocked`; `status --queue-health` graded `ALERT` with `only-blocked-jobs`).

## [0.52.0] - 2026-12-20

### Added

- **Windows multi-user install (`--scope machine` / "Install for all users on this PC")**:
  - Added the `farmd machine-service` subcommand and Windows SCM integration (`farmd-client` running as `LocalSystem`), storing the farm credential (`%ProgramData%\farmd\credentials\client.token`) and `service.json` with an explicit admin/SYSTEM-only DACL (`D:P(A;;FA;;;SY)(A;;FA;;;BA)`).
  - Added an authenticated loopback bridge (`service-endpoint.json`, random 256-bit per-boot bearer token) so every signed-in Windows user's tray and dashboard can view live farm health, toggle Full/Light/Pause, and report per-session presence (input idle, WTS console session, full-screen foreground app, non-farm GPU 3D usage) without ever having read access to the farm token.
  - Added `PresenceAggregator` to combine presence signals across all active interactive sessions on the PC and write one authoritative machine-wide `presence.json`.
  - Added plain-language `"Install for this user only"` vs `"Install for all users on this PC"` scope selection to the installer wizard (with automatic UAC elevation relaunch via `/api/relaunch-elevated`), automatic in-place migration from an existing per-user `%LOCALAPPDATA%\farmd` install (preserving valid credentials and cleaning up duplicate per-user entries), `HKLM` vs `HKCU` Apps & Features uninstall entries, and `--scope user|machine` support in `install apply`, `install status`, `install gui`, and `uninstall`.

## [0.51.0] - 2026-12-20

### Added

- **Secondary Windows presence signals (controller gaming & full-screen apps)**:
  - Added full-screen foreground app / Direct3D game detection via `SHQueryUserNotificationState` (`fullscreen_app_active: true`, `"Farm now: Light (full-screen app or game active)"`).
  - Added non-farm desktop GPU 3D-engine utilization sampling via Windows PDH (`\GPU Engine(*engtype_3D)\Utilization Percentage`, excluding `farmd.exe` and WSL `vmmem*` processes; >= 15% reports `non_farm_gpu_3d_percent` and `"Farm now: Light (desktop GPU in use, N% 3D)"`), so gaming with a controller counts as present without keyboard/mouse motion.

## [0.50.2] - 2026-12-20

### Fixed

- Made Windows presence detection machine-wide across fast user switching (`ProcessIdToSessionId` + `WTSGetActiveConsoleSessionId`): when another interactive account currently owns the physical console, `farmd` treats the machine as present/active (`other_user_at_console: true`, `"Farm now: Light (another user is active at this PC)"`) instead of ramping the farm to Full while this session is disconnected.

## [0.50.1] - 2026-12-20

### Fixed

- Fixed four live HTCondor 26.1.0 pool/DAGMan compatibility bugs discovered in local container pool validation (`#425 htcondor-primary-backend`, `#424 farmd-dagman-dependencies`):
  - Removed `DENY_DAEMON`/`DENY_WRITE` from `pool.rs` templates (which inherit into `ADVERTISE_STARTD`/`ADVERTISE_MASTER` in HTCondor 26 and blocked execute nodes from advertising; `ALLOW_WRITE` and unset `ALLOW_DAEMON` already default-deny execute nodes while keeping `SEC_DEFAULT_CRYPTO_METHODS = AES` and explicit `DENY_ADMINISTRATOR`/`CONFIG`/`OWNER`/`READ`/`NEGOTIATOR`).
  - Scoped `COLLECTOR_REQUIREMENTS` undefined-identity exemption to `^(farmd-pool@.*|<server>.<domain>(@.*)?)$` so the collector's own `farmd-pool@<host>` ad succeeds while spoofed startd ads remain rejected.
  - Enabled containerized `condor_dagman` in `pool.rs` templates (emits `bin/condor_submit_dag`, mounts server `condor_config` read-only at `/etc/condor/condor_config`, adds `condor@parent condor@family` to `ALLOW_CLIENT`, and sets `DAGMAN_USE_STRICT = 0`).
  - Updated `htcondor.rs` remote-schedd DAG submission (`schedd.is_some()`) to run `condor_submit_dag -f -no_submit`, strip submitter-local `CONDOR_CONFIG`/`HOME`/`_CONDOR_SCHEDD_*` overrides from `.condor.sub`, and submit via `condor_submit -name <schedd>`.

## [0.50.0] - 2026-12-20

### Added

- **Fast presence detection & transition logging**: Tray now polls OS idle input every 1.5 s (switching `presence.json` to Light within 2 s of keyboard/mouse activity), raises the default away-return timeout to 10 minutes (configurable via `away_after_mins`), and logs every effective mode transition to `mode-transitions.jsonl`.
- **Two-layer dashboard Settings (`⚙ Settings`) & `/api/settings` API**:
  - **Host layer (Windows → WSL VM)**: displays `.wslconfig` `processors` and `memory` alongside live WSL totals and saves edits for the next WSL restart without ever restarting WSL automatically.
  - **Farm layer (live inside WSL — `farm.slice` & GPU)**: editable per-mode limits (`Full`: 12 CPUs / 48 GB RAM / 14 GB GPU @ 100%; `Light`: 6 CPUs / 24 GB RAM / 4 GB GPU @ 0% frozen; `Paused`: 0 / frozen) with explicit dev-agent reserve calculation, live `systemctl --user set-property farm.slice CPUQuota=... MemoryMax=...` (with direct cgroup v2 fallback), and configurable `away_after_mins` and `downshift_grace_secs` (default 60 s).
- **GPU memory fraction, compute duty cycling & down-shift grace requeue**: Worker injects framework GPU memory-fraction environment variables (`FARMD_GPU_MEMORY_LIMIT_GB`, `FARMD_GPU_MEMORY_FRACTION`, `FARMD_PYTORCH_MEMORY_FRACTION`, `XLA_PYTHON_CLIENT_MEM_FRACTION`, `TF_FORCE_GPU_ALLOW_GROWTH`), refuses new GPU jobs when `gpu_compute_percent == 0`, freezes active job cgroups immediately on down-shift (`cgroup.freeze`, `SIGSTOP`/`SIGCONT` fallback), duty-cycles GPU compute when `0 < gpu_compute_percent < 100`, kills & requeues (`evicted`) over-limit jobs only after the grace window, and thaws immediately with nothing lost on up-shift.
- **CLI parity**: added `farmd mode full|light|pause [1h|4h|forever]|resume` and `farmd config get [KEY]` / `farmd config set KEY VALUE` covering every presence, per-mode CPU/RAM/GPU, and `.wslconfig` setting.

## [0.49.7] - 2026-12-20

### Changed

- Improved tray and dashboard UX based on live operator feedback:
  - Unified the tray menu, tooltip, icon color, and dashboard hero around ONE effective state (`"Farm now: Light (you're active, input N s ago)"` vs `"Farm now: Full (you're away N min)"` / `"Farm now: Paused ..."`), and renamed the mode ceiling controls to `"When you're away: Full (100%)"` and `"When you're away: Light (max N CPUs / N GiB GPU)"` alongside `"Pause farm ..."` items so active presence and the away ceiling never contradict each other.
  - Added a consistent icon color legend (`Green=running Full · Yellow=Light · Grey=idle/paused · Red=offline`) to both the tray menu and dashboard, with the tray icon and tooltip following the effective state.
  - Removed the redundant `"Refresh farm status"` tray menu item (both tray and dashboard auto-refresh every 5 s, now stated explicitly in the dashboard header).
  - Fixed dashboard CPU/RAM accounting so CPUs/RAM reserved for an active desktop user are no longer misreported as `"in use"` by farm jobs; clearly separated **job CPUs/RAM allocated** (sum reserved by running job containers) from **offered** and **configured** capacity, with a per-machine card and decimal CPU formatting.
  - Enabled seamless browser reload on the local dashboard via an `HttpOnly; SameSite=Strict` cookie (`farmd_session`) issued on `/api/handoff` and `/api/session` (preserving `Host`, `Origin`, and `Sec-Fetch-Site` anti-CSRF guards), with a plain expired-session prompt pointing back to the tray icon.
  - Labeled fleet worker counts explicitly as `"Farm: N of M workers online (from <host>)"` with a direct link to the farm portal.

## [0.49.6] - 2026-12-20

### Security

- Closed the remaining pre-body authentication gap in `POST /farm-api/v1/wire` (HIGH-1): `server.rs` now authenticates the `Authorization: Bearer` header, checks per-IP rate limits, and enforces per-route body caps (16 KiB on `/challenge` and `/redeem`, 0 on `GET /releases*`, 4 MiB on authenticated `/wire`) *before* reading or JSON-parsing any request body bytes. `https_wire.rs` sends the bearer token in the `Authorization: Bearer` header on `POST /farm-api/v1/wire` and rejects whitespace/control characters in bearer tokens.

## [0.49.5] - 2026-12-20

### Security

- Hardened HTCondor pool templates and documented the HTCondor WAN security gate (HIGH-8):
  - Pinned `SEC_DEFAULT_CRYPTO_METHODS = AES` in `pool.rs` generated templates.
  - Added explicit `DENY_ADMINISTRATOR = *`, `DENY_CONFIG = *`, `DENY_OWNER = *`, and per-execute-node `DENY_DAEMON`, `DENY_WRITE`, `DENY_NEGOTIATOR` alongside `DENY_READ`.
  - Tightened `COLLECTOR_REQUIREMENTS` so `TARGET.AuthenticatedIdentity is undefined` is scoped strictly to the central manager's own self-ad name rather than matching arbitrary execute-node ads.
  - Updated `ai_docs/plans/2026-12-20-htcondor-primary-migration.md` to drop `READ` from execute-node IDTOKEN scope and add the complete Section 5 Security Architecture & Internet Go-Live Gate.

## [0.49.4] - 2026-12-20

### Security

- Eliminated installer command/unit injection (HIGH-5): Windows self-uninstall now validates all paths against `cmd.exe` metacharacters and passes them exclusively via environment variables into a fixed `/d /v:off /s /c` command; Linux `install --worker` rejects control characters and quotes every `ExecStart` argument via `systemd_word`; `portal/install-worker.sh` strictly validates `--ssh-host`, `--ssh-user`, and path options.
- Eliminated Windows binary planting and plaintext token ACL race (HIGH-6): all Windows system tool invocations (`cmd.exe`, `reg.exe`, `icacls.exe`, `ssh.exe`, `ssh-keygen.exe`) now resolve explicitly under `%SystemRoot%\System32` (never searching `Downloads\`/CWD); Windows token writes now create a sibling temp file with a protected owner-only DACL at creation time via `CreateFileW` + `SECURITY_ATTRIBUTES` (`D:P(A;;FA;;;<USER_SID>)`) and atomically replace via `MoveFileExW`.
- Eliminated local handoff secret argv leak and installer `/api/plan` abuse (HIGH-7): Linux `open_url` writes a short-lived mode-0600 HTML redirect file in a mode-0700 directory instead of passing `#code=`/`#token=` to `xdg-open` argv; `POST /api/plan` refuses HTTP `connection_code_file` (CLI `--code-file` only) and refuses to execute `<prefix>/bin/farmd --version` on arbitrary user-supplied prefixes.

## [0.49.3] - 2026-12-20

### Security

- Separated offline Ed25519 release-signing keys from the live server's transport `identity.key` (HIGH-2):
  - Added `farmd release keygen --out FILE` and `farmd release sign --key FILE --dir DIR --version X.Y.Z` to generate mode-0600 offline release keys and pre-sign `releases.json`.
  - Removed dynamic on-the-fly release signing from `farmd serve`: `scan_releases` now refuses unsigned entries and never touches `identity.key` for release signing.
  - Added `release_keys` pinning across `client.json`, `worker.json`, `farmd1_` connection codes, and `portal/server.py --release-key`; self-update verifies releases with strict Ed25519 verification against pinned `release_keys` and fails closed when empty.

## [0.49.2] - 2026-12-20

### Security

- Hardened `/farm-api/v1/*` against unauthenticated DoS and RAM/lock exhaustion (HIGH-1, HIGH-3):
  - Isolated HTTP API connection slots from the raw wire `preauth` semaphore, enforced an overall wall-clock read deadline on HTTP connections, and replaced global rate windows with bounded per-IP rate limits (`CF-Connecting-IP` / `X-Forwarded-For` / peer IP).
  - Authenticated `POST /farm-api/v1/wire` and checked verb roles and `blob_cap` *before* decoding `blob_b64` or acquiring `txn_lock`, returning HTTP `401`/`403`/`413` on auth/role/size refusals.
  - Cached release manifests by directory stat fingerprint, served `releases` / `get-release` outside `txn_lock`, gated HTTP release downloads behind the `bulk` pool, and streamed release files in 64 KiB chunks instead of buffering 64 MiB binaries in RAM.
- Closed pairing revocation and single-use durability gaps (HIGH-4): `token revoke` now purges all pending `pairings/` for the revoked ID and `fsync`s `pairings/`; `redeem_pairing` fails closed if unlinking fails and `fsync`s `pairings/` before minting; `gc_state` cleans expired pairing records.

## [0.49.1] - 2026-12-20

### Security

- Fixed `portal/server.py` `do_POST` authentication ordering so `_require_auth()` executes before any route dispatch (including `/api/connection-code`), and bound registered machine IDs durably to their owning account under `portal-owners/machines/` so one allowlisted user cannot hijack or rotate another user's worker or client credentials (CRIT-1).

## [0.49.0] - 2026-12-20

### Added

- Inter-job data-flow dependency graphs lowered to HTCondor DAGMan (`#424 farmd-inter-job-dependencies`, `#425 farmd-htcondor-primary`):
  - Added `dag` module (`farmd/graph/v1` manifest with `after` and `input_refs`, cycle/unknown-parent/unknown-output refusal at submit, deterministic topological ordering, HTCondor `.dag` lowering with `JOB ... DIR ...`, `RETRY`, and `PARENT ... CHILD`, and transitive `waiting`/`blocked (parent failed)` state resolution).
  - Implemented `Scheduler::submit_graph` and `Scheduler::graph_status` on `HtCondorScheduler` (submitting via `condor_submit_dag`, persisting durable graph records under `state_dir/graphs/`, and surfacing `waiting`/`blocked` states in `status`, `queue`, `--queue-health`, and the dashboard).
  - Added `farmd submit --graph MANIFEST.json` and `farmd status --graph GRAPH_ID` CLI flags.

## [0.48.0] - 2026-12-20

### Added

- Queue-starvation health check (`farmd status --queue-health`, `farmd/queue-health/v1`) across both HTCondor and reference backends (`#423 farmd-queue-starvation-health`):
  - Reports `grade` (`OK | WARN | ALERT`), `queued_runnable`, `queued_waiting`, `queued_blocked`, `running_jobs`, `queued_slot_hours`, `runway_hours`, `online_workers`, `claimable_workers`, `idle_slots`, `online_capacity_cpus`, `free_capacity_cpus`, `recommended_submit_slot_hours`, and a plain-language `action` sentence.
  - Excludes dependency-graph `waiting` and `blocked` jobs from runnable slot-hours so a farm holding only blocked work still raises `ALERT`.

## [0.47.0] - 2026-12-20

### Added

- Wired desktop presence and GPU budget scaling into the HTCondor backend (`#425 farmd-htcondor-primary`):
  - `farmd htcondor capacity-ad` reads `presence_files` and `gpu_memory_bytes` via the shared `worker::resolve_presence_budget` rule, scaling `FarmEnvelopeCpus`, `FarmEnvelopeMemoryMiB`, and `FarmFreeGpuMemoryBytes` (100% desktop idle, 50% active or Light, 0% + `FarmVetoed = True` when Paused) and emitting `FarmBudgetPercent`, `FarmBudgetReason`, `FarmGpuMemoryBytes`, and `FarmFreeGpuMemoryBytes` ClassAd attributes for HTCondor `START` enforcement.
  - `HtCondorScheduler::workers()` queries and parses those ClassAd attributes into `Advertisement` and `farmd/health/v1` `WorkerItem` so the tray and dashboard display identical CPU, GPU, and presence-reason rows on HTCondor pools.

## [0.46.0] - 2026-12-20

### Added

- Presence-driven desktop CPU and GPU worker budget (#3105 farmd-tray-dashboard):
  - Windows and Linux trays now publish `presence.json` (`farmd/presence/v1`) atomically beside `control.json` on every poll tick and mode/pause update (from both tray menu and dashboard controls).
  - `WorkerConfig` accepts optional `presence_files`, `gpu_memory_bytes`, `active_budget_percent` (default 50), and `idle_budget_percent` (default 100); the worker picks the freshest valid presence snapshot and dynamically scales its advertised and admitted CPU, memory, and GPU capacity (100% when desktop idle + Full, 50% when desktop active or Light, 0% + vetoed when Paused).
  - Worker advertisements, `farmd/health/v1`, and the dashboard `Workers` card carry GPU VRAM capacity (`X of Y GPU free`) and the closed-vocabulary budget reason (`Desktop idle (100%)`, `Desktop active (50%)`, `Light mode (50%)`, `Paused (0%)`).

## [0.45.1] - 2026-12-20

### Fixed

- Fixed Windows self-uninstall (`farmd.exe uninstall` invoked from the installed binary) by passing the deferred `cmd.exe /d /s /c "..."` cleanup command via `CommandExt::raw_arg` (avoiding MSVCRT `\"` quote escaping that `cmd.exe` rejects) with `current_dir(temp_dir)` so `bin\farmd.exe` and the empty install prefix are deleted cleanly (#3105 farmd-tray-dashboard).

## [0.45.0] - 2026-12-20

### Added

- Automatic signature-verified self-upgrade for Linux pull workers and Windows tray clients (`rs/farmd/src/self_update.rs`) (#3105 farmd-tray-dashboard):
  - `farmd serve --releases-dir DIR` publishes signed platform builds over both the authenticated reference wire (`releases` and `get-release`) and authenticated HTTPS API (`GET /farm-api/v1/releases` and `GET /farm-api/v1/releases/<platform>`, Bearer-token gated with `X-Content-Sha256`), signing each release with the server's pinned Ed25519 identity key.
  - Linux workers and Windows tray clients check for newer builds on connect and every 3 hours (opt out with `"auto_update": false` in `worker.json` or `client.json`), verify size + SHA-256 + Ed25519 signature against the pinned `server_key`, swap binaries atomically while retaining `.prev`, verify `--version` + live `ping` health before committing (rolling back cleanly to `.prev` on probe failure), and restart automatically (`execv` on Linux, relaunch + exit on Windows). Workers strictly defer updates while any job is running.
  - Persists `update-record.json` and displays `"Updated X → Y at <local time>"` on the dashboard.
- Brought the Linux `StatusNotifierItem` desktop tray (`rs/farmd/src/tray_linux.rs`) to feature parity with Windows behind a shared `tray::PlatformHost` trait: native `enabled`, `toggle-type`/`toggle-state` checkmarks, `AboutToShow` + `LayoutUpdated` signals, D-Bus session idle detection (`org.gnome.Mutter.IdleMonitor` / `org.freedesktop.ScreenSaver`), live menu-open presence refresh, and Linux process cleanup during upgrade/uninstall.
- Added first-class headless CLI install/upgrade flags (`farmd install apply --yes --code-file FILE [--client] [--worker] [--prefix DIR] [--config-dir DIR] [--units-dir DIR]`) needing no browser or TTY, documented the one-liner at the top of `farmd help install` and the portal's Linux card, and covered fresh/upgrade/uninstall in `tests/self_update.rs`.
- Added the `client` token role (used by portal connection codes for desktop tray/dashboard clients instead of `worker`), fixed Windows self-uninstall (`cmd /c` syntax without `goto` labels + CI assertion proving `bin\farmd.exe` is deleted), accepted `--no-open` on `farmd dashboard`, displayed live user presence in the dashboard hero, and showed configured CPU caps alongside free CPU in worker rows.

## [0.44.6] - 2026-12-20

### Changed

- Added live desktop user-presence detection via Windows `GetLastInputInfo` (`tray::UserPresence`, e.g. `You are active (last input 2 s ago) — farm uses Light` / `Desktop idle 14 min — farm uses Full`), refreshed immediately whenever the tray menu opens so opening the menu counts as activity, and exposed presence in `farmd tray --dump-menu`, `farmd tray --once`, `farmd status` (no `--job`), and `farmd install status` (no args) (#3105 farmd-tray-dashboard).
- Checked the active Pause duration (`Pause for 1 hour`, `Pause for 4 hours`, or `Pause until resumed`) at the top level of the tray menu with native `MF_CHECKED` checkmarks on Windows, formatted timed pause status with local wall-clock resume time (`Paused — resumes 5:12 PM`), and fixed `h.workers.total` on the installer finished screen.

## [0.44.5] - 2026-12-20

### Fixed

- Cleared `HANDLE_FLAG_INHERIT` on std handles (`win32::disable_std_handle_inheritance`) and detached spawned tray/dashboard/uninstall child processes on Windows (`CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP` + `.stderr(Stdio::null())`), fixing the pipe-inheritance hang where callers capturing `farmd install apply --launch-tray` or `farmd tray --invoke` waited indefinitely for EOF (#3105 farmd-tray-dashboard).
- Forwarded `farmd tray --invoke <action>` on Windows directly to the running tray window (`WM_APP_INVOKE`) so `open-dashboard` and mode/pause/quit actions execute through the live tray instance and reuse its single persistent dashboard server on one stable loopback port.
- Stopped all running `farmd.exe` processes launched from the install prefix (both tray and dashboard processes) during Windows upgrade and uninstall (`win32::terminate_processes_under`), removed `farmd.exe.prev` and `.farmd-backup-*` leftovers, and retried self-deletion plus empty directory cleanup on Windows uninstall.
- Defaulted `farmd install status` with no arguments to inspect the current install, stopped creating `credentials/id_ed25519` merely on opening the HTTPS installer GUI, automatically launched the tray when install succeeds with autostart enabled (simplifying the finished screen copy and removing raw `(enabled)` / `farmd: idle, 1/4 workers fresh` strings), formatted dashboard timestamps in local time with a first-load spinner, hid the empty admin-only Storage card for worker tokens, formatted offline workers and >=1000 millicore free counts cleanly, and added a captured-pipe `--launch-tray` exit test to `windows-smoke.py`.

## [0.44.4] - 2026-12-20

### Changed

- Auto-delete the `--code-file` (or GUI `/api/plan` `connection_code_file`) after a successful pairing-code redeem unless `--keep-code-file` is passed, made `Install farmd` / `Upgrade farmd` the single primary one-click button in the browser installer (demoting `Preview plan` to secondary), noted on the portal's Step 1 download card that downloads require a signed-in browser session, updated `windows-smoke.py` guide sentinels, and refreshed the installer section of `USER_GUIDE.md` (#3105 farmd-tray-dashboard).

## [0.44.3] - 2026-12-20

### Changed

- Added `--code-file FILE` (and `--launch-tray` on `apply`) to `farmd install plan|apply|gui` so a `farmd1_` connection code can be read from disk without exposing the secret in argv or browser DOM, supporting both unattended CLI install/upgrade (`farmd install apply --yes --code-file FILE`) and browser GUI walkthroughs (`farmd install gui --code-file FILE`), and refreshed `farmd --help`, per-command help, quickstart, and userguide to document HTTPS WAN transport, connection codes, the redesigned tray/dashboard, and `farmd uninstall` (#3105 farmd-tray-dashboard).

## [0.44.2] - 2026-12-20

### Changed

- Added `unix:/abs/path` support to `farmd serve --http-listen` (so reverse proxies like Caddy can connect over a Unix socket without lifting IP egress restrictions), added `theme: dark|light` to `farmd tray --dump-menu` plus `farmd tray --invoke <action>` for unattended GUI/tray testing, kept installer step 6 in `waiting (not connected)` when connection verification fails, and switched `tray_windows.rs` dynamic symbol names to `c""` literals for Windows clippy (#3105 farmd-tray-dashboard).

## [0.44.1] - 2026-12-20

### Fixed

- Fixed Windows-only compilation and clippy issues in `0.44.0` (`tray_windows.rs` tray class name in `close_existing_tray`, `ssh_tunnel: None` in Windows test fixture in `install.rs`, and `#[allow(irrefutable_let_patterns)]` on `BackendChoice::Reference` in `cli.rs`) (#3105 farmd-tray-dashboard).

## [0.44.0] - 2026-12-20

### Changed

- Redesigned the system tray and local dashboard (`rs/farmd/src/tray.rs`, `tray_windows.rs`, `dashboard.rs`, `dashboard.css`, `dashboard.js`, `dashboard.html`, `cli.rs`). Replaced the circle tray icon with a 16x16 farm tractor silhouette tinted by state (green running/Full, amber Light/degraded, grey Paused/idle, red error/unreachable), updated the tray tooltip to `farmd <ver> — <activity> — <mode>`, opened the tray menu with a `farmd <ver> — job farm client` title line, live state line (`Running N jobs, Full`), and `Open farmd dashboard`, added Full / Light / Pause (1h, 4h, until resumed) / Start on login / Quit farmd controls backed by `control.json` (and local worker veto file sync on Linux), and wired the native Windows tray popup menu to follow Windows' dark/light app theme (`AppsUseLightTheme` + `uxtheme.dll` `SetPreferredAppMode`/`FlushMenuThemes` with silent fallback) and render crisply at Per-Monitor V2 DPI (`SetProcessDpiAwarenessContext`, `GetDpiForWindow`/`GetSystemMetricsForDpi`, `WM_DPICHANGED`).
- Rebuilt the dashboard with a dark theme matching the portal, a top hero card showing state, CPU/RAM bars, and interactive Full / Light / Pause buttons (`POST /api/control`), an actual Running & Queued jobs table with live job log modal (`GET /api/job-log?job=ID`), plain-language problem alerts with human GB units, an immediate unreachable-farm hero banner (`Can't reach the farm at <host>`), compact Workers + Storage cards with collapsed storage tiers, and collapsed Technical details hiding raw diagnostic codes and unmeasured metrics.
- Added direct HTTPS WAN client transport (`rs/farmd/src/https_wire.rs`, `rustls` + `webpki-roots`), single-use pairing tokens (`farmd token mint-pairing`, `POST /farm-api/v1/redeem`), and an optional loopback HTTP API bridge on `farmd serve --http-listen` (`/farm-api/v1/{challenge,redeem,wire,healthz}`) that preserves pinned Ed25519 `server_key` challenge verification before any token is sent. Portal Step 2 (`POST /api/connection-code`) produces ONE copyable `farmd1_...` base64url connection code (server URL, pinned server key, 15-minute single-use pairing token, expiry) without requiring an SSH key; the installer wizard has ONE connection-code field (keeping SSH tunnel support under Advanced options), redeems the pairing token for a private long-lived credential (`0600`/owner-only DACL), and verifies a live round-trip before reporting installed. Allowed `worker` tokens on `health` (scoped to assigned jobs), added `worker-jobs` and own-job `get-log`, and kept one stable loopback dashboard server per tray lifetime (minting fresh single-use handoff codes over stdin).
- Added upgrade-in-place, per-user Windows Apps & Features Uninstall registry entry (`HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\farmd`), and complete installer lifecycle: double-clicking a downloaded `farmd.exe` outside the install directory detects an existing install (`Upgrade farmd X → Y`), stops the running tray, replaces binaries/config cleanly while preserving valid credentials, removes empty `.install.lock` files on release, renames the health step to `Checking the connection to the farm`, offers **Try again** and **Undo install** (`POST /api/undo`) on failed checks, adds **Close installer** / **Finish** (`POST /api/close`) + an idle-exit watchdog, and adds `farmd uninstall` plus tray menu **Uninstall farmd...** (`farmd install gui --uninstall`) (#3105 farmd-tray-dashboard).

## [0.43.0] - 2026-12-20

### Changed

- Rewrote user-facing text across the installer wizard, tray menu, and dashboard to be short, direct, and actionable, removing awkward phrasing ("the request names", "the files stand", etc.). The installer wizard now displays the `farmd` version on every screen, updates its heading and title for each phase (e.g., `farmd 0.43.0 is installed`), diagnoses why a post-install connection test failed (missing token file, auth/permissions failure, server version mismatch, timeout, or unreachable address) with a concrete next action and a **Check connection again** button (`POST /api/recheck`). The tray menu now shows a disabled `farmd <version>` entry, and the dashboard header shows the client and server versions (#3105 farmd-tray-dashboard).

## [0.42.0] - 2026-12-20

### Changed

- Reordered the farmd portal (`rs/farmd/portal/ui.html`, `server.py`) so Step 1 puts Windows (`farmd.exe`) and static Linux (`farmd`) binary downloads (both with SHA-256 and install steps) first, followed by Step 2 worker registration and token minting. Added plain-language explanations for the pinned server public key, SSH tunnel endpoint, and SSH host fingerprint; rendered the SSH tunnel endpoint as plain text (never a link) and wrapped the page in `<!--email_off-->` so proxy email obfuscation cannot rewrite the header email or SSH target into broken `[email protected]` links; simplified the header to show just the signed-in email (#3105 farmd-tray-dashboard).

## [0.41.0] - 2026-12-20

### Added

- The farmd registration portal (`rs/farmd/portal/`) now supports `--farmd-windows-download PATH` to serve `/downloads/farmd.exe` with `X-Content-Sha256` and render a prominent Windows Client download card (with SHA-256 and one-click server-key copy) on the registration page, plus optional `--dashboard-allowlist` and `--dashboards-dir` for Tier 2 static dashboards (#3105 farmd-tray-dashboard).

## [0.40.0] - 2026-12-20

### Added

- Double-clicking `farmd.exe` on Windows (detected via `GetConsoleProcessList == 1`, leaving terminal invocations printing usage as before) now launches the system tray if `%LOCALAPPDATA%\farmd\config\client.json` already exists, or opens the embedded browser setup walkthrough with pre-filled Windows defaults when not yet installed. `farmd install gui` also works without `--request`, supports `POST /api/plan` with a bounded 16 KiB body, and offers a "Launch tray now" button after installation. The Windows CI workflow now sets `FARMD_SOURCE_COMMIT` so `farmd.exe --version` reports the commit (#3105 farmd-tray-dashboard).

## [0.39.8] - 2026-12-20

### Fixed

- The phase test's other two errors drop their plans before asking, since a plan token doesn't implement Debug and shouldn't have to. My blanket lint fix reached further than the lints did.

## [0.39.7] - 2026-12-20

### Fixed

- The phase-order test asks for its errors with `expect_err`, which clippy rightly preferred. The suite passed on the split itself; these two lints were clippy's whole complaint.

## [0.39.6] - 2026-12-20

### Fixed

- The per-image gate holds only the bounded preflight. Planning runs in three phases now, with shape checks first and device probes, identity lookup, path work, and custody afterward, because a wedged NSS lookup inside the gate stalled every slot waiting on that image rather than its own. Token types keep custody unreachable around a skipped preflight, the HTCondor wrapper still calls whole-plan, and error priority holds except where it's named: a job with its own shape fault hears about that fault, and only preflight corrects the image cache.

## [0.39.5] - 2026-12-20

### Fixed

- A reference image verdict expires, and its rounds run in parallel. Distinct stores used to probe one at a time, so enough wedged stores stretched a round toward half an hour while the advertisement kept publishing verdicts of any age. Each verdict now carries its probe's date, every read judges it against the pool's own 180-second window, and an expired warm or cold verdict reads stale rather than repeating an old fact. Probes run bounded-parallel and land as they finish, so a wedged store costs only its own profiles. The guides also scope the attempt promise honestly: HTCondor jobs already matched when a digest closes each spend their start at the launcher gate, since that backend has no attempt-free retry yet.

## [0.39.4] - 2026-12-20

### Fixed

- On the reference backend a flipped image costs at most one attempt, and one slow store can't poison its neighbours. The image probe gives each runtime call preflight's own fifteen-second bound instead of sharing thirty, since a slow info beside a fast inspect used to read warm and then time out in the job. Reference jobs on one image now plan under a gate per probe key while setup stays parallel, so the first preflight corrects the cache and every job claimed behind it refuses attempt-free. The HTCondor sweep probes distinct stores in parallel with a date per verdict and publishes each as it lands, because a sequential sweep dated at its start could arrive stale and close the whole placement. The launcher also judges the latest verdict before custody, reclaim, or a cgroup, although a Condor refusal still spends the start; it saves the displacement and setup, and a wrapper image error closes the digest at once.

## [0.39.3] - 2026-12-20

### Fixed

- The cold-image explanation test borrows its one job instead of cloning it into a slice, which clippy rightly called unnecessary. The farm's suite passed on the tip before this one; clippy stopped at these two lints.

## [0.39.2] - 2026-12-20

### Fixed

- Background readiness queues like everything else. A stale or empty background sweep was suppressing the soak record, so the only node's background submit refused outright while the same cold store queued foreground work; the reasons now stay in pool-check without deciding the record, and Requirements does the matching. Beside that, a runtime that dies between probe rounds corrects the reference cache the way a deleted image does, the image probe gets preflight's whole thirty seconds rather than half, the launcher drops inherited container configuration in its own process instead of in a library call tests share, and the reader's future allowance reads the named constant.

## [0.39.1] - 2026-12-20

### Fixed

- The readiness reader's list cap is a function rather than a closure, which the farm rightly refused for a lifetime the closure couldn't name. Nothing else compiled behind that one error, so this claims nothing about the suite yet.

## [0.39.0] - 2026-12-20

### Added

- A cold runner doesn't claim work it can't run. Both backends probe each configured pinned image in the background — the reference worker on its own thread, the HTCondor launcher into a dated readiness file its capacity cron republishes — and claiming or matching skips a profile whose digest isn't in the store, while submit still queues it and the queue names the reason. Admission and the full fresh preflight stay the authorities behind the cache, pool-check names cold profiles without closing a partly ready node, and a legacy startd publishing no readiness keeps its old behavior. Upgrade the reference server before workers, because a cold profile carries a field an older server refuses. Nothing pulls: a disposable-store spike showed compression at export explains the archive digest trap, so published pins survive every route, and the background reconciliation design now waits on its owner decisions.

## [0.38.10] - 2026-12-20

### Fixed

- The Windows smoke passes strict mypy on Linux, where `ctypes` hasn't got `WinDLL` or `get_last_error` at all: both are named dynamically behind typed helpers, health narrows its snapshot instead of trusting it, and the variables the smoke reused for an HTTP status, a text run, and a dashboard line get names of their own (#3105 farmd-tray-dashboard).

## [0.38.9] - 2026-12-20

### Fixed

- Collect won't write through an 8.3 alias. A component shaped like a short name refuses before anything is written, a directory included, since `JOB~1.JSO` may already answer for the `job.json` collect wrote first and which file won `~1` depends on the volume and on what the directory held first; only the shape refuses, so an ordinary tilde collects fine, and installer directories aren't judged this way. The Windows job now triggers on the two embedded guides themselves, whose symlink targets sit outside `rs/farmd/` (#3105 farmd-tray-dashboard).

## [0.38.8] - 2026-12-20

### Fixed

- The smoke doesn't hand the tray a pipe to hold: cmd writes to a file, since a tray working exactly as intended inherits captured handles and the pipes never reach end of file, and the checks flush so a future hang shows the last one that finished (#3105 farmd-tray-dashboard).

## [0.38.7] - 2026-12-20

### Fixed

- The smoke calls the Startup stub the way the Startup folder would run it, rather than letting cmd strip the quotes and split the path at the ampersand, and health may say backend-timeout where a runner's firewall drops a closed loopback port (#3105 farmd-tray-dashboard).

## [0.38.6] - 2026-12-20

### Fixed

- A root-relative Windows path isn't absolute to std, so the extra prefix check that could never fire goes, and the test names the refusal that actually happens (#3105 farmd-tray-dashboard).

## [0.38.5] - 2026-12-20

### Fixed

- The collect test builds its failure message only on failure, which is what clippy suggested and what the test meant (#3105 farmd-tray-dashboard).

## [0.38.4] - 2026-12-20

### Fixed

- The Windows smoke sets its token's owner before its DACL, since an elevated runner creates files owned by Administrators and the client would rightly refuse a token the smoke meant to be private (#3105 farmd-tray-dashboard).

## [0.38.3] - 2026-12-20

### Fixed

- Windows folds case, and the client knows it now: a collect whose artifacts collide with `job.json`, `job.log`, or each other refuses before it writes, characters a name can't carry included, and so does an install request whose directories overlap until two artifacts would be one path, where a prefix that's the config directory refuses on Linux too rather than locking itself out. Dropping the journal is the transaction's commit point now, with backup cleanup best effort after it, and recovery renames a standing binary aside instead of deleting it, so neither antivirus nor a running tray leaves a half-install. Only the tray's first shell refusal ends it, since a Startup stub restarts nothing, and the CI artifact links its C runtime statically and checks its embedded guides whole, so it's the binary the evidence describes (#3105 farmd-tray-dashboard).

## [0.38.2] - 2026-12-20

### Fixed

- Clearing the read-only attribute carries its lint allowance with the reason, because the function only exists on Windows, where the call touches no ACL (#3105 farmd-tray-dashboard).

## [0.38.1] - 2026-12-20

### Fixed

- The absent local facts name their types, since a bare `None` for the governor a client hasn't got gives the compiler nothing to infer from (#3105 farmd-tray-dashboard).

## [0.38.0] - 2026-12-20

### Added

- A Windows client (#3105 farmd-tray-dashboard). It carries the client
  verbs, health, dashboard, tray, installer, and embedded guides,
  and it speaks only the reference wire over numeric loopback TCP,
  which in practice means an SSH forward; there's still no TLS.
  There's no Windows worker or server. Those commands, HTCondor and
  worker configs, and `unix:` servers refuse by name, tokens want a
  DACL nobody beyond the owner, SYSTEM, and Administrators can read
  through, and the tray uses the legacy `Shell_NotifyIconW` callback
  encoding on purpose. The same v1 installer schemas and transaction
  manage `farmd.exe`, `client.json`, a tray launcher, and a Startup
  stub in the folder the caller supplies, so rollback, recovery, and
  the four autostart states keep their meaning; `unit` still names the
  launcher, while `token_file_mode` is null with no `token-file-mode`
  problem, the one status combination Linux never produces. Status
  proves those managed files, not Task Manager's StartupApproved
  switch. The evidence for the Windows client is a cross-build and an import check on the farm, plus a `windows-latest` CI smoke, and no interactive shell click is proven yet.

## [0.37.20] - 2026-12-20

### Fixed

- The sealed containers.conf pin stops borrowing its error closure, which rustc 1.99 clippy rightly called a needless borrow in both places. The gate stopped at the library, so this clears the lints it saw and claims nothing about tests or binaries under 1.99.

## [0.37.19] - 2026-12-19

### Fixed

- Regressions cover dashboard reopening, corrupt journals, and the 65th bus message, so those fixes can't quietly come back (#3103).

## [0.37.18] - 2026-12-19

### Fixed

- Each dashboard click opens afresh, corrupt journals fail closed, and the tray hover stays pinned (#3103).

## [0.37.17] - 2026-12-19

### Changed

- The D-Bus array writer sits before its tests, so the module reads in the order it runs.

## [0.37.16] - 2026-12-19

### Fixed

- The tests learn the tray exists — a bare tray now needs a bus rather than refusing as unimplemented — and the wire's alignment no longer loops a byte at a time.

## [0.37.15] - 2026-12-19

### Fixed

- The tray tracks its one dashboard child, so a click while it lives spawns nothing and a dead child doesn't block the next open.

## [0.37.14] - 2026-12-19

### Fixed

- A corrupt journal owes recovery rather than reading rolled-back, the poll floor starts exact, and repeated opens reuse the living dashboard (#3105 farmd-tray-dashboard).

## [0.37.13] - 2026-12-19

### Fixed

- Only the tray asks for a handoff code, a direct dashboard keeps its token URL, install failures carry a typed outcome, and a bus flood keeps its message boundary (#3105 farmd-tray-dashboard).

## [0.37.12] - 2026-12-19

### Fixed

- Tray replies match by serial as the daemon stamps them, actions happen at click time under a fetch floor, only clicked menu events count, and the dashboard exchanges a single-use code while a token URL still starts its first fetch at once (#3105 farmd-tray-dashboard).

## [0.37.11] - 2026-12-19

### Fixed

- Busy health starts its backoff one doubling further along than a failed poll, matching the dashboard's contract.

## [0.37.10] - 2026-12-19

### Fixed

- The install lock covers the prefix as well as the config directory, so two applies can't share one prefix by differing elsewhere.

## [0.37.9] - 2026-12-19

### Fixed

- Tray actions queue behind the poll floor, calls check path and signature, installer modes ignore the umask and refuse root, and the unbuilt Windows file leaves until its client-core port (#3105 farmd-tray-dashboard).

## [0.37.8] - 2026-12-19

### Fixed

- Empty arrays carry element padding, incoming and message counts stay bounded, tray replies must come from the bus, and the dashboard token never rides argv (#3105 farmd-tray-dashboard).

## [0.37.7] - 2026-12-19

### Fixed

- A rollback that doesn't finish keeps its journal for the next apply, planning follows recovery, and an unreachable backend no longer reads as a finished install (#3105 farmd-tray-dashboard).

## [0.37.6] - 2026-12-19

### Fixed

- Tray arrays align from the message, replies and polls stay bounded, sick polls count on the dashboard's schedule, and Open dashboard hands its loopback URL to the system opener (#3105 farmd-tray-dashboard).

## [0.37.5] - 2026-12-19

### Fixed

- A crashed install recovers first on the next apply, through a lock and a checked journal written before anything moves, and the page no longer claims the farm answered when it didn't (#3105 farmd-tray-dashboard).

## [0.37.4] - 2026-12-19

### Added

- A headless-Chromium check meets the installer: it exchanges the single-use code, draws the plan at both widths, clicks Install against a disposable server, and has to reach done with real health beside it (#3105 farmd-tray-dashboard).

## [0.37.3] - 2026-12-19

### Fixed

- The dashboard tests reach the shared loopback server the walkthrough introduced, instead of the handler it replaced.

## [0.37.2] - 2026-12-19

### Fixed

- The walkthrough names its `Arc` import, so the CLI compiles as written.

## [0.37.1] - 2026-12-19

### Added

- The installer walkthrough serves the same plan, apply, and status over the dashboard's loopback guards, opens the system browser with a single-use code, and draws each landed artifact beside real health (#3105 farmd-tray-dashboard).

## [0.37.0] - 2026-12-19

### Added

- The GUI installer's typed backend (#3105, owner 321):
  `farmd install plan|apply|status` takes one JSON request and
  self-copies the binary, writes `client.json`, and manages the tray
  user unit with its enabled link, transactionally and idempotently.
  Credentials stay out, status is read-only, and `tray --stream`
  prints one JSON line per real health poll under the dashboard's
  poll contract. The Linux tray rides in beside it; Windows waits for its client-core port, and no unbuilt Windows file stands in the tree.

## [0.36.5] - 2026-12-19

### Changed

- The tray items sit before their tests, so the module reads in the order it runs.

## [0.36.4] - 2026-12-19

### Added

- The Linux tray adapter speaks StatusNotifierItem over the session bus socket — registration, properties, dbusmenu, and activation — and a headless box refuses by name (#3105 farmd-tray-dashboard).

## [0.36.3] - 2026-12-19

### Added

- A bounded D-Bus wire gives the tray its little-endian, protocol-1 messages without a new dependency (#3105 farmd-tray-dashboard).

## [0.36.2] - 2026-12-19

### Added

- A Windows tray adapter declares its `Shell_NotifyIconW` bindings in tree, so it adds no dependency and no worker; nothing has run it yet (#3105 farmd-tray-dashboard).

## [0.36.1] - 2026-12-19

### Added

- The tray poll loop polls health on health's own cadence, draws whole states, and turns a failed poll red, with the adapter seam left headless-testable (#3105 farmd-tray-dashboard).

## [0.36.0] - 2026-12-18

### Added

- The reference worker advertises a manifest claim (#3146): mode,
  leased false, fingerprint, and observed image digest together, or
  nothing. Nothing matches on it, and HTCondor carries no claim yet. Upgrade the server before workers, because the field appears automatically and an older server refuses the claim parse; rollback needs workers first and every persisted worker record still carrying a claim rewritten or removed, since an older server won't read a record carrying the claim.

## [0.35.0] - 2026-12-18

### Added

- A dark hermetic profile-manifest producer (#3146). One typed
  preflight carries the runtime's observed image digest, static
  shapes refuse before anything spawns, and Docker, background and
  cpuset profiles have no producer yet. Nothing calls it, leases
  with it, or grants credit.

## [0.34.0] - 2026-12-18

### Added

- Placement beside class (#3186). Foreground work reserves CPU and
  memory against the live governor band, while background work reserves
  memory on a separate HTCondor startd and yields first. A disposable
  pool proved the band, freeze, reclaim, attempt-free resubmission, and
  container isolation; governed HTCondor execution still refuses by
  name, and no default switches.

## [0.33.0] - 2026-12-18

### Added

- A dark, shadow-only `validate` object on submit bodies (#3146). Every boundary refuses it until the leased-checkout mode exists, credit isn't representable, and ordinary bodies hash unchanged.

## [0.32.0] - 2026-12-17

### Added

- `"limits": "wall-timeout-only"` for a box whose administrator hasn't
  delegated the cgroup controllers to the user session, where doctor
  reported `cgroupControllers []` and every job refused (#3172
  farmd-controllers-missing). Doctor now names the repair first, since
  farmd can't grant itself controllers its parent never delegated: the
  `user@.service.d` drop-in with the controllers actually missing,
  `daemon-reload`, and the fresh session a running one needs, under
  `governor-scope-unavailable` as well as
  `runtime-controllers-missing`. A governed worker gets no second
  answer, because its scope is the product.

  The policy itself is the operator's named choice and never a
  fallback. It's ungoverned rootless Podman at network none for named
  trusted submitters on a one-slot worker, and config load, admission,
  plan, doctor, the manifest, reaping, both HTCondor surfaces, and the
  server's advertisement check each refuse a cpuset, device, identity,
  widening grant, service, network, governor, or unlisted spelling by
  name. Job code then runs with no CPU, memory, or pids bound at all
  (`--cgroups=disabled`, no private cgroup namespace), so a runaway
  meets the host rather than its declaration; the wall timeout still
  binds with custody proved by inspect, declarations still decide
  admission, thread caps, and tmpfs sizes, and the advertisement, every
  attempt reason, and doctor name the policy. A box that can enforce
  limits refuses the stale opt-in as `limits-wall-timeout-unneeded`, and
  a disposable job on a genuinely undelegated box still owes the live
  proof. The advertisement check names `limits-wall-timeout-slots`
  itself, since it runs before the worker's profile loop when a config
  loads and a generic bad-advertisement mustn't speak first.

### Changed

- The profile manifest is schema v7 with `SANDBOX_VERSION` 10, because
  a job observes a missing cap as plainly as a present one and the two
  policies can't share a fingerprint. Every default fingerprint moved
  with the version, as sandbox 3 through 9 moved them before, and
  nothing is wired to a cache yet. The wire stays v4: only an uncapped
  profile carries the new advertisement field, so an older server
  refuses that worker's claim before granting it anything, while an
  ordinary advertisement, record, argv, and reason don't move a byte.
  0.31.0 stays the pool custody slice's, which lands first.

## [0.31.0] - 2026-12-16

### Added

- A standing HTCondor pool, generated from one inventory.
  `farmd htcondor pool-templates` prints condor configs, units, tool
  shims, a token script, and the backend config, and installs
  nothing: partitionable primary and backfill slots with absolute
  disk, fixed shared ports below the ephemeral range, classic CCB,
  one scoped token per node bound to its own names by
  `COLLECTOR_REQUIREMENTS`, and a capacity cron whose freshness
  `START` bounds, so a veto closes admission before matching instead
  of burning attempts in the wrapper. The host launcher bounds one
  attempt per scratch, the slots in flight, and aggregate declared
  CPU, memory, and disk, and runs Podman work only. `pool-check`
  reports ready, not-ready with reasons, ambiguous, or missing per
  listed node. Disposable pools ran, with no standing deployment, no default changed, and no
  object-store plugin is configured.
- Classification and data tiers. A job declares `internal-only` or
  `external-approved` with an opaque approval reference, a worker
  declares `internal` or `approved-only`, and the boundary sits in
  `Requirements` and `START` with the wrapper as a drift backstop.

### Changed

- Breaking, HTCondor only: submit refuses undecided classification
  before the record and before the schedd, an execute box must
  declare `data_tier`, and governed or cpuset boxes no longer
  advertise. Drain a pool before upgrading it, since an undecided
  record can't repeat or run. A reference farm that configures
  neither field is byte-identical, and an older peer refuses a
  classified body by unknown field, so upgrade the server, workers,
  and clients before configuring tiers.
- Readiness needs a CCB address, a partitionable slot, and a tier.
  `queue` names `not_ready_nodes`, never calls one claimable, and
  takes totals and free capacity from the primary slot type so a
  backfill shadow doesn't promise the host twice.

## [0.30.2] - 2026-12-16

### Fixed

- A setup timeout no longer quarantines a healthy pair in the unwired
  lease core (#410 farm-ci-local-cross-host, #3008 job-farm-prototype).
  The target measurement and the donor already treated a spent bound as
  fatal rather than broken custody, but the checkout's initial proof,
  its delta, and its final proof quarantined the pair, so a loaded host
  and a tight bound could drain the pool one unbroken pair at a time.
  Every proof that moves an idle pair now classifies custody failures in
  one place, and release gets the same judgement. Before the delta the
  journal still says `idle`, so the next attempt re-proves and can reuse
  the pair; after it says `leased`, the next acquire quarantines the
  pair through the crash path instead of trusting a half-moved checkout.

## [0.30.1] - 2026-12-16

### Fixed

- The unwired lease core now proves the target it hands out, rather than
  trusting the journal release wrote (#410 farm-ci-local-cross-host,
  #3008 job-farm-prototype). Release fingerprints every target entry's
  path, kind, mode, mtime, size, and symlink destination, and the next
  lease measures the tree again: a target emptied or repopulated between
  attempts quarantines the pair instead of earning a warm receipt for a
  cold build, and `target_state` comes from that fresh measurement. The
  checkout's refs are canonicalised to the job's own bundle at every
  lease, cold pairs included, so a reused checkout can't answer a job
  reading a base ref from the pool's history; a leased checkout carries
  a detached HEAD and exactly the bundle's branch and tag refs, with the
  object store's unreachable objects named as the boundary. A failed
  delta also costs the pair rather than the job, a busy pool answers
  inside its setup bound, admission sees pairs above a shrunken width,
  and the words stop citing a marker file that doesn't exist.

## [0.30.0] - 2026-12-16

### Added

- The checkout-plus-target lease core (#410 farm-ci-local-cross-host,
  #3008 job-farm-prototype), built from the measurement that rejected a
  target on its own: a retained target under a fresh clone ran at about
  97% of plain, while the same target beside a checkout whose mtimes
  survived ran the real commits in about half the wall time. One
  exclusive lease covers the pair, keyed by profile fingerprint,
  submitter, and repository. The ordinary job reuses an idle pair where
  it sits, concurrent jobs take reflinked reserves made from idle pairs
  between attempts, and a crashed, dirty, or corrupt pair is quarantined
  for an operator rather than trusted or deleted. Nothing passes
  `checkout -f`, because forcing a checkout over a reflinked index
  rewrites every file and costs the whole benefit. The cache receipt now
  carries the pair's story and refuses a retained target under a cold
  clone, which is breaking for the unwired manifest contract where no
  stored record exists. Nothing is wired yet: no worker configuration
  names a lease root and no executor mounts a pair.


## [0.29.0] - 2026-12-16

### Fixed

- The cache receipt and the profile environment stop trusting names alone
  (#3008 job-farm-prototype, #410 farm-ci-local-cross-host). Receipt values
  now have the shape their key means — versions, the target triple, switches,
  the epoch, and the C compilers can't hold a host path or an assignment,
  while flags and flag-like environment refuse secret-shaped names, URLs,
  home expansions, and absolute paths outside the container — because the
  allowlist on its own carried a registry token under `RUSTFLAGS` and a host
  home under `CC`. The guide says plainly that free text can't be proved
  clean. Cargo's other compiler, wrapper, and target spellings (`RUSTC`,
  `RUSTC_WORKSPACE_WRAPPER`, `RUSTDOC`, and their `CARGO_BUILD_*` forms)
  refuse in every profile as `mode-unmodelled-cargo-env`, since a target-only
  receipt saying kache didn't run has to be true, and wiring drops them from
  the inherited environment beside `RUSTC_WRAPPER` and `KACHE_*`. The
  declared wrapper must now sit under an image root. `check_profile` runs the
  receipt's own consistency before comparing permission, `not-configured`
  leaves the closed reasons because no worker could legitimately emit it, and
  the full-CI-credit question refuses buck-re by name rather than answering
  false about a decision nobody has made. Breaking for the unwired manifest
  contract, where profiles and receipts that validated before now refuse and
  no stored record names the removed reason; still nothing mounts a cache.

## [0.28.0] - 2026-12-16

### Changed

- Warm kache and cargo runs earn the same ordinary CI credit as hermetic
  ones (#3008 job-farm-prototype, #410 farm-ci-local-cross-host). The
  manifest mode is `cached` rather than `cached-dev`, a profile may allow
  either half alone, and `ResultCredit::DevOnly` is gone; breaking for the
  unwired manifest contract, where no stored record names the old
  spelling and it now refuses as an unknown mode.
  `earns_full_ci_credit` requires a valid `farmd/cache-receipt/v1` beside
  the run, recording the actual holes, target provenance and ownership
  under its lease, the logical kache store and the identity basis that
  proved it or the closed reason kache didn't run, cargo, kache, and
  rustc versions, and the flags and allowlisted environment that mattered.
  Hermetic runs stay available for action-cache entries, verification
  quorum, and release receipts, and ordinary validation isn't required to
  pay for one. HTCondor refusal text no longer calls the backend the
  untrusted tier, since cooperation is assumed and the grants it refuses
  are unproven rather than forbidden. Nothing is wired yet: no executor
  mounts a cache directory, no lease hands one over, and there's no live
  pool, which the replan beside the consolidation note sequences.
## [0.27.0] - 2026-12-16

### Added

- HTCondor submits adopt by `FarmdJobId` (#3138
  htcondor-submit-adoption). A read, repeat, or cancel of an
  unconfirmed record asks the schedd and takes the one job that landed,
  several matches refuse as `scheduler-ambiguous-submission`, and
  wrapper phase timings now reach the attempt record in the reference
  worker's shape, setup faults included. Upgrade the coordinator before
  the execute wrappers, since an older coordinator refuses a result
  carrying timings while a new one still reads an old result without
  them.

### Changed

- Every HTCondor client verb fetches its ads in one batched `condor_q`
  before the transaction lock, where `queue` used to run one serial
  query per job under it. An ad only reconciles the record it was
  fetched for, a failed batch fails the whole verb with nothing
  mutated, and terminal records and confirmed repeats need no query.
  A disposable HTCondor 26.1.0 pool judged the constraint and the
  adoption afterwards, on loopback and with the execute node on a
  second host, including adoption on repeat and the job carrying no
  FarmdJobId that the cluster clause exists to surface. The scripts
  and logs are kept in
  `ai_docs/reports/research/2026-12-16-farmd-htcondor-adoption-pool/`.

### Fixed

- An unconfirmed repeat no longer returns duplicate success for a job
  that may not exist. Zero matches refuse as
  `scheduler-submit-unconfirmed` with the stored reason and resubmit
  nothing, because absence now doesn't prove the job never ran, and
  spool failures record their reason instead of leaving it blank.
- The upload fence comes from the coordinator's record rather than the
  worker's intent, restored verified uploads included, so an intent
  naming another generation refuses and spends no ledger tombstone.
## [0.26.0] - 2026-12-16

### Added

- `farmd accept-cache --journal FILE --slot DIR --store DIR`, the
  accepting half of a wrkslots cache custody transfer (#3114
  distributed-dag-partitioning). It reads the journal strictly, checks
  it against the slot and store the caller pinned, and re-hashes both
  the current slot and `STORE/objects/<sha256>`, because a stale
  journal over a recreated slot still has its old destination hashing
  correctly. That case refuses as `cache-custody-stale-journal`, and
  the acceptance carries only values farmd proved itself. Acceptance
  doesn't serve the tree or claim it's warm.
## [0.25.3] - 2026-12-16

### Fixed

- The unwired registration contract refuses key histories no transition
  can reach (#3130 account-presence). Validation counted live keys but
  didn't judge their order, so a revoked key after an active one passed
  and still took work; it now requires terminal keys first, then at most
  an active key, then at most a pending one. Nothing calls the contract
  yet, so the wire, records, and every command behave exactly as they did.

## [0.25.2] - 2026-12-16

### Added

- The typed machine-registration contract (#3130 account-presence):
  strict OpenSSH Ed25519 public-key parsing, fingerprints, data tiers,
  and rotation and revocation transitions. Nothing calls it yet, so the
  wire, records, and every command behave exactly as they did.
## [0.25.1] - 2026-12-16

### Fixed

- The registration portal passes the repository's strict Python typing
  check, and a Python change beside a Rust tool now selects that check
  instead of the crate gate alone. PyJWT stays optional — only JWT mode
  needs it, and the portal still refuses to start that mode without it,
  including a PyJWT installed without cryptography — while both package
  boundaries are pinned to small typed protocols, so an environment that
  merely type-checks the repository needs neither package installed.
  Authentication behaves as before; a malformed JWKS document fails
  closed with a clearer error instead of an incidental one.

## [0.25.0] - 2026-12-16

### Fixed

- The delegated cgroup hook fresh-mounts cgroup2 over
  `/sys/fs/cgroup` before job code, preserving the job uid (#3120
  farmd-cgroup-mount). Widening the payload wasn't enough on its own,
  since Podman's in-box mount is read-only and a wrapper in a nested
  user namespace lost the uid to mapped root, so a forked child opens
  the container's user, mount, and cgroup namespaces before joining
  any of them, mounts, binds, and detaches its temporary mount
  whatever happened. Every failure refuses the attempt by the step
  that refused, the sibling grants stay required because that's the
  shape that was probed, and a live governed validate job with Nextest
  cgroups as the job uid still owes proof.

## [0.24.2] - 2026-12-16

### Changed

- `Profile`, `WorkerConfig`, and the storage snapshot types move to
  `shared` (#3117 farmd-client-core), so the dashboard and health no
  longer import the worker or the doctor for a struct. The worker
  re-exports its config, call sites don't move, and behaviour, config
  shape, and the wire are unchanged; there's still no client crate.

## [0.24.1] - 2026-12-16

### Fixed

- The static musl target builds (#3116 farmd-static-binary): one ioctl
  request now uses the portable `libc::Ioctl` rather than a glibc-only
  type, which is all that stopped it. A dedicated workflow builds the
  distribution target on the paths that can break it, proves the result
  is static, runs its help, and uploads the artifact. The author's local
  release binary was static-pie at 4.76 MB; the workflow itself hasn't
  run in CI yet, and Windows remains a port.

## [0.24.0] - 2026-12-16

### Added

- Attempt records carry bounded typed phase timings beside the human
  reason (#3114 distributed-dag-partitioning). Refusals keep none,
  setup failures keep setup only, and HTCondor returns no timings.
- **Breaking:** `farmd/wire/v4`. Timings are a strict-schema field in
  reports and records on top of v3's peaks, which had already landed,
  so a mixed pair refuses by schema rather than running work whose
  terminal report nobody can read. Upgrade server, workers, and
  clients together; rollback past a timings-bearing record needs the
  pre-upgrade state copy.

## [0.23.0] - 2026-12-16

### Added

- `"delegated_cgroup": true`, #3113: a governed trusted profile may
  have a prestart hook delegate Podman's payload cgroup, so nested
  code can make case cgroups and migrate processes. The grant
  requires unconfined seccomp and systempaths beside it on every
  surface that judges a profile, the hook refuses a payload that
  isn't strictly inside the attempt's leaf, and the mode-700 job
  root is the boundary under the 777 payload. Trusted code can raise
  the payload caps to the root declaration, so the runtime reserve
  and pids limit are advisory there. Schema v6, sandbox 9, default
  argv and records unmoved; a disposable hand-built hook proved the
  mechanism, while a live governed delegated job still owes proof.

## [0.22.0] - 2026-12-16

### Added

- A governed attempt that spawned records `peaks` for sizing:
  `memory.peak`, `pids.peak`, and cumulative `cpu.stat` `usage_usec`
  from the job cgroup root, read when custody settles and before
  collection so artifact size can't move them. Each counter is absent
  where the kernel doesn't offer it, and refusals, could-not-runs,
  ungoverned, HTCondor, and old records omit the field. No live
  governed job has returned these yet.

### Changed

- **Breaking:** `farmd/wire/v3`. Peaks are a strict-schema field in
  reports and records, so a mixed pair refuses by schema rather than
  running work whose terminal report nobody can read. Upgrade server,
  workers, and clients together; rollback past a peaks-bearing record
  needs the pre-upgrade state copy.

## [0.21.0] - 2026-12-16

### Added

- `"systempaths_unconfined": true`, #3113. Shape probes found it the
  narrow answer for fresh sysfs, privileged aside. Schema v5,
  sandbox 8, same trusted network-none terms except that an identity
  refuses beside it until that combination is probed.

## [0.20.0] - 2026-12-16

### Added

- `"unmask_proc": true` on the same trusted terms, #3113. Schema v4 and
  sandbox 7 separate it in fingerprints. A disposable container proved
  masked proc denies the nested mount and this grant allows it.

## [0.19.0] - 2026-12-16

### Added

- A trusted network-none Podman profile may name `"seccomp":
  "unconfined"`, #3113 farmd-seccomp-field. The default doesn't move:
  no flag, settled containers.conf owning the filter, and a
  byte-identical record. Sandbox 6 separates the policies in every
  fingerprint, and the disposable proof still owes both directions.

## [0.18.0] - 2026-12-16

### Changed

- `/build` keeps a heap-and-init reserve back from its tmpfs, and that's
  breaking for any profile that names `build_mount`, #3112
  farmd-executor-idmap. Farmd 0.17.0 landed the kernel tmpfs capped at
  the whole payload memory with only a scratch container check behind
  it; the governed rerun then ran it properly — permissions, ACL
  inheritance, and the private-`TMPDIR` refusal on all three surfaces —
  and showed a job can't reach ENOSPC under that cap at all, because
  tmpfs pages charge the payload cgroup and the OOM killer always
  arrives first, init included. The cap now sits below `memory.max` by
  a third of the payload, at least 128 MiB, sized for heap, init,
  kernel slab for the tree (about 22% of the cap beside a tree of
  single-page files), and the evidence phase. Declare for both halves:
  the tree fits the payload minus the reserve, and heap, init, slab,
  and the other tmpfs bytes stay inside it, since no cap can promise
  ENOSPC against any heap. A payload leaving under 32 MiB of build —
  a declaration 0.17.0 planned — now refuses as
  `build-mount-memory-under-reserve` in admission, where the server can
  requeue it for a worker it fits, and again in `plan` as
  could-not-run; farmd doesn't trim the reserve, and no size or reserve
  field exists in config. Podman won't carry an inode count, which
  doctor says in words, so a runaway of empty files still spends slab
  until the cgroup stops it. A disposable governed run filled the cap
  beside a 128 MiB heap, beside 87,332 single-page files, and at the
  reserve floor: clean ENOSPC, no OOM, and the evidence phase intact
  each time, where the wrapper's old OOM leg now exits 1 with
  everything it produced.
- `SANDBOX_VERSION` is 5, because the formula the version names changed
  after sandbox 4 landed: the same `build_mount` bool and keyed memory
  declaration can't fingerprint a whole-payload `/build` and one a
  third smaller as one containment, and a job can read the statfs that
  tells them apart. The profile schema stays v3, since the encoding
  didn't move and the size itself stays out, but validation requires
  the sandbox exactly, so every fingerprint changed again even though a
  default profile's argv and record didn't. The golden vectors were
  recomputed with the independent Python encoder after it reproduced
  the sandbox 4 vectors exactly, the result vector didn't move, and
  nothing is wired to a cache yet, so no live result was invalidated.

## [0.17.0] - 2026-12-16

### Changed

- `/build` is a fresh kernel tmpfs, and that's breaking for any profile
  that names `build_mount`, #3112 farmd-executor-idmap. Farmd 0.16.0
  landed binding the attempt's own `/work/build`, spending declared
  disk and leaving the tree in retention; the disposable governed proof
  found the FUSE-served ext4 at `/work` records ownership, modes, and
  ACL entries without enforcing permissions or inheriting default ACLs
  and setgid groups, so a build there would get ownership signatures
  right and permission tests wrong for a reason the log wouldn't name.
  The mount is now `--tmpfs=/build:rw,nosuid,nodev,mode=1777` capped at
  the whole payload memory, with no `noexec` and nothing about source,
  options, or size in config. Those bytes spend declared memory rather
  than disk — raise the memory declaration, since a job that fills
  `/build` beside a large heap can meet the OOM killer before ENOSPC —
  and they die with the container, so evidence has to reach `/work`
  before exit. Podman at any network may name it governed or not, on
  the empty mounts' terms, while HTCondor still refuses it. The tmpfs
  itself has a scratch container check, not yet a governed rerun, which
  the issue names rather than claiming here.
- `SANDBOX_VERSION` is 4, because the recipe the version names changed
  after sandbox 3 landed: the same `build_mount` bool can't fingerprint
  a FUSE bind and a kernel tmpfs as one containment. The profile schema
  stays v3, since the encoding didn't move, but validation requires the
  sandbox exactly, so every fingerprint changed again even though a
  default profile's argv and record didn't. The golden vectors were
  recomputed with the independent Python encoder after it reproduced
  the sandbox 3 vectors exactly, and nothing is wired to a cache yet,
  so no live result was invalidated.
- Doctor and the guide now state what the proof measured beside the
  mapping. Governed `/work` permissions aren't a boundary, and a builder
  dropped from root keeps granted capabilities in its bounding set,
  since `SETPCAP` isn't granted and `setpriv --bounding-set=-all` changed
  nothing; empty effective and permitted sets under NoNewPrivs are the
  contract, rather than a cleaner sentence bought by growing the
  allowlist. A fresh procfs still can't be mounted in a nested PID
  namespace, and sysfs stays denied even unmasked, because unmasking
  `/proc` would expose the worker's key metadata and wants its own
  opt-in decision. The proof did run the rest: both `/test` attempts
  started empty at 1777 with a script and a copied binary executing
  there, and the planted settled config came back farmd's shape in
  every key a container can observe.

### Fixed

- A private `TMPDIR` ancestor refuses an identity by name
  (`identity-tmpdir-ancestry`) instead of killing every variant in crun.
  Podman puts an intermediate mountpoint under the worker's `TMPDIR`, or
  `/tmp` where that's unset or empty, and crun opens it from inside the
  subordinate namespace where the worker isn't mapped, so farmd requires
  an absolute directory the worker can write with other-execute on its
  whole resolved ancestry. The host probe runs in admission's cached
  snapshot and again per attempt as could-not-run, doctor exits nonzero
  by the same name, and plain profiles aren't probed at all, since
  keep-id passed in the proof. It isn't a DAC evaluation: an ACL that
  would have opened a directory still refuses with the remedy in the
  message, while an LSM policy can still refuse modes that look open.

## [0.16.0] - 2026-12-16

### Added

- Subordinate identity profiles, #3112 farmd-executor-idmap. A governed
  profile may name `identity` (farmd derives `--uidmap=0:1:<size>` and
  the gid map itself, so the worker isn't mapped and container root is
  a subordinate ID), allowlisted `capabilities` for root setup,
  `writable_rootfs`, and a writable `/build` bind of the attempt's own
  `/work/build`. Everything defaults to the keep-id, read-only,
  cap-drop-ALL container with its record unchanged; default Podman
  argv moves once, below. The subordinate ranges are probed before
  admission and again per attempt; host, Docker, egress, ungoverned,
  devices, HTCondor, and a Podman service refuse an identity by name,
  and empty `allowed_submitters` refuses the config. The in-container
  mapping is a disposable live proof still to run, which the issue
  names rather than claiming here.
- Empty mounts, folded into this release before it landed. A Podman
  profile may name `empty_mounts`, default empty and closed in code to
  `["/test"]` today, and farmd gives each attempt a fresh writable
  tmpfs there (`rw,nosuid,nodev,mode=1777`, no `noexec`, capped at
  half the payload memory) with no source, options, or size in config.
  The path matters literally to a test graph that asserts an empty
  tmpfs working directory, so a directory under `/work` and a
  read-only directory baked into the image both fail it. The bytes
  spend declared memory, not declared disk, which doctor says in
  words. An unlisted, duplicated, or over-long list refuses by name at
  config load and again in `plan`; host, Docker, and the OCI runner
  refuse the shape, HTCondor refuses it in `attrs` and the wrapper,
  and reaping retains a record farmd couldn't have written. The
  network and the governor don't narrow it, and a default profile's
  argv and record didn't move. In-container use is still a disposable
  proof to run, not a claim here.
- The declared detail-log contract in the guide and submit help, with a
  test that a failed job returns a compressed build log bigger than the
  artifact cap beside its plain test logs.

### Changed

- The profile manifest is schema v3 with `SANDBOX_VERSION` 3. It
  carries the identity, the writable root and `/build`, the empty
  mounts, and whether the profile is governed unconditionally, so
  every fingerprint changed once, default profiles included. The
  empty mounts absorbed into v3 rather than taking a v4, since they
  folded in before this landed and nothing was wired to a cache, so no
  live result was invalidated either way.
- Settled containers.conf can't quietly undo a Podman profile's
  namespaces, limits, mounts, or environment. farmd names private
  PID, IPC, UTS, and cgroup namespaces,
  `--cgroups` in both shapes, `--privileged=false`, the host
  environment off on a local call, and the read-only root in both
  shapes on argv, while the sealed pin clears the settled lists —
  mounts and container environment included — with `[{append=false}]`,
  since an empty list doesn't clear one that was appended to. That
  moves default Podman argv once, which sandbox 3 pays for; Docker and
  host argv didn't move. A planted-config test covers each key against
  a real Podman. Seccomp stays the operator's settled runtime default,
  so a box that settles `seccomp_profile="unconfined"` runs every job
  that way, root setup included; settled `shm_size` and
  `default_sysctls` are honoured too, with the memory cgroup still
  bounding what shm can spend and the sysctls namespaced.

## [0.15.0] - 2026-12-15

### Added

- `farmd storage audit [--state DIR] [--config FILE]`, the first slice
  of #3107 farmd-capped-storage-images. Doctor's storage lines
  deliberately walk nothing, and governed doctor mounts a probe image
  under `state_dir`, so there wasn't a read-only way to size a live
  farm before deciding what an image layout has to hold. The audit
  charges each named tier at most 200,000 entries including enumeration
  — attempts share one budget across the root listing, every attempt
  listing, and the walks, so a residue tree costs the cap rather than
  the cap times itself, and job records stop at 1 MiB each and 64 MiB in
  total — and prints apparent beside allocated bytes with the bound
  each tier really has. A named root that's a symlink is followed and
  named as such, because attempts on a separate scratch tree is a layout
  the loader keeps, and no nested symlink is followed. The
  reference-server half covers jobs, workers, tokens, blobs, logs, and
  staging, splits present blobs into inputs, outputs, both, and
  unreferenced from the records that pass the loader's job checks
  (misfiled and duplicate records are rejected, a blob both roles want
  counts once when it's missing), and names whether staging and blobs
  share the filesystem their publish rename needs. An HTCondor
  coordinator's `records/`, `cas/`, and `spool/` aren't priced, and the
  scope line names those markers so `logs/` can't read as a total. The
  worker half breaks attempts into `work.ext4`, work, checkout,
  `input.bundle`, `job.log`, custody records, and other, includes the
  root and attempt directories in its total, counts hardlinked
  allocation once per tier, and reads image stores by identity only,
  since a host walk of subuid layer files would price what it could stat
  and call it the store. What the audit couldn't read stays on the line
  it spoils: an unlistable attempt is custody-unknown with an error, a
  broken blob split says `incomplete`, components of an unfinished tier
  are floors, and the `other` line escapes and clips names before it
  counts the rest. Nothing is created, mounted, locked, or contacted,
  token and identity content is never opened (a token kept inside
  `state_dir` can still appear by name), relative paths warn as doctor's
  do, and a missing tier or corrupt record is a finding rather than a
  failure.
  No image, mount, config field, admission change, or LRU wiring rides
  along; the issue carries the nested design and the probes it waits on.

## [0.14.0] - 2026-12-15

### Added

- A loopback dashboard in the binary, and the typed tray state an
  adapter will draw (#3105 farmd-tray-dashboard, first slice).
  `farmd dashboard` takes the options `health` takes and renders
  `farmd/dashboard/v1` in Rust, one `farmd/health/v1` snapshot
  wrapped whole plus this machine's configured capacity and
  doctor's storage tiers as codes and numbers rather than lines
  with paths. The panels farmd can't fill yet say so by name: GPU
  caps are `no-gpu-model`, VM installs are `no-vm-records` beside
  the real KVM profile count, CPU time is `no-cpu-time-ledger`,
  and terminal counts are `retained-terminal-only` rather than a
  lifetime total. Loopback isn't a boundary on a shared machine,
  so the snapshot wants a per-process bearer token that rides the
  URL fragment browsers don't send, the Host header must match the
  bound address exactly, authentication comes before the poll, and
  a strict CSP covers a page with no remote asset and no inline
  style. The server owns health's poll contract, which means any
  number of tabs fetch the backend at most once every five
  seconds and less while it's busy or a fetch keeps failing, and
  the whole request head spends one deadline so a trickled byte
  can't hold a connection. `--fixture FILE` replays a saved
  snapshot under a banner saying it isn't live, which is how
  the tests and `rs/farmd/dashboard-screenshots.py` work without a
  farm. A tab that loses farmd keeps its last snapshot under a
  disconnected banner giving the age in words, and a live snapshot
  past fifteen seconds says it's stale even while a fetch hangs,
  because a green page nobody is feeding is the failure this
  surface exists to prevent. Storage probes get their own deadline
  on a thread the snapshot can stop waiting for, doctor's findings and caveats ride
  beside the worst case, and relative config paths warn at the top
  of the page. `farmd tray --once` prints `farmd/tray/v1` — red when the
  backend doesn't answer, amber degraded, green busy, grey idle,
  with "Open dashboard" the default menu entry — and a bare `tray`
  refuses as `tray-platform-unimplemented`, because neither
  adapter exists yet and Windows needs a port before it's a tray.
  The focused tests, clippy, and all three fixtures plus the
  disconnected page at desktop and narrow widths have run, and the
  pictures were inspected and fixed where tables clipped. **Not yet
  proven:** a full validation gate, a live farm, or a real tray adapter.

## [0.13.0] - 2026-12-15

### Changed

- **Breaking:** `state_dir/attempts/` and `state_dir/bundles/` may
  not resolve to overlapping trees (#3065 passive-worker-tiers,
  slice 3). Slice 2 kept a configured image store out of both, but a
  pre-existing symlink could still make the two tiers one tree —
  `attempts/` landing on `state_dir` itself puts `bundles/` among
  the children retention may remove as finished attempts — with no
  `storage_root` configured at all. A proven overlap in either
  direction, cache on or off, now refuses the config at load as
  `storage-tier-overlap`. A missing `state_dir` and `attempts/`
  symlinked to a separate scratch tree stay ordinary, and an
  unresolvable tree with no configured store to judge proves no
  overlap, so it keeps doctor's unreadable finding and the worker's
  startup proofs rather than failing the load; a configured store
  keeps slice 2's fail-closed `storage-tier-unresolvable`. This is
  path identity at load, not a proof about later symlink swaps or
  bind mounts, and no admission floor, cache, device, or
  `privileged` field rides along.

## [0.12.0] - 2026-12-15

### Changed

- **Breaking:** a configured profile `storage_root` that overlaps
  `state_dir/attempts/` or `state_dir/bundles/` in either direction,
  or nests inside a distinct configured store, refuses the worker
  config at load as `storage-tier-overlap` (#3065
  passive-worker-tiers, slice 2). Retention removes children of
  `attempts/` as finished attempts, so an image store there was a
  store farmd might delete; `bundles/` stays the bundle cache's
  tree even with the cache off. Paths resolve through their longest
  existing ancestor — a symlinked store is judged where it lands, a
  missing rest is read lexically, and a dangling symlink or other
  existing-but-uncanonicalisable component refuses as
  `storage-tier-unresolvable` — which is identity at load, not a
  proof about later symlink swaps. A sibling such as
  `state_dir/podman` shared exactly by several profiles stays
  ordinary, no `storage_root` means no check against the runtime's
  own store, and no admission floor, cache, device, or `privileged`
  field rides along.

## [0.11.0] - 2026-12-15

### Added

- Read-only storage lines in `doctor --config` (#3065
  passive-worker-tiers, slice 1). One line per tier the config names
  — `state_dir`, bundles (quota or off), attempts, and each distinct
  profile `storage_root` with the profiles sharing it — present or
  missing (the lines create nothing; a missing tier's filesystem is
  its nearest existing ancestor's, said as such, and they print
  before the governed probe may create an absent `state_dir`), with
  `st_dev` and `statvfs` capacity and available bytes read through
  the image-GC module's one `statvfs` wrapper, whose GC policy stays
  unwired (its reading errors are now `filesystem-statvfs` /
  `filesystem-path`, since the reader is no longer the cache's
  alone). A podman or docker profile without a `storage_root` is
  the runtime's resolved store (that profile's report names it when
  the runtime answers), shared and unbounded by farmd; an
  oci-runner's store is not configured and farmd does not resolve
  it, unbounded, and its jobs refuse anyway. The arithmetic is
  stated once: governed, a bounded worst case of
  `disk_bytes + bundle_cache_bytes` with running checkout, setup,
  and log, the image store, and unproven custody outside it, priced
  as a sum on one filesystem and as its two parts where a mount
  splits attempts from bundles or an identity is unreadable (cache
  off, attempts alone); ungoverned, no hard disk quota,
  declarations are accounting and retention is 20 directories of any
  size. Available bytes under the bounded worst case are
  `storage-available-under-worst-case`, a named finding and never a
  doctor failure, and an unreadable reading is
  `storage-available-unknown`. Nothing walks attempts or bundles,
  no compiler-cache or environment line exists, no config, wire, or
  admission change rides along, and bare `doctor` is byte-identical.

## [0.10.1] - 2026-12-15

### Fixed

- Credentials are state, not configuration (#3078
  farmd-credential-location). The unit template's token default, the
  quickstart mint example and helper (destination directory 700
  regardless of umask), the token and unit-template help, the user
  guide, operations, and the installer's closing note now name one
  location, `~/.local/state/farmd/credentials/` (directory 700, files
  600), never `~/.config`, which home directory sync is built to
  carry; the non-secret worker config stays there and the server
  identity was already in state. `.local/state` is named a convention,
  not a guarantee: credentials and server state must be verified
  local and excluded from sync, shared filesystems, and unchosen
  archives, and a synced or archived token is revoked and rotated,
  not moved. Nothing in code moves an existing token, installed units
  do not update themselves, and no doctor token warning was built —
  doctor knows no token path, for the reason the issue records.
- Governed `doctor` no longer creates the worker state it then makes
  unusable (#3079 farmd-doctor-state-permissions). The doctor layer
  creates an absent `state_dir` mode 700 before the mount probe and
  names an existing wider one `state-permissions` with a nonzero
  verdict, neither chmodding nor probing under it; `probe_ext4_image`
  itself gains no state-root requirement, so the test capability
  gates that probe under a shared scratch directory still run.
- The printed units' restart brake can trip (#3080
  farmd-unit-startlimit). `StartLimitIntervalSec` and `StartLimitBurst`
  moved from `[Service]`, where systemd ignored the interval (the
  burst is a legacy key still accepted there), to `[Unit]` in all
  three units at the same values (server and worker 10 in 60 s, tunnel
  unlimited), pinned by a structural test. Already-installed units
  keep the ignored keys and the old token path until re-rendered and
  `systemctl --user daemon-reload`ed; farmd installs and updates no
  unit itself.

## [0.10.0] - 2026-12-14

### Added

- A pinned fuse2fs, by absolute path, and the recipe that builds it
  (#3077 farmd-fuse-trunc-probe). Upstream fixed `O_TRUNC` in 1.47.3
  (`b022aca269a5`) and `O_APPEND|O_TRUNC` in 1.47.4 (`6c6ce2d0c3cb`,
  the latest tag when pinned), so the ranked first route exists: the
  optional strict-JSON `governor.fuse2fs_path` names the binary that
  mounts ext4 images — unset keeps `PATH` discovery, set must be
  absolute and a regular executable at config load and again at
  every mount, and a missing or unusable pin refuses by name with no
  `PATH` fallback, since `PATH` order found the lying stack. Doctor
  probes the pinned binary and prints the resolved path and a
  bounded five-second `-V`, both streams; the version is not a gate
  and the mount probe stays the sole authority, for `O_TRUNC` only.
  `mkfs.ext4` and fusermount stay the system's, and stale-mount
  recovery now needs fusermount alone rather than the whole tool
  set. `build-fuse2fs.sh`, installed in `share/farmd/`, builds
  exactly e2fsprogs 1.47.4 without root into
  `~/.local/lib/farmd/fuse2fs-1.47.4/` by default: a mandatory
  pinned tarball sha256 (re-verified against the release
  directory's autosigner-signed `sha256sums.asc`), the developer
  signature optional and operator-supplied because a script must
  not fetch its own trust root, libfuse 3 headers from pkg-config,
  `FUSE3_PREFIX`, or `FUSE3_CFLAGS`/`FUSE3_LIBS` with a named
  refusal otherwise and no packages downloaded, `--enable-fuse2fs
  --without-libarchive`, static ext2fs libraries, only the libraries
  and `misc/fuse2fs` built, and a prefix it did not build never
  overwritten. The governed suites take the same pin through
  `FARMD_TEST_FUSE2FS_PATH`. Proved on the measured host (system
  fuse2fs 1.47.1, libfuse 3.10.2): the recipe built 1.47.4 from the
  hash-pinned tarball with the developer signature verified and
  runtime-matching fuse3 headers extracted without root, doctor
  passed with the pin where the system stack still refused by name,
  the issue's semantics matrix passed (identity, both truncation
  shapes, `ftruncate`, rename, links, shared and private mmap,
  exec and strip, fsync and remount, ENOSPC, the container bind
  and a nested user namespace), and both governed suites ran full
  under `FARMD_GOVERNOR_REQUIRED=1` instead of skipping. Costs
  measured there, not hidden: the daemon holds about 36 MiB RSS
  inside the job's memory declaration (its 32 MB disk cache,
  against about 2 MiB for the old stack), and uncached FUSE I/O
  was far slower than the underlying btrfs (64 MiB random
  write-plus-fsync 8.55 s against 0.036 s; repeat reads are
  kernel-cached), so build time on a governed box is a per-box
  trial. No farm leg was run, and no suspect earlier build is
  cleared by any of this.

## [0.9.0] - 2026-12-14

### Changed

- A governed ext4-image mount must prove it honours `O_TRUNC`, or no
  job runs on it (#3077 farmd-fuse-trunc-probe). A measured stack
  (fuse2fs 1.47.1, libfuse 3.10.2) silently kept the tail when a file
  was reopened `O_TRUNC` and written smaller — real governed output
  carried stale bytes after a correct prefix — so after the
  mount-identity and sized-mount proofs, under a 10 s bound, farmd writes 100000 bytes to
  a uniquely named `O_EXCL` dotfile, fsyncs, reopens `O_TRUNC`, writes
  1000 different bytes, and requires that exact readback; the file is
  removed on every returning path, and any failure lazy-detaches and
  refuses `disk-quota-unenforceable` with the measured sizes, reported
  `could_not_run`. **Behaviour change:** a box whose FUSE stack lies
  now runs no governed jobs at all, where it once ran them wrongly,
  and its earlier governed builds are suspect however green. `doctor`
  mounts and probes one minimum-size image under `state_dir` instead
  of resolving binaries, so it says so up front and exits nonzero;
  only `O_TRUNC` is proved, not POSIX in general. Identity is proved
  too, because that stack answers an unknown mount option with exit
  0 and nothing mounted (`direct_io`, a libfuse 2 option it does not
  have, did exactly that, and a probe then "passed" on the plain
  directory): the mountpoint's device must change and `statfs` must
  say FUSE, or the mount refuses `not a fuse mount` — the sized check
  is only an upper bound and a small state filesystem would have
  passed unquota'd. No replacement is chosen and no fixed fuse2fs is
  claimed; the issue ranks establishing an upstream fix first, then
  administrator btrfs simple quotas on an explicit decision, then a
  vendored patch or another FUSE, with tmpfs rejected for merging the
  disk and memory caps and ungoverned the interim workaround.
  Governed tests skip by name where the probe refuses.

## [0.8.0] - 2026-12-14

### Changed

- HTCondor setup faults retry like the reference (#3068
  htcondor-setup-retry): a written `could_not_run` exits the wrapper 75
  and `max_retries = max_attempts - 1` (with `success_exit_code = 0`)
  restarts the same cluster, while a job that ran or aborted exits 0 and
  never retries. Every start consumes a generation (no free `refused`,
  no backoff, same node possible); held jobs stay operator-owned, and a
  missing farmd wrapper or one killed before answering holds rather
  than retries, where an early farmd wrapper error leaves the declared
  files and does retry. Intermediate reasons are kept, a stale spool
  result is `wrapper-result-missing` rather than `failed`, and a
  `periodic_remove` race past the max is `attempts-exhausted`.
  Fake-schedd tested only; HTCondor's own evaluation on a live pool is
  unverified (HTCONDOR.md gap 4). Submit adoption remains a gap.

## [0.7.1] - 2026-12-14

### Fixed

- A Podman service earns no device label (#3066
  farmd-device-profiles): under `CONTAINER_HOST` the probe snapshot
  opens nothing and withholds the `dev-kvm` label, and admission
  refuses a device job (`device-runtime-service-unproven`) without
  consuming an attempt, instead of `plan` burning a could-not-run per
  routed job; plain profiles still admit, and `plan` and `doctor`
  refuse it as before. A device-granting worker with empty
  `allowed_submitters` now refuses to load
  (`device-trusted-submitters-required`), replacing the guide's advice
  with enforcement.

## [0.7.0] - 2026-12-14

### Added

- Explicit device profiles, default empty (#3066
  farmd-device-profiles): a profile's `executor` may name
  `"devices": [{"path": "/dev/kvm", "access": "rw"}]`, the whole
  closed allowlist, on ungoverned rootless Podman at `network: "none"`
  only. The run differs from a default profile by exactly
  `--device=/dev/kvm:/dev/kvm:rw`; there is no privileged, capability,
  seccomp, or group field, and the sealed containers.conf override now
  empties settled `devices`, `volumes`, `privileged`, `annotations`,
  and `cgroup_conf` too. Host, Docker, oci-runner, egress/host network,
  governed, `CONTAINER_HOST`, and HTCondor refuse by name. The
  `dev-kvm` label is generated by a cached host probe that opens the
  device (never typed), admission and per-attempt preflight recheck it,
  and `doctor` reports the host open and its limit. Recorded live on
  one development host (`0666`, not the `0660 root:kvm` case): absent
  without the grant under a planted settled config, exactly KVM with
  it, `KVM_CREATE_VM` under `CapEff` 0; no standing worker or guest
  workload. **Breaking, manifest only:** profile schema v2 and
  `SANDBOX_VERSION` 2 carry devices, empty capabilities, and
  `runtime-default` seccomp unconditionally, so every profile
  fingerprint changes exactly once, empty grants included — the
  bump-and-invalidate-all choice, with no conditional encoding. No
  cache was wired to the manifest, so no live result was invalidated;
  device cacheability must be settled before cache wiring caches a
  device job. Default argv and `container.json` are byte-identical; an
  old farmd retains a device record as unparsable rather than
  mis-reaping it.

## [0.6.0] - 2026-12-14

### Changed

- **Breaking:** the HTCondor backend's `inventory` is required
  non-empty, with no discovery opt-out. A config that relied on an
  empty or absent list now refuses by name at load
  (`bad-config: inventory is empty`) for every backend-config verb,
  `health` included (the wrapper and `attrs` load a worker config,
  not this one); the submit requirement, ad filter, and worker claims no
  longer have an empty-list branch.
- A listed node whose collector ads do not all parse to one `Name`
  root (more than one root, or any missing or malformed `Name`) is
  dropped from the worker view and named in `queue`'s new
  always-present `ambiguous_nodes`, names only, instead of the
  largest ad winning. Ambiguity is never an error and never blocks a
  submit: while any listed node is ambiguous the static fit refusal
  is suspended outright, since the survivors alone cannot establish
  that nothing fits — so a job that fits nowhere queues, still
  bounded by the inventory requirement, instead of refusing by name.
  Health counts drop the node without naming it. Collector
  identity is self-asserted on the pinned HTCondor, so this is a
  filter, not authentication (HTCONDOR.md gap 6).
- The front door matches the measured proof: top help, the embedded
  quickstart and user guide, crate docs, and the farmd documents name
  the bounded 0.2.0 second-machine trial and its departures, a passive
  0.2.0 install with 38 jobs as reported and its breakdown
  unreconciled, one real validation step and the 182-job stress run,
  HTCondor's shipped demo versus scratch loopback runs, health as
  tests-only, the bundle cache without a speedup claim, save-by-tag
  image seeding, Rust 1.85 install guidance, and which forwarded
  socket a tunnel operator must unlink. That text changes no
  behaviour, wire, or state, and the 0.2.0 evidence was not rerun; it
  rides 0.6.0 rather than claiming the text-only 0.5.2 its source
  branch used, because 0.5.2 here is the exiting-window fix.
- OPERATIONS.md is the standing deployment runbook for the reference
  transport: systemd user units and linger, enrollment tokens, image
  seeding where an archive changes the manifest digest, whole-farm
  upgrade and rollback with no migration, the health poll and a named
  watcher, logs, disk quotas and the unwired image GC, failure
  recovery, and a passive-worker acceptance checklist. Documentation
  only, and unrun as written: no box has been stood up by it, so it
  claims no standing deployment, watcher, upgrade, or rejoin.

## [0.5.2] - 2026-12-14

### Fixed

- HTCondor reconcile no longer wedges on a poll in a start's ~2 s
  exiting window (running, `NumJobStarts` already incremented,
  `ExitCode` set -- the same ad a live next start presents). A
  running poll may open a phantom generation for the exiting box;
  the first ended-state poll (idle, held, removed, completed) now
  rolls attempts past the authoritative ended count back, and a
  record already wedged by the old mapping reopens on the real
  start instead of failing every later save.

## [0.5.1] - 2026-12-13

### Fixed

- HTCondor `NumJobStarts` counts ended starts, not the live generation:
  the fail-closed wrapper now derives the generation as the proven prior
  count plus one, so zero runs the first start while a missing, malformed,
  duplicate, or oversize `.job.ad` count (and a start past `max_attempts`)
  still runs nothing. The coordinator maps running/suspended to the live
  generation, ended states to the counted one, and output transfer never
  guesses upwards, keeping attempts monotonic.

## [0.5.0] - 2026-12-13

### Added

- Setup timings in every terminal reason whose input setup ran
  (`setup cache=... bytes=... fetch/hash/clone/checkout/verify` in ms, a
  bounded string suffix, no wire or record change) and an opt-in,
  default-off pull-worker bundle cache (`bundle_cache_bytes`, at most
  `disk_bytes`): `state_dir/bundles/<sha256>`, single-flight fetch,
  whole-file rehash on every hit, corrupt entries refetched, quota- and
  entry-bounded eviction skipping pinned entries, bypass to the attempt
  file, governed retention reserving the quota, and a doctor line.
  Plaintext bundles persist until evicted or purged; no checkout cache,
  no cache advertisement, no HTCondor or untrusted-tier cache. Guide
  names the timing leak and the same-uid limits.

## [0.4.0] - 2026-12-13

### Added

- Governed Podman `network: "none"` profiles: `--cgroups=split` inside
  the job cgroup (runtime, payload, and storage under the declaration,
  payload memory minus a 128 MiB runtime reserve, ext4-image `/work`,
  read-only in-box cgroup), both-custody cancel and successor reaping by
  recorded ID or name, and doctor split/reserve lines. Docker,
  `oci-runner`, `egress`/`host`, a `CONTAINER_HOST` service, and a Podman
  without split refuse by name. Gaps in USER_GUIDE.md.

## [0.3.0] - 2026-12-13

### Added

- `farmd health`: one bounded, read-only `farmd/health/v1` JSON snapshot
  for a tray poll on either backend (exit 0 ok, 2 degraded, 3 unavailable,
  1 usage), with named problems, a tray derivation, and the local governor
  from `--config` even while the server is down. The reference verb skips
  sweep and retention and counts expired leases at their effective state;
  HTCondor reads records as last reconciled plus one deadline-bounded
  `condor_status`. No doctor, probe, image presence, or mutating action.

## [0.2.0] - 2026-12-13

### Added

- HTCondor behind the one scheduler trait and client CLI
  (`--backend-config`), the execute-side profile wrapper, one-upload
  quarantine into a whole-object CAS, a loopback IDTOKENS demo with one
  real container job, and `install.sh`. Gaps in HTCONDOR.md.
- Have/want bundle upload on the reference wire: a stored SHA-256
  bundle the submitter already owns is not sent again (the server
  re-proves the hash; missing or corrupt falls back to full bytes).
  Bundled `container-demo.sh` and `bundle-demo.sh`, installed beside
  `demo.sh`.
- `farmd --version` names the source commit (and a dirty tracked tree)
  when the build named one; `install.sh` pins its target directory and
  host triple, installs the docs and license beside the demos, and
  keeps one `farmd.prev`; `demo.sh` refuses a reused directory and
  prints the worker split without guaranteeing it.

## [0.1.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
