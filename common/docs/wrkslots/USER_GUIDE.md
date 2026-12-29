# wrkslots user guide

## How to invoke wrkslots

Invoke wrkslots through the tracked `bin/wrkslots` dispatcher entry from the source checkout,
or an installed `wrkslots` console command — never `python3 -m wrkslots`. On hosts where
`python3` is the fbpython launcher, the launcher forks the real interpreter as its child and
waits for it with SIGTERM caught: a supervisor that signals the process it started (`timeout`,
systemd) signals only the launcher, never the interpreter doing the work, so a run whose
worker has finished or died can linger indefinitely and shrug off SIGTERM. The dispatcher
resolves the host's real interpreter once and execs it directly, so the long-running process
is the interpreter itself and signals reach it.

Wrap long reads with a kill-after backstop so even a genuinely stuck read cannot outlive its
supervisor: `timeout --kill-after=15 300 bin/wrkslots status`. Read-only scans are already
bounded (`--scan-timeout`, default 180s; lock waits bounded by `--wait-lock`, default 30s), so a
status that outlives a few minutes is wedged outside wrkslots' own waits — check whether its
process is a launcher (`/proc/<pid>/exe` naming `fbpython`) whose worker is already defunct.

## What a slot contains

A slot is an append-only history plus a directory of linked Git worktrees. An `agent` slot holds
authored work and must be salvaged before reclaim. A `validate` slot is disposable by construction;
its logs and result records must live outside the checkout, so reclaim does not salvage it.

Use `worktrees/slots/<slot>/` for live agent slots and `worktrees/validate/<slot>/` for validation
slots. New-slot source repositories stay outside both directories. The recovery-only path may name
an existing source worktree inside managed storage solely to prove a stranded checkout's Git common
directory; it does not make that path valid for provisioning. `ACTIVE.*` and `ARCHIVED.*` are
readable compatibility views derived from `EVENTS.*`; do not edit any of them or a journal by hand.
If a create journal file is gone while the append-only history still names it (for example after
a hand repair moved it aside), do not recreate it by hand: run
`wrkslots recover --slot SLOT --abort-create --coordinator-pid <coordinator-pid>` to make that
interrupted create terminal from the recorded history, which removes its unchanged provisional
worktrees and branches and leaves no registry row; later creates then classify cleanly again.

Each checkout record carries its source repository, branch, starting commit, configured remote,
remote identity, landed ref, current commit, and remote containment evidence. Each slot records its
type, task and purpose, owner process identity, coordinator history, heartbeat time, and time-to-live.

## Normal lifecycle

1. `init` creates configuration, an empty machine history, the managed directories, and a
   project-local command symlink. It records the project command that distinguishes dead, alive,
   and unverifiable owners.
2. The coordinator assigns the slot. The coordinator or assigned agent runs
   `create --slot-type agent --coordinator-authorized` for authored work, or
   `create --slot-type validate --coordinator-authorized` for disposable validation. An assigned
   agent supplies its own `--owner-pid`. The flag is a reminder and recorded provenance, not a
   permission boundary between same-user processes.
3. The exact owner runs `heartbeat` to renew the slot while work continues.
4. An owner that has clean work may run `finish` to record validation and continuation
   evidence. Finish accounts for every commit on the slot's branches and nested worktrees:
   landed (exact SHA or same patch-id on the landed ref), open (published to a remote-tracking
   ref), or unaccounted, printing the counts and any unaccounted SHAs. It refuses while anything
   is unaccounted unless `--discard-unaccounted` bundles the discarded history into the local
   salvage archive and records the SHAs in the handoff. Gitignored files outside the
   regenerable caches (Git checkouts only) refuse finish unless `--archive-ignored` keeps
   them in a verified tar in the salvage archive or `--discard-ignored` records them as
   discarded; either way the handoff records a bounded summary of every such file
   (count, total bytes, disposition counts and a manifest digest, with at most 64
   files listed inline; the full per-file list, each with its size and SHA-256,
   lives in a manifest receipt beside the salvage archive), and `remove` later
   enforces that exact record through the manifest (a changed file refuses removal). Tracked or
   untracked non-ignored work always refuses finish. Untracked or ignored output the
   create hooks made is not dirty work: create records it (paths in submodule checkouts
   included; large trees by fingerprint, not per-file hashes), finish tolerates it while
   unchanged, and `provisioned_allowlist` covers output with no snapshot; a changed or
   deleted provisioned path refuses with its recorded state and how to restore it. A departed owner
   is not required to return: later reclaim can salvage from the recorded checkout state.
5. Any later participant may run `remove`. Reclaim proceeds only when the heartbeat time-to-live is
   expired, the row's liveness authority reports dead (the registered running command for an agent
   slot, the validation run's own evidence for a validation slot; see "Time-to-live and process
   evidence"), the exact owner process identity is dead, and process, mount, Git, and path checks
   agree. Unknown evidence refuses; it is not treated as
   free. `--validate-complete` lets the exact live owner remove its completed validation slot, or
   lets a later participant remove it after proven owner death without waiting out the heartbeat.
   When the owner and the coordinator run in separate lineages, the owner invokes the removal
   itself:

   ```sh
   wrkslots remove SLOT --validate-complete \
     --coordinator-pid <live-current-coordinator-pid> \
     --owner-pid <recorded-owner-pid-in-the-invoking-ancestry> \
     --expected-generation N
   ```

   `--coordinator-pid` isn't optional there, and the coordinator it names must still be live.
   What `--owner-pid` changes is the ancestry requirement (create's self-binding rule): the owner
   proves itself from the invoking lineage, while the coordinator is recorded by identity and
   generation-rechecked under the locks, without an ancestry requirement. Dropping `--owner-pid`
   gets the ordinary coordinator-ancestry refusal, so anything wrapping `remove` has to forward
   the flag. The owner comparison is by process generation (pid, start ticks, boot, and host), so
   an owner that only moved between cgroups still proves its slot (#3141). A `--owner-pid` naming
   anyone but the recorded owner refuses. `recover --coordinator-pid P --owner-pid O --slot SLOT`
   resumes that slot's finish journal under the same owner proof.
   Process-use, path, and Git checks still run. A newly started validation removal first records an
   identity-bound private seal, releases the registry locks for both bounded process censuses, then
   reacquires the locks and revalidates the exact seal, finish journal, owner, and ACTIVE row before deletion.
   Heartbeats, handoff finishes, and creates for provably disjoint slots can proceed during either
   census; operations on the sealed slot refuse. The short Git and registry mutation phase remains
   serialized.
6. An agent slot whose recorded owner is still alive may be released only with that owner's
   consent, expressed as a handoff. `remove` accepts it when all of these hold: the removal is
   `--coordinator-authorized` with a live coordinator; the heartbeat time-to-live has expired
   (`--validate-complete` is not a shortcut); the current slot generation has a completed
   `write-handoff` whose recorded writer is exactly the recorded owner process identity, so a reused
   PID or a handoff from an earlier generation does not qualify; and the coordinator has read that
   handoff with `read-handoff`. Every other check still runs: slot contents, uncommitted handoffs,
   the census of live processes whose working directory, open files, executable, or mappings are
   inside the checkout, and salvage before deletion. Only the comparison against the recorded
   owner's cgroup is skipped, because the consenting owner is still alive there by definition. Each
   missing condition is named in the refusal. The accepted basis is recorded in the event log as an
   `owner-consented-release-recorded` active-state event with `owner_state: live`,
   `basis: owner-consented-handoff`, and the handoff path and SHA-256 digest. A handoff is also how
   an owner leaves resumption notes, so reading one does not by itself mean the owner released the
   slot: run `remove` only for a slot whose owner said it is done with it. `retire-pending` applies
   this release only when given `--include-owner-consented`; without that flag a scheduled batch
   never attempts a live-owner slot (it reports each one retained with the reason `recorded owner
   is alive`) even when it passes `--coordinator-authorized`. An interrupted
   owner-consented removal must be finished by a `recover` from a `wrkslots` version that has this
   release. An older version refuses because the owner is still alive, and until a newer `recover`
   runs or the owner exits, the interrupted removal's journal blocks every other mutation.
7. A live owner that is done with an agent slot can give it back itself, without exiting, by
   running `release` after `write-handoff`. See "Giving a slot back while the owner keeps running"
   below. The release replaces only the owner-exit, registered-liveness, and time-to-live
   conditions of `remove`; the handoff read, the process-use census, salvage, and holds still apply.
8. An agent slot whose agent the registered running command has never recorded (a slot made for an
   in-process subagent, or held under a placeholder name) cannot be reported dead by that command
   once its owner has died. The coordinator may then attest that the agent stopped:
   `remove SLOT --coordinator-authorized --attest-agent-stopped AGENT --attest-note TEXT`. See
   "Removing a slot whose agent was never registered" below. The attestation replaces only the
   command's "dead"; the owner must still be proven dead, the time-to-live expired, and every other
   check still runs.
9. A slot recorded before that refusal existed, under a name the session tooling cannot use and in
   which no agent was ever started (no owner recorded now or ever for its generation), has one
   documented way out once its time-to-live has expired: the coordinator attests that no agent was
   ever started in it with `--attest-agent-never-started`. See the end of "Removing a slot whose
   agent was never registered" below. Every other check still runs.
10. Before removing an agent slot, `remove` publishes unpushed commits and tracked and ordinary
   untracked files outside configured regenerable cache paths to the recorded remote. It never
   uploads gitignored content. Gitignored files outside those caches refuse removal unless
   `--archive-ignored` keeps them in a verified tar in the salvage archive or
   `--discard-ignored` deletes them explicitly; the salvage receipt lists them either way. A
   disposition `finish` already recorded in the handoff stands without a remove flag (an
   opposite flag refuses), and the files must still match it exactly. It
   records and rechecks the exact remote ref and commit before
   deletion. A validate slot skips this step: validate checkouts are throwaway run checkouts,
   deleted only behind a terminal run record and removal proof, so the ignored-file refusal
   above does not apply to them (their retained and ownerless recovery still preserves ignored
   residue outside `reclaimable_ignored_paths`).
11. `recover` lets any later participant complete an interrupted create or removal from the durable
   history. It is not tied to the participant that began the operation.

Run `wrkslots quickstart` for copyable commands and `wrkslots COMMAND --help` for exact effects and
inputs.

## Configuration file

`init` writes `.wrkslots.yml` at the project root as literate YAML: a header saying what the file
is, and a comment above every key explaining it, including the `sandbox` and `image` sections.
Optional keys that are absent keep their documented meaning, and the file ends with a list of
them.

The reader accepts a strict YAML subset and refuses anything else with the file and line:

- accepted: full-line and trailing comments, block mappings nested by space indentation, block
  sequences (of scalars, of one-line flow collections, and of mappings), one-line flow sequences
  and mappings (`[a, b]`, `{}`), `null`/`~`, `true`/`false`, integers, floats, double-quoted
  strings with JSON escapes, single-quoted strings, and one-line plain strings;
- refused: tab indentation, anchors, aliases, tags, directives, block scalars (`|`, `>`),
  multi-line plain or flow values, complex keys, several documents, and duplicate keys.

`yes` and `no` are strings, as in YAML 1.2, so `protect_system: yes` is refused rather than read as
true. A file whose first non-blank character is `{` is JSON, the format projects created before
YAML support use. Every command reads both formats through one loader, with the same strict key
validation.

Commands that rewrite the file (`init --repair`, `sandbox write-defaults`, `image set-default`,
`config convert`) keep its format: a JSON file stays JSON, and a YAML file is rewritten in the
canonical literate form. **Hand-written comments are not kept.** The previous bytes are saved to
`.wrkslots.yml.bak` first. Convert an existing project, or regenerate the comments after an upgrade,
with:

```sh
wrkslots config convert --to yaml      # or: --to json
```

`init --config-format json` still creates a JSON file.

### New keys and older readers

Every reader checks the top-level keys exactly: a key it does not know refuses the file, even for
read-only `status`, so a misspelt key is never silently ignored. When several checkouts of
different ages read one shared file, two keys let a new key roll out without upgrading every
reader first:

- `ignorable_keys`: the optional keys a reader that does not know them may ignore. Such a reader
  drops the key, prints one warning naming it and its own version, and goes on; a key that is
  not listed still refuses. List a new key here when it only adds behaviour, such as `identity`.
- `min_wrkslots_version`: the oldest wrkslots (`MAJOR.MINOR.PATCH`, as `wrkslots --version`
  prints it) that may read the file. Raise it when the file relies on a key for correctness, so
  that ignoring the key would be wrong. An older reader then refuses, naming both versions. It is
  checked before the keys, so it names the version even when the file also has keys that reader
  does not know.

```yaml
min_wrkslots_version: 0.7.0
ignorable_keys: [identity]
identity: {name: Slot Bot, email: slot-bot@example.invalid}
```

Both keys are understood from wrkslots 0.7.0 on. A reader older than that refuses either of them
like any other unknown key, so start using them only once every reader of the file is 0.7.0 or
later. From then on, an additive key needs only an `ignorable_keys` entry, and a correctness key
needs a `min_wrkslots_version` raised to the release that introduced it. `init --repair` keeps
listed keys it does not know as they are.

State records follow the same idea one level down. Loading or replaying history keeps every
record, preserving keys a newer writer added (with one warning); read-only commands proceed.
Only `remove` or `finish` of the slot whose record carries such keys refuses, with a
`NEWER WRITER` message naming the slot and the fields — never `invalid fields`, which means
corruption. Fields in the active record and the event log are permanent (replay revalidates
them forever); fields only inside a journal file are transient (they matter only while that
journal exists, and journal copies embedded in progress events are not deep-validated). Two
project keys gate what writers may emit: `reader_floor` (oldest record schema level readers
must keep reading, default 1) and `writer_ceiling` (highest level writers may emit). Raise
them together, deliberately, with `init --repair`, once every reader understands the new
level. A writer never satisfies the ceiling with a less safe older form: handoff ignored-file
accounting above the ceiling refuses the finish, the seal filesystem id is simply omitted
(readers fall back to the configured anchor, as older journals always did), and a finish
journal keeps its containment list inline instead of referencing a sidecar file.
`wrkslots doctor` reports the floor, the ceiling, and every record carrying newer fields.

### The machine name

State files are sharded by machine (`ACTIVE.<machine>.json`). `init` writes the short host name
as `machine:`, but a project that tracks `.wrkslots.yml` shares that one name with every host.
Drop the key, or set `machine: auto`, and each host resolves its own short host name at load
instead. Precedence is unchanged: `--machine`, then `WRKSLOTS_MACHINE`, then the configured
value (absent or `auto` meaning the host name). When the name came from the host, `doctor` says
so (`machine: <name> (host name; ...)`). An explicit value behaves exactly as before.

### Host-scoped sections

Most of the file means the same thing on every host, but a storage choice may not: the
`worktrees_image` section names an image file that exists on one host, while the file itself is
usually tracked and read wherever the project is checked out. Its optional `machines` list scopes
the whole section to the named hosts (the same machine identity the configuration records):

```yaml
worktrees_image: {path: worktrees.img, size_bytes: 1099511627776, machines: [image-host]}
```

On a host not listed, every command behaves exactly as if the section were absent: no mount is
attempted at load, slot creation uses the ordinary representation, and `doctor` says the section
was skipped and why. On a listed host nothing changes. A malformed `machines` list refuses on
every host, so a typo cannot silently widen or narrow the scope.

### A host override file

A tracked file can still need a few values that are true on one host only. Those belong in an
untracked `.wrkslots.local.yml` beside it (add that name to the project's `.gitignore`), never in
uncommitted hunks of the tracked file that a pull or checkout can lose. The tracked file holds the
shared defaults, and the host file deep-merges over it at load:

```yaml
machine: image-host
eden_host_cap: 9
eden_mount_root: /scratch/me/eden-mounts
sandbox:
  limits:
    slot_cpu_quotas: [{slot_prefix: wide, cpu_quota: 1600%}]
worktrees_image: {machines: [image-host]}
```

Only `eden_host_cap`, `eden_mount_root`, `machine`, `sandbox.limits.slot_cpu_quotas`, and
`worktrees_image.machines` may differ per host. A shared key or a typo refuses by dotted name, so a
host file can never quietly relocate the registry, change a remote, or widen what a box may write.
Mappings on the way to an allowlisted key merge, so tracked sandbox limits and image fields stand;
the allowlisted value itself replaces, lists included. The merged document then takes the ordinary
validation whole. The image section itself stays tracked: the host file names only the hosts it
applies on, and a host list with no tracked section refuses. `--machine` and `WRKSLOTS_MACHINE`
still win over the host file, as over the tracked one. With no host file, every command behaves
exactly as before.

Untracked is enforced, not merely advised. When the file is present, each load asks the Git index
at the project root, and a committed, staged, intent-to-add or unmerged override refuses, because
it would take effect on every host; `git rm --cached .wrkslots.local.yml` releases it at once,
before that removal is committed. No repository is nothing tracking it, and a Git that cannot
answer refuses rather than trusting the file. It must be a regular file: a symlink, FIFO or other
special file refuses instead of hanging a load. No owner or mode is checked, deliberately — the
file is trusted exactly as the broader tracked file beside it, whose directory a writer already
controls — so keep its permissions no wider than that file's.

An older wrkslots would ignore the file outright, so the tracked file beside one must name
`min_wrkslots_version: 0.13.0` or later, the version that first reads it; upgrade every reader
sharing the registry first, and an older reader then refuses by version instead of acting on the
shared defaults. `status` and
`doctor` name the override file and the keys it set (`local_override` in JSON, one
`local-override:` line otherwise), and no command writes an override value into the tracked file:
`config convert` and the other configuration writers rewrite the tracked document they read raw.
The mutation coherence hash covers both files, so an override that appears, vanishes, or changes
while a command queues refuses like any other configuration change.

### A validation root outside the project

`validate_root` (wrkslots 0.11.0, #2698 wrkslots-configurable-validate-root) puts every new
validation slot at `<validate_root>/<slot>/checkout`, on whatever filesystem validation storage
belongs on, instead of `<managed worktrees root>/validate`. Only slot storage moves: the registry,
control state and create journals stay under the project, agent slots are untouched, and with the
key absent every path is exactly as before.

```yaml
min_wrkslots_version: 0.11.0
validate_root: /scratch/me/project-validate
```

Upgrade every reader sharing the registry **before** setting the key. Setting it requires
`min_wrkslots_version` 0.11.0 or later, so an older reader refuses by version at load instead of
bricking on the first absolute scratch row. The root must be a canonical absolute path outside the
project, must not resolve through a symlink, contain the project, its state or the home directory,
or overlap the Eden mount root, and it cannot combine with an applicable `worktrees_image` (that
combination refuses first, before any Eden diagnosis; in-image Eden mounts without `validate_root`
are unchanged). A `kache_store` may not be the validation root or an ancestor of it, because the
whole store is bound writable into every box; `build_cache_root` keeps its unguarded meaning,
because only one slot's own subdirectory is ever used.

Each validate row records its root. A row created before the key was set carries no field and keeps
resolving under the in-project validation directory, so the key can be set while those
validations still run; archives likewise decode under their recorded root and never pin the configuration. Unsetting or changing
`validate_root` while an active row references another root refuses by name in both editions,
including `slot-blockers` — restore the named root, or retire those rows first. An interrupted
create finishes under the root its journal's destinations name, and changing or unsetting the key
over a scratch journal refuses by name. Create accepts a
pre-created slot root only when it is an empty, caller-owned, tight-mode directory on the root's own
filesystem, and a consumer-owned `cargo-home` child is never a storage finding and never blocks
removal; ownerless cargo-home recovery judges the scratch home by the ordinary rules (a trusted
sticky parent first, else a caller-owned exactly-0700 home with non-shared ancestors), so a private
slot root alone does not make a non-private cargo home removable.

A per-slot disk image has no composition with the root: image state stays in the project control
directory, while the root is meant to be another filesystem, so `create` of a validate slot with
the image representation (flagged or configured) and `image convert` in either direction for a row
recorded under the root refuse by name — `validate_root cannot combine with a per-slot image; no
composition is defined` — before any journal or mutation. A validate row that records no root,
and agent slots keep their images; any other conversion whose slot parent and image tree are
on different filesystems or mounts likewise refuses before mutating, rather than failing its closing
rename. The disk floors judge the filesystem a new slot will live on, so a validate create under the
root is refused or admitted by that filesystem's free space, not the project's (audit's disk row
still reports the project), and a project-scope coordinator box can write the root as well as the
project. Keep `min_wrkslots_version` in place for as long as any scratch row or archive entry
exists, even after dropping `validate_root`: dropping both re-exposes older readers to the recorded
`validate_root` field in permanent archive and event rows.

## Coordinator assignment and creation

An agent name must be one the session tooling can register: a lowercase letter, then lowercase
letters, digits or hyphens, 32 characters at most, and never the reserved name `archive`.
`create`, `adopt`, `transfer-owner`, `register`, and live `import-existing` refuse any other
`--agent` value, because the liveness probe could never report such an agent alive or dead and a
slot recorded under it could never be proven free. The one deliberate exception is
`import-existing --from-state-file`, which records the state file's agent verbatim to preserve
the row it describes; such a slot keeps whatever removal paths its evidence allows.

`create`, `register`, and `import-existing --apply` require both `--slot-type` and
`--coordinator-authorized`. Omitting either refuses before any worktree or lifecycle record changes
and tells the caller to ask the coordinator. This prevents accidental self-allocation; it does not
pretend that same-user processes have different operating-system permissions.

An assigned agent can run `create` with `--owner-pid` naming itself or an ancestor of the command.
Its live `--coordinator-pid` may run separately, including in another terminal pane; process
ancestry is not evidence of that assignment. The explicit flag records the assignment, while
the owner ancestry check prevents the agent from binding an unrelated process as owner.

Choose an owner process whose lifetime represents that one assigned agent. A shared multiplexing
supervisor, coordinator, or application server may be an ancestor of every worker command, but it
cannot identify which logical agent is alive; binding several agent names to that PID leaves every
row live until the shared process exits and defeats per-agent liveness and reclaim. Separate
coordinator and owner processes must be visible in the same Linux PID namespace so their `/proc`
identities can be read and rechecked.

The coordinator can instead invoke `create` to bind another live child owner. That path requires
the coordinator to be in the command's ancestry and the owner to descend from the coordinator.
Omitting `--owner-pid` also requires an invoking coordinator; the owner then immediately runs
`adopt` itself. Both exact process identities are checked after acquiring the mutation lock and
again before publishing the row. If either identity changes during provisioning, creation
refuses publication and retains the recovery journal.

When the owner runs in a dedicated transient systemd scope, `create`, `register`, `adopt`, and the
live form of `import-existing` can record that stronger boundary. Pass both
`--task-scope-unit UNIT.scope` and `--task-scope-invocation-id HEX32`, or neither. The owner PID is
required, its recorded cgroup path must lie under the invoking user's systemd manager
(`/user.slice/user-$UID.slice/user@$UID.service/`), every path component between the manager and the
scope must be a `.slice` (a scope inside another unit's delegated subtree is refused), the path must
end in that exact scope unit, and `HEX32` is the lowercase 32-hex `InvocationID` reported by
systemd. When the arguments are parsed and again immediately before publishing the row, wrkslots
reads `/run/user/$UID/systemd/units/invocation:UNIT.scope` without following a replacement and
requires its stable symlink target to equal `HEX32`. It then records the scope unit, invocation ID,
cgroup path, boot ID, and owner PID/start-time generation together. If a crash leaves a create or
live import journal, recovery repeats this link check immediately before it would publish the ACTIVE
row, and create recovery also checks it before provisioning any worktree or running hooks; a
missing, replaced, or retargeted link refuses publication and leaves the journal for inspection.
When the scope has really ended, discard the unpublished operation instead:
`recover --slot SLOT --abort-create` removes a create's unchanged provisional worktrees, and
`recover --abort-import` discards an import journal, which never changed any files. An abort also
removes initialized submodules, so each must be clean at its recorded commit; a submodule's local
branch may point elsewhere only when its remote-tracking refs already hold every commit on it, as
the default branch `git clone` makes does. Any other branch refuses the abort and is named. For
example, after placing the owner inside `agent-slot01.scope`:

```sh
TASK_SCOPE_UNIT=agent-slot01.scope
TASK_SCOPE_INVOCATION_ID="$(systemctl --user show \
  --property=InvocationID --value "$TASK_SCOPE_UNIT")"
wrkslots create slot01 --slot-type agent --coordinator-authorized \
  --agent codex-1 --task task-123 --purpose "fix parser" \
  --coordinator-pid "$COORDINATOR_PID" --owner-pid "$OWNER_PID" \
  --task-scope-unit "$TASK_SCOPE_UNIT" \
  --task-scope-invocation-id "$TASK_SCOPE_INVOCATION_ID" \
  --repo product=product --branch product=codex/fix-parser
```

These options describe a live scope; they do not apply to a `--from-state-file` import. The
`wrkslotsd` shadow observer accepts the recorded identity only as a captured claim: it does not reread
`/proc/<pid>/stat`, the current boot ID, the systemd invocation link, or cgroup existence at
evaluation/read time, and it has no fresh repository/task/owner/attempt-bound TaskGraph claim input.
It therefore classifies every otherwise unblocked row as `UNKNOWN`; rows without task-scope identity
remain readable and are also `UNKNOWN`. `wrkslotsd plan` is diagnostic and
cannot authorize automatic reclaim. Its `--config` input is a separate shadow-policy document, not
`.wrkslots.yml`; Python remains authoritative for registry-dependent path/layout/landed-ref checks,
Git-registration discovery, and initialized nested-repository inspection.
An append-only interrupted operation remains visible as a `BLOCKED` decision even when no ACTIVE
row was ever published; unavailable generation, active-record digest, and heartbeat fields are
reported as null instead of being invented. A plain rebuild without `--config`/`--evidence` also
reports this blocker and adds `POLICY_INPUTS_MISSING`. Once an index holds policy evidence, a plain
rebuild of that index is refused rather than discarding the evidence; delete the disposable index
file first to rebuild it without policy inputs.

`--coordinator-authorized` on `remove` and `read-handoff` is optional provenance when the recorded
owner is dead. It is required for an owner-consented release of an agent slot whose recorded owner
is still alive (step 6 above), and when `recover` starts a new cleanup for an unregistered
validation path, because that operation has no ACTIVE row naming who allocated it. Resuming the
durable journal does not require the original flag or coordinator; otherwise a departed coordinator
could strand an interrupted cleanup.

`status` always returns the complete readable roster and reports each observable directory or
Git-registration disagreement as a typed inconsistency. Git registrations are observable only for
source repositories named by readable rows; config does not contain a repository inventory.
`create --repo` supplies the requested repositories, so create also reports unrelated managed-root
registrations it discovers there. `create` refuses an overlap with the requested name, slot
path, checkout path, or Git registration. The exact selected source worktree is the sole ancestor
exception when it contains the configured managed root. Create may proceed at a distinct target
while printing every unrelated inconsistency it retained. `read-handoff` validates the complete
authoritative history and the requested slot's record, directory, and Git worktrees, but unrelated
storage drift cannot withhold that slot's handoff. When importing a snapshot with no event log, it
first records the structurally validated snapshot without resolving unrelated repositories, after
separately validating the requested slot's repository and worktree. It records no change to unrelated
rows. Other
lifecycle mutations refuse by default if either managed directory contains a worktree without an
active wrkslots record. During a deliberate migration,
put the global `--allow-existing-unregistered-worktrees` flag before such a command. The requested
operation then touches only registered slots and prints how many unregistered directories it
retained. It never uses that flag as permission to inspect, select, or remove one of them. Run
`wrkslots audit --format json` and import each live slot only after verifying its process evidence.

`wrkslots audit --gate` is the lifecycle-read-only coordinator reminder. It exits 1 for reclaimable,
interrupted, or unregistered slots; exits 2 when an expired slot cannot be classified because
evidence is unavailable; and exits 0 only when neither condition exists. The output names the
affected slots and the next command. It never converts an unknown result into permission to remove.

Each row has one verdict, the same in the JSON `verdict` field and on the text line (#1107). A row
the gate counts in `unknown_slots` (an expired slot whose owner or liveness evidence is unavailable,
whose process census failed, or whose cache census found something it could not settle, with no
live lane proven) reads `UNKNOWN` in both, not `BLOCKED`; a slot whose name is also an attention
slot keeps its own verdict.

The process census tolerates a busy host (#1102). A process that exits while the census reads it
cannot be using a slot, so it is dropped rather than failing the census. A process that starts
after the census listed `/proc` is still seen: the census lists `/proc` again and reads every
process it has not read, until a listing adds nothing that could use a slot. A process whose main
thread has exited (with `pthread_exit`) while its other threads still run is live: its threads
keep its working directory, open files and mappings, so the census reads each one at
`/proc/PID/task/TID` and names it in the reason as `thread TID of process PID (whose main thread
has exited)`. If such a thread then executes a new program, which takes over its process's PID,
the census reads that program under the PID. A file that a running process closes while the census
walks its descriptors is gone: the census reads that process again, at most twice, and then accepts
that the descriptor is gone.
The census still refuses (the row reads `UNKNOWN`) when its time budget runs out, when it lists
`/proc` 64 times without closing, or when other evidence changes three times in a row.

Only names a slot can have (`NAME_RE`: a letter or digit, then up to 63 letters, digits, `.`, `_`
or `-`) are slot candidates (#1113). A directory in a slots root under any other name, such as
`.pytest_cache`, `_scratch` or a removal's `.<slot>.fenced.*` tree, is never reported as an
unregistered slot. Audit lists each one once instead: JSON `non_slot_entries` (`slot_type`,
`name`, `path`, and `bytes`, allocated bytes without following symlinks or crossing devices, or
null past 100000 entries), and in text a section headed `non-slot entries in the slots root`.

Audit also prices Eden redirection output, and it only reports what it finds (#3487
antlir-output-routing). The JSON payload always carries `redirection_output` beside
`redirection_output_gap`, and the text form prints a `redirection output` section when rows exist or
the gap on its own line. Verdicts, gate state and exit codes don't change, because a census can't
grant removal authority. The census is generic: it covers every recorded redirection except
`buck-out`, which `clean-caches` already reaches, so a build tool's layer directory is a configured
instance rather than a name in the code. A slot box censuses nothing, since its mounts are private
to it; it publishes no rows and a gap that says to run audit outside the box or from a coordinator
box. The same top-level shape covers a needed host mount table that can't be read or parsed, because
partial rows from no table would imply searches that never ran, and a census that couldn't use
mounts doesn't read the table at all. Mounts otherwise come from the host
table, and only the mounts path lookup reaches count, judged by parent ids so a fresh mount above an
older one hides it rather than pricing a target on storage nobody can see.

Rows keep what the evidence proves apart from what it only suggests. Ownership comes from the slot
record plus `.eden-state/wrkslots-redirections.json` and the roots removal itself proves: a provable
target is a real directory strictly below the slot or its buck-out root, with no `..` component and
no symlink component below that root, so cargo, the build-cache root and the roots themselves stay
outside, and a record with no surviving Eden checkout still censuses its recorded targets. Whether
the redirection is still live is a separate fact in `derived_state` (`live`, `absent`, `mismatch`,
`unchecked`, or null where there's nothing to judge), and it never gates bytes, since a bind that's
gone after a reboot doesn't erase output the record proves the slot owns. The census judges a bind
from the host table alone and never stats its derived path; it judges a symlink locally only in the
proven host namespace, and a link at or under a known checkout or a fuse mount stays `unchecked`. An
inferred row is a visible mount under a known Eden checkout that no record claims, fuse and pseudo
filesystems aside, which is the residue a tool leaves when it adds a redirection during a build. The
unattributed rows claim only what the census actually searches: redirection mounts below a checkout
place under the Eden mount root, and recorded or `*-target` directories inside unregistered slot
directories, with a recorded target required to exist as a real directory strictly below its own
directory, outside `checkout` and `.eden-state`, so an unregistered record can't name `/etc` or a
missing path into the registry's residue.

That search isn't the whole residue picture. The census doesn't inventory host scratch for removed
checkouts, removed per-slot build caches, unmounted mount-root leftovers, fenced removal trees
(audit's `non_slot_entries` lists those without claiming redirection output inside them), orphan
image subvolumes, or unrecorded targets in registered slots. Under `--all-machines` the census still
uses the local registered set, so a foreign record can't hide a local directory. Inferred and
unattributed rows carry path and pool alone, with null bytes, because wrkslots can't prove they're
regenerable output of a slot it owns.

Nothing in a provable row adds up to a chargeable total or to what deleting the target returns, and
the row publishes no summed qgroup total for a consumer to mistake for one.
`ordinary_allocated_bytes` counts ordinary files by allocated blocks, hardlinks once per name, and
that number ignores compression and reflinks. The walk stops at each btrfs subvolume root instead of
refusing it as a device crossing, and `subvolumes` lists each subvolume on its own, nested ones
included through `btrfs subvolume list`, with its root id and qgroup `referenced_bytes` and
`exclusive_bytes`. Leaf exclusive bytes miss extents shared between subvolumes inside the target, so
layers that reflink each other return more together than their exclusive bytes sum to, and
`target_is_subvolume` names the case where the target's own qgroup already covers its ordinary
files. Per-subvolume exclusive bytes are evidence rather than a prediction; #3485
backed-production-admission gets no chargeable total from this census, and a whole-target return
still needs set-aware accounting, such as a containing qgroup or set numbers from the filesystem,
with ordinary files given their own physical story. Each row names its pool by source, filesystem,
device and UUID where the evidence proves them, and a btrfs pool also carries `quota_mode` (`none`,
`simple`, `full`, or null when sysfs doesn't say) beside `quota_inconsistent`. When quotas are off,
the mode is unknown, the accounting is inconsistent, or sysfs doesn't say whether it's consistent,
the census doesn't price qgroups at all, and a row with subvolumes says why, since a command failure
must never teach it that quotas are off. Simple quotas deserve a reader's caution beside that, because
they charge a shared extent to whichever subvolume allocated it first, so exclusive bytes under them
are weaker evidence than the same bytes under full quotas.

Completeness and overlap are fields rather than prose a consumer has to guess at.
`subvolume_list_complete` is true only where a complete walk or a subvolume list understood whole
supports it, and null where nothing was measured; a list entry outside the computed prefix, a
duplicate, or an unparsable line makes the list incomplete, and a mount point inside the target
forces false with null ordinary bytes whatever the list says, because a same-filesystem list can't
speak for a different filesystem planted inside. Targets that are identical or nested after
resolution, the same device and inode under different paths included, all lose their bytes and set
`overlaps_other_provable_target`, since neither of them is the honest one. A gap is a named gap with
the numbers it touches null, never a zero that would read as nothing to reclaim: an unreadable tree,
no covering mount in the host table, a missing qgroup read, a broken or over-cap record, and a spent
share each say so on the row.

Identity rides with the row, because bytes without the snapshot they came from aren't safe to act
on. A row carries `generation` and `record_sha256` where a record owns it,
`redirection_record_sha256` for the bounded record bytes the census actually read, and `measured_at`
in UTC, measurement start for a measured provable row and discovery time otherwise; a proven target
also carries `resolved_path` beside the recorded path. The census describes the snapshot audit
originally took, so late-appearing slots gain no census rows. Stale-snapshot revalidation judges
each row on its own: a row whose record, journal, or seal identity changed, whose
redirection-record digest changed on a bounded reread, or whose unregistered directory left the
on-disk set keeps its identity and `measured_at` but loses its bytes, subvolumes, and list
completeness, and any snapshot change marks an unclaimed mount row stale the same way. A mount that
moved on its own isn't something registry revalidation can see, which is why `measured_at` is the
claim a reader has.

The census doesn't walk Eden mounts by naming them, and the residual is worth stating plainly. A
target at or under any known checkout or the slot's `.eden-state` refuses before anything resolves
or stats through it, a fuse mount covering a target (or a mount point below the owned root) refuses
the walk the same way, binds are judged from the host table as above, and host mount points inside a
target are gaps rather than doors. The walk itself still runs in this process's namespace, though,
so a stale local view can still gap or age ordinary files even where the host table was right. The
whole census budgets 100000 entries and 30 seconds, the host-table read and privileged btrfs
commands included, and the bounds divide fairly rather than first come: each slot with a measurable
target gets what's left of the work and the wall divided by the slots still to measure, unused
shares roll forward, and an exhausted slot doesn't stop its peers. A command's allowance reserves
the short cleanup a timeout or an output cap needs, since these reads don't need the grace mount
work gets, and the walk checks the wall before every entry rather than only where it lists a
directory. One in-process kernel call that won't return can still hold the audit past the wall,
because nothing here can interrupt a stat already running; the check afterwards keeps its bytes
from publishing, and the census doesn't start the next entry. Record files (262144 bytes, 256
entries), directory scans, and command output and line counts all carry caps of their own, an
over-cap record is one row rather than thousands, and each pool's qgroup table is read once for the
census, its failure cached beside it, so three targets on one pool don't buy three whole-filesystem
reads. Python clips the census wall to what remains of `--scan-timeout` and publishes an
always-present `redirection-census` metrics phase; the other edition has neither that scan
bound nor metrics yet, which is a pre-existing difference this census doesn't widen. Both editions
otherwise publish the same rows and words, although non-UTF-8 paths can still spell differently, as they do elsewhere in
audit. Cleaning these targets isn't part of the census. Inferred and unattributed output stays for a
human to answer, and recorded subvolumes wait for set-aware accounting and a dry run against a real
registry.

`status`, `doctor` and `audit` report the same `liveness_state` and `liveness_detail` for a
row -- the answer of the row's one liveness authority (the validation run for a validation row,
the registered liveness command for an agent row) -- beside `owner_state`, which is only the
recorded owner process's evidence and can read `indeterminate` where the authority answers
`alive`, for example an ownerless validation row with a live run.

**An unbound owner is not evidence of death (#2645).** `create` without `--owner-pid` publishes
the row with no owner on purpose: the coordinator creates the slot and the agent then binds itself
with `wrkslots adopt SLOT --agent AGENT --owner-pid "$PPID" --expected-generation N` from its own
tool shell. Until it does, the row's `owner` is null and `owner_state` is `indeterminate`: the
owner PROCESS is unknown, because none was ever bound. A null owner says nothing about whether the
slot is live or dead, so a sweep or cleanup job must never treat it as dead, nor as alive;
`liveness_state` (the registered liveness authority above, `"alive"`, `"dead"` or
`"unverifiable"`) decides, and `remove` and `recover-unbound-owner` act on that answer. (A launch
that skipped `adopt` once had its live slot's caches swept because the null owner was read as
death.) `status` says so for an agent slot: its JSON row carries `owner_binding: "unbound"` with
an `owner_binding_detail`, and its text adds an `owner: unbound: the owner process is unknown
(never bound); ...` line under the row; `audit` JSON rows carry `owner_binding: "unbound"` too.
Bound rows, validate rows (their run is their liveness authority), and every row an older wrkslots
reports carry no `owner_binding`, so its absence means "not reported unbound", never a binding
answer; the existing fields keep their types and meanings. Nothing new is persisted. Both editions
print the same words. `doctor` reports an agent slot still unbound more than 15 minutes after its
create as `unbound-owner`. The finding judges no liveness itself, since its words come only from
the stored row: unless a handoff is recorded, it always includes the exact `adopt` command, worded
conditionally: if this slot's liveness_state in `wrkslots status --format json` is "alive", bind
it from the agent's own tool shell with that command (the text form of `status` does not print
`liveness_state`, and `"live"` is not one of its values). Its remedy covers all three values:
`"alive"` adopts as above, a `"dead"` slot is never adopted (see `wrkslots recover-unbound-owner
--help`), and an `"unverifiable"` slot is neither adopted nor recovered on that evidence -- see
`liveness_detail`, resolve why the liveness authority could not answer, then read it again. Once a
handoff is recorded the finding says "handoff pending" and offers no `adopt` at all: adopting
would bind a live owner to a slot that awaits removal and block that removal.

By default `audit`, like `status` and `doctor`, reads only the local machine's shard. A shard
recorded by another machine (a stale copy, usually) is named in a NOTE -- with its machine and
modification time, and in the JSON payload's `foreign_shards` -- but never read, so it cannot skew
a local verdict; pass `--all-machines` to include every machine's rows as before.
`classify-create-journals`, `clean-caches` and `retire-pending` follow the same rule: a foreign
journal does not block a local classification, a foreign row is skipped and reported under
`skipped_foreign`, and `--all-machines` opts back into the cross-machine behaviour where the
command accepts it. Nothing is ever written to another machine's event log. Strict consumers of
`retire-pending --format json` should expect its top-level fields `schema`, `limit`, `removed`,
`retained`, `deferred`, `could_not_determine`, `skipped_foreign` and `recovery_required` (plus
`actions` when expired-unhanded candidates are included): `skipped_foreign` rows carry
`machine`, `slot`, `generation` and `reason`, and are also printed as `SKIPPED_FOREIGN:` lines
in the human report.

A non-create journal (for example a live `finish`) whose recorded owner process is still alive
is not an interrupted mutation: `classify-create-journals` reports it as retryable busy — exit
75, with a JSON payload whose `status` is `busy` and whose `busy` object names the journal
`kind`, its owner's `pid`, and the `journal` file — so a caller such as the merge-queue donor
waits and retries instead of losing its job. A dead or
indeterminate owner keeps the hard `interrupted ... cannot coexist` refusal.

A create whose post-provision hook failed leaves a named failed create, not a registry-wide
block: `status` and `doctor` list it as FAILED-CREATE with the cleanup command
`wrkslots recover --coordinator-pid PID --slot SLOT --abort-create`. The lane that started
that create may instead abort it without a coordinator in its ancestry: `wrkslots recover
--slot SLOT --abort-create --owner-pid PID`, where the pid must match the create journal's
recorded owner process exactly (pid plus start ticks) and the caller must be that process or
its descendant; omitting `--owner-pid` keeps the older form of the same proof, against the
recorded owner alone. That proof unlocks only this abort, only for a create journal with no
durable row yet: resuming a create, `--abort-import` and every other recover mode still take
the coordinator route. Mutations of other slots
(including heartbeat, so a live lane's lease never lapses behind it) proceed with a note naming
the failed slot; a mutation of the failed slot itself, and any registry-wide rewrite, refuses
and names the same cleanup command. A create still running its hook keeps the busy behaviour
above.

A flat create stopped after its worktrees-image subvolume was made and before
`git worktree add` leaves a create journal recording `created: []` and an empty btrfs mount or
subvolume where the checkout would be (#3082 abort-empty-mount). The same
`recover --slot SLOT --abort-create --coordinator-pid PID` command cleans that state: it
proves the storage is this project's image at this slot's own empty subvolume, in the bind or
direct layout and whether or not the bind record was written, with no Git registration and the
branch absent, still at its start, or held by another slot as below. It then runs the ordinary
use census, proves the storage again, and removes the mount, subvolume and journal, and the
branch where this create made it. A foreign or stacked mount, content, a registration or a
moved branch nobody holds refuses with the journal and storage preserved; do not delete the
journal or unmount the slot by hand. A held branch isn't this create's to judge
(#3503 abort-held-branch): when a later slot was created with the same branch
name, so another ACTIVE row names this repository and branch and Git reads that branch in that
row's own registered worktree, the abort keeps the branch, names the holding slot, and removes
only the failed storage and journal. The holder's commits and uncommitted work stay exactly as
they were. A row whose checkout is detached, absent or on another branch doesn't count, and a
moved branch no active slot holds still refuses.

A removal's `finish` journal names the removing process as its owner (#1121), and a `recover`
that resumes the journal names itself instead. So while `remove` deletes the fenced slot with the
registry lock released, the journal reads as busy; if the remover dies, it reads as interrupted. A
`finish` journal written by an older wrkslots has no owner. It is still read, and classified as
before by the removed slot's recorded owner, which is usually dead, so it reads as interrupted.

A registered row whose slot directory is absent -- `lstat` reports that nothing exists at the path
-- is reported as `RECOVERABLE` rather than `BLOCKED` when absence is its only remaining reason
after the same liveness, owner, heartbeat, handoff, and process/path census checks that make a
present slot `DELETABLE`. Its reason names the exact read-only plan to run on the row's machine:
`wrkslots recover-absent-agent-rows --row SLOT=GENERATION=SHA256` for an agent row, or
`wrkslots recover-absent-validate-rows --input FILE` with the complete one-row JSON for a validation
row. That command re-proves every storage, Git, and process condition before it retires the row;
audit's classification grants no authority. `RECOVERABLE` rows count as reclaimable for `--gate`.
An absent row that fails any other check stays `BLOCKED` and still names the recovery command. An
owner release does not stand in for the owner's exit here: both recovery commands require the
recorded owner generation to be dead, so an absent row whose releasing owner still runs stays
`BLOCKED` and says so. A validation row recorded before owner generations were kept has no
owner to prove dead; for it an expired heartbeat stands in for the missing generation (a live one
proves nothing), with every storage, Git, and process census unchanged, and audit and
`recover-absent-validate-rows` decide by that one rule, so the plan audit names is the plan
recovery runs. A slot path that is occupied by anything other than a real directory -- a
symlink, even a dangling one, an ordinary file, or a path `lstat` cannot inspect -- is never absent:
it stays `BLOCKED` or refuses the audit exactly as before.

Audit may update only its regenerable, project-keyed cache-accounting census below
`XDG_CACHE_HOME` (or a canonical absolute path beneath an existing symlink-free parent outside the
managed project supplied with `--cache-census-state`); it does not change a
registry, worktree, hold, journal, handoff, or Git repository. `--cache-work-limit`
(default 100000 work units) and `--cache-wall-seconds` (default 5 seconds) bound the
cache binding and traversal phase, not the end-to-end audit: registry reading, bounded
state decoding/authentication, and persistence occur outside that allowance.
The same two values separately bound cache-glob planning, which expands each subject's
cache globs before the census: every directory listing is one work unit, and the time
spent walking is charged. Each subject may use an equal share of the work units earlier
subjects left, and the full `--cache-wall-seconds` of walking time for itself, so a large
fleet does not starve a slow-but-completing walk. `--cache-plan-total-seconds` (default 30
seconds) bounds planning time across all subjects; audit snapshots the registry under a
short state lock and plans outside it (#797), so writers are not refused for the length of
an audit; a subject that starts after
that total is spent gets only what is left. Git observations made while planning
are not charged. The planning time bound is checked between directory listings, not
enforced by a worker, so a listing that blocks is not interrupted. A subject whose
planning exhausts its allowance reports `cache_status: "error"` with null bytes; its
retained census progress is not carried forward. A checkout whose ignored tree needs
more listings than its share reports that error on every audit at the same limits.
Root binding and traversal run in isolated workers with the remaining deadline
enforced even if a filesystem operation blocks. Expiry starts no further work and cancels
the worker, with at most one additional second allowed for reaping it.
Until the census has visited and reverified every directory and entry, JSON reports
`cache_bytes: null` and `cache_status: "partial"`; the size is unknown (see "When only an
allowance ran out" below).
An authenticated subject cursor gives lifecycle subjects fair turns, including subjects
with multiple cache roots. Each turn includes binding and deadline-checked structural
validation, so an expensive peer cannot consume every call before a cheap subject runs.
Deferred subjects retain authenticated progress but report null bytes until checked.
Measurement and recursive verification resume across calls;
finalization reserves a fresh sweep of every directory and file of all roots belonging
to that subject in one invocation. No persisted completed total supplies current evidence.

If that subject's final sweep needs more work than the fixed allowance, or exhausts an
entire fresh binding/traversal wall allowance, the result is `cache_status: "error"` with null
bytes and a specific capacity error. It never cycles indefinitely as partial or publishes
a stale total. Binding or traversal that exhausts the wall allowance before staging
also reports a capacity error, including a blocked operation that made no progress.
Work debits and observation counters survive cancellation. Stable subjects whose
fresh sweep fits can finish at an unchanged budget,
even when measurement and verification together require several invocations. Partial
finalization restarts for the whole subject; previous calls' final checks are never reused.

A `.git` entry inside a configured cache refuses the census with `cache directory contains nested
Git metadata: <path>`, except in a validation row's caches. There the census measures it like any
other entry and, once the root's final sweep has passed, judges each nested repository exactly as
completed validation removal does (see "Nested Git repositories in a completed validation's
caches"), in the order that removal reaches them. The row is `DELETABLE` only if every one is
disposable; otherwise `cache_error` is the removal's own refusal for the first that is not, and a
judgment cut short by the wall allowance leaves the size unknown rather than giving a verdict.

**When only an allowance ran out (#1106).** A cache census that ran out of directory listings,
work units or wall time, or is still partial, has found nothing; it only could not finish. It
does not decide the row's verdict: a slot that passes every other check stays `DELETABLE`. Its
size is reported as unknown:

- JSON: `cache_bytes: null`, `size_known: false`, and `size_unknown_reason`, the allowance
  message followed by the option that gets a complete total (`--cache-work-limit`,
  `--cache-wall-seconds` or `--cache-plan-total-seconds`; for a partial census, rerun audit,
  which resumes from its `--cache-census-state`). `cache_error` and `cache_status` keep their
  values.
- Text: the verdict reads `DELETABLE (size unknown: <reason>)`.

`cache_bytes: null` is unknown, not zero: anything that ranks or sums rows by size must treat it
as unknown. Every row carries `size_known` (true exactly when `cache_bytes` is a number) and
`size_unknown_reason` (null unless only an allowance ran out).

This is safe because audit's `DELETABLE` is advisory: every command that deletes a cache
(`remove`, retirement, `clean-caches`) refuses nested Git metadata it has not judged disposable,
a crossing onto another filesystem and a crossing of a mount point itself, and `remove` judges
every nested repository under its path fence. What the census FOUND still blocks the row as
`cache inspection failed: ...`: nested Git metadata in an agent row's cache, a symlink crossing, an
entry it cannot inspect, a directory that changed between resumed runs, or a nested repository a
completed validation's removal would refuse.

The state is keyed by active-registry revision and cache-root identity. Persisted progress
is authenticated by a sibling 0600 key; missing, malformed, too deeply nested, obsolete, or
altered state restarts the bounded census. Both writer and reader enforce a 64 MiB state
limit. A state too large to persist produces null/error accounting instead of repeatedly
writing unreadable progress. Unavailable default cache storage also produces null/error
accounting while preserving lifecycle rows, holds, and other refusal reasons. Interrupted
first key writes remain in one private pending file that a later census can rebuild;
only a complete, synced key is published atomically. Unsafe pending files and malformed
published keys remain refusals. Invalid
explicit state-path arguments remain CLI refusals. JSON reports typed CPU seconds, wall
seconds, and work counters for the registry, liveness, process-census, cache-planning,
cache-census, registered-row, and storage phases.

## Git identity in new slots

Without help, an agent commits under whatever identity Git falls through to: the user's
`~/.gitconfig`, or a host-derived one. Worse, a plain `git config user.email ...` run inside a slot
writes the repository's shared configuration, so it changes the identity of the primary checkout
and every sibling slot at once. A project that needs every agent commit under one identity (a
required bot account, say) names it in `.wrkslots.yml`:

```yaml
identity:
  name: Example Bot
  email: bot@example.com
```

wrkslots ships no default: with no `identity` key, `create` leaves Git configuration exactly as
before. The name must be non-empty, at most 256 characters, with no surrounding spaces, angle
brackets, or control characters; the email must be one address with text on both sides of a single
`@` and no spaces or angle brackets. Anything else is refused when the configuration is loaded, by
every command.

When it is set, `create` (and `recover` finishing an interrupted create) applies it after the
post-provision hooks, so submodules those hooks initialized are included, and before the slot is
registered:

- the slot's own checkout gets `git config --worktree user.name` and `user.email`, which land in
  that worktree's private `config.worktree`. Per-worktree configuration needs
  `extensions.worktreeConfig=true` in the repository's shared configuration. A slot create
  never writes that switch into a shared repository's common configuration: the per-worktree
  file is only read once the switch is on there, and the switch can only live there, so the
  repository owner enables it once in the main checkout (`git config extensions.worktreeConfig
  true` run there) before any identity create. While the switch is off in a shared repository,
  `create` refuses before writing anything and names that remedy (or removing `identity`).
  When the switch is already on, it is safe only while the shared configuration holds no `core.worktree`:
  check first with `git config --file <common-dir>/config --get core.worktree`, where
  `<common-dir>` is what `git rev-parse --git-common-dir` prints. When a value is there, as in a
  submodule's module repository (`core.worktree=../../../<submodule>`), enabling the extension
  without moving the value makes every linked worktree resolve its top level through that one
  shared value. wrkslots refuses in that case (see below) rather than enabling the switch.
  One case is stricter still: a repository that is itself a submodule, whose common directory
  lives under a superproject's `.git/modules/`, never gets the switch from identity at all.
  Git's submodule machinery (re)writes `core.worktree` into that shared configuration whenever
  it connects or updates the submodule, so a configuration clean at create time breaks every
  linked worktree afterwards. For such a checkout the identity is skipped and logged
  (`identity: WARNING checkout=...: not set: repository is a shared submodule git dir; ...`),
  and the slot is still created. `user.name` and `user.email` are never written to the shared
  configuration;
- each populated submodule below the checkout, recursively, gets plain `git config user.name` and
  `user.email`. Such a submodule's Git directory lives under the slot's own Git directory, so that
  configuration is private to the slot.

Each step is reported on stderr:

```text
identity: checkout=product worktree config: Example Bot <bot@example.com>
identity: checkout=product submodule=component: set
identity: WARNING checkout=product submodule=vendor/lib: not set: initialised but missing (no checkout at this path)
```

A submodule counts as initialised when its parent's configuration has `submodule.<name>.url`. One
that is initialised but has no checkout, or whose Git directory is not private to the slot, is
reported and skipped; the slot is still created. A failure to set the checkout's own identity
leaves the slot for inspection with its create journal, like a failed post-provision hook; fix the
cause and run `wrkslots recover`, which repeats the step (every write is idempotent).

With `extensions.worktreeConfig` on, Git applies a `core.bare=true` or `core.worktree` left in the
shared configuration to a linked worktree that doesn't pin its own location: such a worktree
resolves its top level through the shared `core.worktree` value, so `git status` and `git diff`
there can show phantom
changes. So when any repository in the plan has either setting in its shared configuration,
`create` refuses before writing anything, and the refusal names the remedy: move the setting
into the primary worktree's `config.worktree` (git-worktree(1), "CONFIGURATION FILE"), or remove
`identity`. A repository that is itself a submodule (common directory under `.git/modules/`)
is the one exception: it is not refused, because Git will write `core.worktree` there itself;
its identity is skipped and logged instead, as above. The shared-submodule preparation performs that move itself, for submodule module
repositories, and logs it. Moving the value out isn't durable on its own, because Git writes
`core.worktree` back into a submodule's common configuration whenever the primary runs a
submodule update, and it writes a slot's path there when that slot runs one. Every linked
worktree wrkslots adds therefore pins its own `core.worktree` and `core.bare=false` in its
`config.worktree` when a shared value could hurt it, before hooks run, so later shared writes
and even a hook that flips the extension can't redirect it. Create recovery pins a destination a
crash left unpinned before sharing or hooks run, a fence repair repoints the pin beside the
registration, and recycle pins a slot an older create left vulnerable. Those paths only reach a
slot that's still clean, though, because finish and recycle judge status first and see a phantom
submodule as dirty; `share-submodules --apply` is the repair for a slot that's already phantom.
`wrkslots doctor` reports a missing, stale or bare pin, and a checkout Git can't open at all,
as a `worktree-config-core-worktree-in-common` finding naming the worktree, before the shared value
arrives as well as after it; a prepared repository whose worktrees all pin themselves isn't a
finding, whatever unowned value Git left in the common configuration, and neither is an ordinary
identity repository where no shared value can reach a checkout. Doctor is read-only and changes
nothing, and its remedy says not to just unset the common value or reset a phantom-looking
worktree. Anyone setting an identity by hand in a linked worktree or a submodule
worktree follows the same rule: read the common configuration first, and only run
`git config --worktree user.name ...` once the extension is on and no `core.worktree` remains
in the common configuration.

Slots created before the key was set keep the identity they had; `create` does not revisit them.

`wrkslots doctor` reports the drift (#1097). For each checkout of this machine's slots whose
effective `user.name` or `user.email` differs from `identity`, as Git resolves them across every
scope (the user's global configuration included), it prints one `identity-drift` finding naming the
slot, the checkout, each differing value and the origin `git config --show-origin` gives for it, or
saying the key is unset. That covers an agent's override in the worktree configuration, a write to
the shared repository configuration, a global value the checkout falls through to, and slots
created before the key existed. It is advisory: doctor never rewrites Git configuration, and it
reports nothing when no `identity` is configured. Submodules are not checked.

## Attaching an existing local branch

By default `create` refuses when a requested `--branch` already exists locally (`refs/heads/<branch>`).
Pass `--attach-branch` when a scheduled job or follow-up lane intentionally reuses an existing
local branch:

- If the branch does not exist locally yet, `create --attach-branch` creates it at `--start` (or
  the landed ref) just like a normal `create`.
- If the branch already exists locally, `create --attach-branch` refuses unless it is not checked
  out in any other worktree and its current local tip is already contained in at least one ref on
  the configured remote (so no unpushed local commits can be lost).
- Once verified, the branch is attached at explicit `--start` if given, otherwise at
  `refs/remotes/<remote>/<branch>` if present (preventing a stale local branch from hiding newer
  remote commits), otherwise at the pushed local tip. `--attach-branch` cannot combine with `--eden`.

The create journal records an attach, so an interrupted one recovers like any other create.
Recovery proves the branch still isn't checked out elsewhere and still carries no unpushed
commits before it resets the branch to the recorded start, and `--abort-create` removes the
worktrees the create made while leaving the pre-existing branch standing. A journal that
attaches a branch requires wrkslots 0.24.1 or later; older readers refuse it by version
instead of misreading it, while ordinary create journals keep the shape they already had.

## Post-provision hooks

`post_provision_hooks` lists shell commands that `create` runs, in order, in every new checkout,
before it registers the slot. Each runs with the checkout as its working directory and sees these
environment variables:

- `WRKSLOTS_PROJECT_ROOT`: the project root;
- `WRKSLOTS_SLOT`: the slot name;
- `WRKSLOTS_CHECKOUT`: the checkout's absolute path;
- `WRKSLOTS_CHECKOUT_NAME`: the checkout's name;
- `WRKSLOTS_SLOT_TYPE`: the slot type, `agent` or `validate`.

A hook that fails leaves the slot for inspection with its create journal; fix the cause and run
`wrkslots recover`, which resumes from the failed hook.

An offline create (`create --offline-reason TEXT`) runs none of them. The journal records an
empty hook list rather than the configured one, so recovery won't run them either, and `create`
says how many it skipped; treat that slot as not fully provisioned, since submodule clones and
local setup that live in hooks simply didn't happen. Offline still isn't network-free in the
Python edition: a pinned submodule commit the shared module repository lacks is fetched during
create's prepare step, and the create refuses when that fetch fails (#3108 wrkslots-submodule-subset, partial).

A hook that has nothing to do in a checkout (for example a generator hook in a repository with
no generator) can mark itself skipped: exit 0 and print a stderr line beginning
`wrkslots-hook-skip: ` followed by the reason. `create` then reports the step as
`skipped (<reason>)`, distinct from success and failure. Hooks that never print the marker are
reported exactly as before.

An entry can also be a mapping, so that it runs only in slots of the listed types (#1122):

```yaml
post_provision_hooks:
  - make deps
  - command: ./scripts/generate-dependencies
    slot_types: [agent]
min_wrkslots_version: 0.8.0
```

`slot_types` lists one or more of `agent` and `validate`; an unknown or repeated type, or an empty
list, is refused when the configuration is read. A mapping without `slot_types`, like a plain
string, runs in every slot type. The create journal records the hooks for its slot's type.
wrkslots before 0.8.0 refuses a mapping entry as not a string, so set `min_wrkslots_version: 0.8.0`
when you use one: an older reader then names the version it needs instead.

## Pre-remove hooks

`pre_remove_hooks` lists shell commands that `remove` runs, in order, in every checkout of a slot
before taking the global registry locks or salvaging/deleting anything. Entries take the same form
as `post_provision_hooks`: either a plain shell command string or `{command, slot_types}` to limit
a hook to `agent` or `validate` slots. Each hook runs with the checkout as its working directory,
ambient Git location variables cleared, and these environment variables set:

- `WRKSLOTS_PROJECT_ROOT`: the project root;
- `WRKSLOTS_SLOT`: the slot name;
- `WRKSLOTS_CHECKOUT`: the checkout's absolute path;
- `WRKSLOTS_CHECKOUT_NAME`: the checkout's name;
- `WRKSLOTS_SLOT_TYPE`: the slot type, `agent` or `validate`;
- `WRKSLOTS_AGENT`: the recorded agent name;
- `WRKSLOTS_GENERATION`: the recorded slot generation;
- `WRKSLOTS_BRANCH`: the checkout's recorded branch;
- `WRKSLOTS_HEAD`: the checkout's recorded head commit.

If a hook exits non-zero (or cannot start), `remove` prints its output and refuses before any
checkout is salvaged, fenced, archived, or deleted. Hooks are skipped for a checkout whose directory
is absent, and do not run for held slots or stale generations. For one explicit `remove`, a
coordinator may bypass configured pre-remove hooks with `--skip-pre-remove-hooks` (requires
`--coordinator-authorized`; never accepted by `retire-pending` or batch removal). List
`pre_remove_hooks` in `ignorable_keys` so older `wrkslots` versions ignore it with a warning
instead of refusing the configuration.

## Shared submodule object stores

Git's stock behaviour clones every submodule of a linked worktree into that worktree's own
Git directory (`<common>/worktrees/<slot>/modules/<name>/`), a full private object store per
slot (#1206). With `share_submodules: true` in the configuration, `create` instead shares:
after adding the worktree and before the post-provision
hooks run, each declared submodule whose primary checkout owns an initialized module
repository (`.git/modules/<name>/`) becomes a linked worktree of that repository, detached at
the superproject's recorded gitlink. A hook's `git submodule update --init` then finds it
populated and does nothing. The key is opt-in (list it in `ignorable_keys` so an older
wrkslots ignores it with a warning): sharing prepares the primary submodule repositories
and the recovery paths for shared layouts are still being extended, so the private
clone stays the default until they are complete. Preparing a module repository (enabling
`extensions.worktreeConfig` and moving `core.worktree`) is rolled back byte-identically if the
create then fails before the slot is registered, so a failed `create` never leaves a shared
submodule's common config modified; `wrkslots recover` re-prepares it when the create resumes.
Before the linked worktree is added, `create` also ensures the submodule commit the
superproject pins is present in the module repository: after a repin it fetches exactly that
commit from the configured submodule URL (or the module repository's origin), and refuses
with a remedy, before any hook runs, if the commit cannot be fetched.
The per-slot cost is the small worktree administration under
`.git/modules/<name>/worktrees/`; objects and refs live once, in the primary repository, and
`git gc` there computes reachability over every worktree, so no slot can be pruned out from
under another. Submodules with no initialized primary module repository keep the stock
per-slot clone and are reported as `not shared` in the create output.

Sharing needs the primary submodule repository prepared: `extensions.worktreeConfig` enabled
in its shared config, and `core.worktree` moved into the main worktree's `config.worktree`
(without this, a submodule update in a slot rewrites the shared `core.worktree` to the slot
path and the primary submodule breaks). Each shared slot checkout also pins its own location
in its `config.worktree`, because Git later writes the common value again from either side;
the pins, not the absence of a common value, are what keep every checkout clean. That preparation is explicit, idempotent and logged on stderr as
`shared-submodule: prepared primary repository ...`; it changes only that repository's config,
never its working tree, and it refuses with a remedy when the repository is not in the expected
state. `wrkslots doctor` reports both an unprepared primary repository
(`shared-submodule-unprepared`) and a slot submodule that is still a private clone
(`shared-submodule-private`).

Existing slots are converted by `share-submodules`, dry-run by default:

```sh
wrkslots share-submodules slot01
wrkslots share-submodules slot01 --apply
wrkslots share-submodules slot01 --apply --owner-consent
```

The dry run prints the private and reclaimable bytes per submodule, names every location pin the
apply would write, and changes nothing. `--apply` pins the slot's own checkout and every shared
submodule whose pin is missing, stale or bare first, through their pointers rather than through
Git discovery, so it repairs a slot whose status has gone phantom after a primary submodule
update — nested submodules and a common `core.worktree` naming a deleted path included. The pointers
are the authority there, so a copied or hand-moved checkout whose admin names another worktree is
blocked by name rather than reported repaired, and one bad sibling doesn't keep the sound pins
from standing. It then
transfers HEAD and every ref under `refs/` that the private repository holds into the shared
repository, under `refs/wrkslots/share-migration/<slot>/<keep>/` — the keep name flattens the
submodule, so `product/component` lands as `product-component` — with each ref keeping its whole
name below `refs/` and HEAD beside them as `head`. The inventory, the fetch, the readback and a
recount before deletion all work from that one set, by name and object (#3446
wrkslots-share-transfer-sets). Reachability walks objects without their names rather than commits,
so an annotated tag the primary already holds isn't reported unreachable and a crafted path can't
invent an object; ref listings parse on Git's line feeds, since a Unicode line separator is a valid
character in a ref name. The fetch carries remote-tracking, stash and custom refs beside heads and
tags, and a stale keeper that a reshaped ref would collide with moves aside to a fresh `residue-<n>/`
name first, in either directory/file direction, rather than going to a prune, and a symbolic ref
standing exactly at a counted destination moves the same way, since a link to a branch nobody
promised to keep isn't a keeper; the readback also refuses a counted destination that's still
symbolic. The readback then asks
the migration refs themselves for each counted pair exactly, and one walk shows nothing below
them is missing, because a keeper that's up to date can still have a tree and blob missing below
it; the walk doesn't read blob content, so it isn't an fsck and a truncated blob can pass it. A
ref the fetch can't carry — one `transfer.hideRefs` hides, say — refuses by name with the private
store untouched. Sound migration refs beyond the counted set don't refuse the repair, because an
earlier refused run leaves its own standing, although a HEAD that moved since does overwrite
`head` and a broken or dangling keeper can still make Git refuse the fetch or the move, though
no private store was deleted by then. A private repository holding linked worktree registrations
blocks by name instead, since their HEADs and per-worktree refs aren't counted, and so does a store
that lies inside any checkout conversion deletes, its own, an ancestor or a sibling:
a store in its own checkout would go at that removal, one in an ancestor or earlier
sibling would go before its own transfer, and a later sibling's removal would still take it
before the recount; the operator retires the registrations or moves
the store to the module layout first. Reflogs, pseudo-refs and dangling objects stay outside the set, so what
conversion preserves is what HEAD and the refs name. It then prepares the primary repository, re-adds
the slot checkout at the same HEAD, and recounts every private store immediately before deleting any
of them: a ref, a HEAD or a linked worktree that appeared by the recount keeps every
store for inspection, converted checkouts included, though nothing protects a change that lands
after the recount itself. A held slot, an unverifiable
top checkout and any live use of the slot (the same process census `remove` uses) refuse up front
unless `--owner-consent` covers the live use; a blocked, dirty or on-branch submodule refuses the
conversion, with the pins already written standing. It never writes the
primary's pin; doctor says when that one, a worktree outside a slot or a private clone needs
pinning by hand, and it doesn't invent a main worktree for a bare mirror, although a main checkout flipped to `core.bare=true` still gets judged. A pruned submodule admin blocks by name rather than reading as unpopulated. A checkout Git can't open at all blocks the same way in the inventory, the apply and doctor — a gitfile that doesn't parse, a shared admin whose `commondir` or `gitdir` link doesn't parse or doesn't name this checkout, one naming a module repository that's gone, a symlinked or empty `.git`, and the same shapes at a slot's top checkout, where an apply used to pin the submodule below and report success without mentioning the top (#3386 dead-private-module). Nothing deletes its files or clones over them, because those files may be the only copy of someone's work; the remedy is to preserve the checkout and restore or rebuild the module repository by hand. An empty, missing or deinited directory still holds no checkout and shares normally. The fence repairs read a gitfile through the same strict parse, so a module directory whose name ends with a space repairs as itself rather than as its stripped neighbour, and a CRLF gitfile repairs the way Git opens it, while an empty or valueless `core.worktree` in a never-absorbed `.git` directory refuses the move, since Git can't open that checkout either. The `.gitmodules` listings behind those walks are read as bytes, so a submodule whose name carries a carriage return, in either spelling Git creates it, blocks by name in the inventory, doctor, identity and the fence repair instead of vanishing from all four, and a carriage return in the path alone, under a plain name, reads as the sound private clone it is. It stays private, though. Where the resolved checkout path or the module repository's path carries a carriage return, a line feed or a non-UTF-8 byte, Git would write that path into the linked worktree's pointers and they wouldn't parse back, so create declines the submodule before it fetches, prepares or adds anything and the hook's stock clone serves it, the inventory blocks the clone with no reclaimable bytes, `--apply` refuses in its preflight rather than deleting the checkout first, and doctor doesn't call it shareable. A plain sibling still shares, a tab or a vertical tab in a path still shares, and renaming that path is the only way to share it. Removing a slot salvages
its shared submodules' private work first (as it does for private clones), removes only their
worktree registrations, and never deletes the shared `.git/modules/<name>` store.

## Harness layout mode

A project may declare one harness repo and its product repos (#1299):

```yaml
harness_repo: harness
product_repos: [product]
ignorable_keys: [harness_repo, product_repos]
```

The harness is the parent repo that pins products as submodules and holds docs and
scaffolding; products are the repos work lands in. With this declaration, `create`
refuses a slot whose `--repo` set includes the harness repo, because such a slot copies
every product submodule instead of checking out one product. The refusal prints the
exact product-only create command to use instead. A genuine harness checkout needs
both `--include-harness-checkout-i-know-this-is-heavy` and
`--harness-checkout-reason TEXT`; the reason is recorded as `harness_checkout_reason`
on the slot. `init --harness-repo NAME --product-repo NAME` writes the declaration.
A repo named as both harness and product, a declaration with only one of the two keys,
or harness mode under flat layout refuses at load, naming the repo. Without a
declaration, behaviour is exactly as before.

`status`, `audit`, and `doctor` list harness-checkout slots separately (doctor finding
`harness-checkout-slot`), with their recorded reason and, in audit/doctor, whether they
have unpushed work (from stored remote refs; audit and doctor do not fetch, so read it
with `wrkslots unpushed` for a fresh answer). Existing slots are never migrated or
deleted by adding the declaration: publish any unpushed work, `wrkslots finish`, remove
through the normal lifecycle, then recreate a product-only slot. Retire clean slots
(the listing says `has_unpushed_work=no`) first.

Layouts: setup steers single-repo projects to the one-level-in layout — the primary
checkout at `<project>/<repo>/` beside `<project>/worktrees/`, config at the project
root. Putting config and worktrees inside a product checkout is supported (init inside
the checkout works), but discouraged: gitignored state sits inside the product tree and
slot scans walk it. Multi-repo projects with a harness repo should declare harness
mode above instead of creating slots from the harness repo.

## Git hook installers in new submodules

A repository can ship its own Git hook installer as an executable `scripts/setup-hooks.sh`, which
typically sets `core.hooksPath`. A setting made once in the primary checkout reaches every linked
worktree of that repository, because they share one configuration. A submodule initialized inside
a new slot is different: its Git directory lives under that worktree's own Git directory
(`<common>/worktrees/<name>/modules/...`), so it starts with no hook setting at all.

After `create` has registered the slot, and so after the post-provision hooks have initialized
submodules, it looks at each new checkout and every initialized submodule below it, recursively.
It runs `scripts/setup-hooks.sh` in a repository when all of these hold:

- the script is a regular file, not a symlink, with the owner-execute bit set;
- the repository's common Git directory lies inside the new checkout's own Git directory, which
  is true of a submodule initialized in this slot and false of the checkout itself, whose
  configuration every slot shares;
- the repository's own configuration sets no `core.hooksPath` yet. Hooks that a post-provision
  hook already installed there (for example a project's own hook dispatcher) are left in place
  rather than replaced by the repository's installer.

The script runs from that repository's root, with stdin closed, with `GIT_DIR`, `GIT_WORK_TREE`,
`GIT_INDEX_FILE`, `GIT_COMMON_DIR`, and the other variables that would point Git elsewhere removed
from its environment, and for at most 60 seconds; then its process group receives SIGTERM, and
SIGKILL two seconds later. It runs outside the mutation lock, and nothing it does can fail or undo
the creation. `create` still exits 0, and reports every outcome:

```text
hooks: ran scripts/setup-hooks.sh in /work/slots/s1/product/sub (rc 0)
hooks: WARNING scripts/setup-hooks.sh in /work/slots/s1/product/sub failed (rc 7); the slot was created without these Git hooks
hooks: output tail:
hooks: | the last lines of its combined stdout and stderr
hooks: skipped; no repository private to this slot has an executable scripts/setup-hooks.sh (3 checked)
```

A checkout whose own script was not run because its configuration is shared, or a repository
whose hooks were already configured, gets a `hooks: not run:` line. With `--format json` the lines go to stderr, and the result object gains
`setup_hooks`: `script`, `timeout_seconds`, `repositories_checked`, and one entry per repository
that has the script, with `path`, `status` (`ran`, `failed`, `timed-out`, `failed-to-start`,
`not-executable`, `not-run-shared-git-config`, `not-run-hooks-already-configured`, or
`inspection-failed`), `returncode`,
`output_tail` (at most 20 lines from the last 4 KiB), and `detail`. A creation finished later by
`recover` does not run installers; run the script by hand in that case.

## Time-to-live and process evidence

`init --heartbeat-ttl-seconds SECONDS` records the default copied into every new slot. `heartbeat`
updates the durable renewal time only for the exact owner process generation. Expiry is one required
reclaim fact, never the whole decision.

`wrkslots ttl-report` is the read-only dry run for the TTL escalation ladder (#1293). Past expiry
the rungs are warn (at expiry), alarm (after 1 day), stop (after 2 days), and deterministic teardown
after rescue (after 3 days); each `--*-after-seconds` flag moves its rung. For every slot it prints
the rung, the dated rescue ref each checkout would get (`refs/rescue/<slot>/<YYYYMMDD>/<branch>`),
the fallback bundle under the control directory (`ttl-rescue/<slot>.bundle`), and the teardown time.
JSON rows also carry the slot `generation`, so `ttl-teardown --expected-generation` can be
pinned from this report without reading a status row. The field is output only.
`--format health` prints the same rows as `HEALTH:` lines for a scheduled tick to consume.
It runs no Git beyond the index check a present host override needs, writes nothing, and removes
nothing; `--now ISO8601` judges the ladder at a fixed
time instead of the current UTC time. Example: `wrkslots ttl-report --only-overdue --format json`.
The rescue namespace root is the `ttl_rescue_ref_root` configuration key (absent means
`refs/rescue`, outside `refs/heads` so rescues never appear as branches); `--rescue-ref-root`
overrides it per invocation, e.g. `refs/heads/rescue` keeps rescues as branches. A rescue ref
that already names a different commit is never overwritten: the push lands on a `-2`, `-3`, ...
suffix and the receipt names the ref actually used. `wrkslots ttl-teardown SLOT` performs the
teardown rung itself: rescue lock-free, registry commit under the mutation locks, tree deleted
after; it refuses at every earlier rung.

The registered running command answers for agent slots only. It receives the agent name as its only
positional argument and receives `WRKSLOTS_PROJECT_ROOT`, `WRKSLOTS_SLOT`, `WRKSLOTS_SLOT_TYPE`
(always `agent`), `WRKSLOTS_SLOT_PATH` (the normalized absolute slot directory, which may already be
absent), `WRKSLOTS_TASK`, `WRKSLOTS_AGENT`, `WRKSLOTS_MACHINE`, generation, and owner
identity fields in the environment. Its exit status means:

- `0`: the registered mechanism verified the agent is dead;
- `1`: the agent is alive, but only when standard output and standard error together hold exactly
  one non-empty line whose only `agent=` token is `agent=<the requested agent>` and whose only `rc=`
  token is `rc=1`. An uncaught Python exception also exits `1`, so any other output with status `1`,
  including a traceback, is treated as `2`;
- `2`: the mechanism cannot determine the answer. One exact form of `2` says more: standard output
  and standard error together hold exactly one non-empty line whose only `agent=` token is the
  requested agent, whose only `rc=` token is `rc=2`, and whose only `reason=` token is
  `reason=no-agentctl-record`. That line means the command read its whole registry and no record
  there has ever carried the name. Any command implementing this protocol may print it, not only
  the agentctl example; print it only when that statement is true, and use another reason (the
  example uses `reason=no-agentctl-registry`) when the registry itself cannot be read;
- anything else: the check failed.

Only `0` satisfies that reclaim condition. (`recover-absent-agent-row`, which acts only on a row
whose storage is already gone, has one narrow exception for `1`, described under "Recover absent
agent rows and ownerless agent worktrees". `remove` accepts a coordinator's attestation in place of
`0` only after the exact no-record line, described under "Removing a slot whose agent was never
registered".) The exact recorded process generation must independently
be dead, and the full process-use scan must find no cwd, executable, root, descriptor, mapping,
cgroup, or mount use. If the liveness source is degraded or stale, return `2`; unknown ownership is
not a free slot.

A process that exits while the scan reads it uses nothing, so the scan skips it and goes on: a read
of its `/proc` entry that fails with `ENOENT` or `ESRCH` is no evidence. So is one that fails with
`EACCES` or `EPERM` once the process is gone or a zombie: an exiting process's descriptors become
unreadable before it has released them, so a process still exiting is rechecked until it finishes,
for at most 2 seconds of waiting per scan in all: every exiting process the scan meets shares that
one budget, reading the rest of `/proc` between two of them spends none of it, and an ordinary
exit is seen within a few milliseconds. An entry the scan may not read of a process that
is still running, or still exiting after that, makes the answer indeterminate, and the command
refuses, naming the process and how long it was waited for. To see which processes a scan skipped
this way, set `WRKSLOTS_CENSUS_DIAGNOSTICS=1`: each time the scan skips one, it names it on
standard error as `census: process PID exited during the census (/proc/PID/ENTRY: ERRNO); skipped`,
and a process still exiting after the wait as
`census: process PID still exiting after N ms (/proc/PID/ENTRY: ERRNO); indeterminate`.
Without it the scan prints nothing about skipped processes. The Python edition also uses the
variable for PID-namespace inits being torn down, which hold nothing: one command otherwise
prints one `wrkslots: N tearing-down PID namespaces ignored` line however many censuses it takes,
and the variable, like `status --verbose`, names each distinct init once instead.

The scan reads each process's working directory, root, executable, descriptors and mapped files. An
entry the invoking user may not read is answered by whose process it is. A process of the invoking
user's own uid is refused to it only while exiting, so the wait above applies: gone or a zombie
in time is no evidence, still exiting is indeterminate. A protected process that is not exiting (one
that made itself non-dumpable, such as a user session manager or keyring, or a setuid helper) and
another user's process are no evidence to `remove`, as lsof run as the invoking user skips them.
Known gap (#1192): the `wrkslotsd` `remove` and `audit` take such a protected or foreign process's
unreadable maps or links as no evidence, while `wrkslots audit` reads them through its root census
(`sudo -n`) and refuses when that census is not available.

Large registries should configure `init --liveness-batch-command PATH`. Audit then invokes that
project-owned command once, with a `wrkslots-liveness-batch-request/v1` JSON object on standard
input. Every request subject contains the agent and the complete environment that the
single-subject command would receive; its SHA-256 `subject_id` binds those exact values. The command
must return `wrkslots-liveness-batch-response/v1`, echo the request SHA-256, and provide exactly one
result for every subject with the same subject ID and agent, a state of `dead`, `alive`, or
`unverifiable`, and one bounded detail line. A missing, duplicate, unknown, malformed, or misbound
result makes every subject in that batch unverifiable. There is no permissive fallback after a
configured batch command fails. Configurations without the optional command retain the established
per-agent protocol.

A validation slot's `agent` names a run, not a process that a liveness command can find, and a
validation may outlive the agent that launched it. Neither registered command is asked about
validation slots. `audit`, `remove` (including `--validate-complete` and `remove-validate-batch`),
`recover`, and `recover-unbound-owner` ask the run itself, using the same evidence as
`recover-absent-validate-rows` (see "Recover registered validation rows with absent storage"):

- `dead`: every retained run handle under `ignored/validate/runs/` whose checkout names the slot
  directory or a recorded checkout path (its `checkout` or `source_checkout` is one of those paths
  or a path inside one, compared as a unit word is below, so a symlink to the slot or a directory
  inside it names the slot too) has an inactive, unqueued service unit with no live process in its
  control group and, when it records a process generation, one that did not run when it was read
  just before the process tables and units and does not run at the end, and no active or queued
  user-systemd unit names those paths. Removal renames the slot directory to
  `.<slot>.fenced.<generation>.<hex>` before deleting it, so the same paths inside every such fence
  on disk, and inside the fence an interrupted removal's finish journal names, count as the row's
  paths too;
- `alive`: any of that evidence shows the run may still use the checkout; the remedy is to let the
  run finish or stop its unit;
- `unverifiable`: a handle, the process table, user-systemd state, the boot id, or a recorded run
  process's generation cannot be read completely (unreadable evidence shows no run, so it is not
  reported `alive`), a handle file changes or is replaced while one read reads it, a handle repeats
  a JSON field (a repeated field has no single meaning, and keeping the last value could hide a live
  process or move the handle off its row), the row is registered on another machine, or its
  coordinator lease or owner names another stable host identity (an ownerless row is judged by its
  lease, as in `recover-absent-validate-rows`), or this process's view of the host is restricted: it
  is not in the host's initial PID or cgroup namespace, the mount visible at `/proc` is not the
  process filesystem of its PID namespace, `/proc` is mounted with `hidepid`, or a mount that path
  lookup reaches covers a process's directory `/proc/<pid>` or a path inside it (one that a later
  mount over `/proc` hides covers nothing). In any of those a host run can be missing from the
  process table, so an empty table is no evidence. All of this evidence is local to the host, so a
  host without a reachable user service manager cannot prove a validation slot free.

A unit names a row path when one of the words of its property strings is that path or a path inside
it. Each element of a property (one command-line argument, environment assignment or path), each
line of an element, and a property string as a whole are words, and so are their shell words, read
once as the shell splits words and once with the control operators `;`, `&&`, `|` and the others as
words of their own (so `cd '<path>'; make` holds `<path>`). A shell word that holds quotes,
whitespace or an operator is read again as shell text, up to three times
(`bash -c "cd '<path>' && make"`). Each of those is also split into words at whitespace, quotes, and
the characters `=`, `:`, `,`, `;`, `&`, `|`, `(`, `)`, `<`, `>`, `{`, `}` and `$`, and split again
at the same characters except whitespace, so a row path containing a space is still one word in
`--checkout=<path>` or `cd '<path>'`. The rest of each element and shell word from just after every
`=`, and after every one of those characters that `/` or `~` follows, to the end of the element
however long it is, is a word too, so `--checkout=<path>` and `NAME=<path>` keep a path that
contains `:` or a quote. A leading `-`, `!`, `@` or `+` is also tried without it. The row path's own
spellings (below) are also found as text anywhere in a property string, when they begin it or follow
one of those characters and end it or precede `/` or one of those characters, so a row path is found
whole even where it contains a newline or ends just before a `:`. A path that goes on from one
names the row even where it leaves the row again through `..` (`<row>/../slot02`), since the kernel
looks the row up on the way and the path stops resolving once the row is gone. Every reading only
adds words, so a path that contains one of these characters can name a row it is not inside
(`slot01:other` names `slot01`) and refuse falsely, but no reading hides a row path's own spelling.
A symlink to a row whose own name contains one of these characters can still go unmatched by the
symlink's spelling when another of them follows it in the same shell word (`PATH=<symlink>:/bin`),
and a path the shell computes from a variable, a glob or a command substitution is not read.
A relative word is resolved against the unit's working directory (the home directory when it has
none), and `~` is the home directory. Each word is then compared as a whole path: its normalized
spelling, its symlink-resolved spelling as written (a `..` after a symlink leaves the symlink's
target, as the kernel reads it) and the symlink-resolved spelling of its normalized form, against
the row path's spellings formed the same way, by complete path components, and, where the path
exists, the word and each of its existing ancestors by device and inode against the row path
itself. Each path and file that a resolution looks up on the way counts as well, as the kernel needs
every component of a path to exist: a word whose resolution passes through the row names it even
where it ends outside the row (`worktrees/validate/slot01/../slot02` with the project root as its
working directory, or `<symlink to slot01>/..`). A unit naming `slot01/./product`,
`--checkout=slot01//product`, a symlink to `slot01`, `<symlink to slot01/product>/..`, or
`worktrees/validate/slot01` with the project root as its working directory therefore names `slot01`;
one naming `slot010`, `slot01+other` or `/other/<project>/worktrees/validate/slot01` does not.
A word's symlinks are resolved as Python's `os.path.realpath` resolves them, however long the word
is, except that no
component below one that is missing, not a directory, a symlink loop, too long or unsearchable is
looked up, since every such lookup fails; a link target that cannot be read, or more than 40
symlinks followed inside each other, refuses. Its ancestors are looked up from `/` down, stopping
below one that is missing, not a directory, a symlink loop or too long. One judgement may read
33,554,432 characters of words and the paths made from them, make 262,144 lookups (`lstat`, `stat`
and `readlink`), and take 20 seconds; past any of these bounds it refuses, so the row is
unverifiable. The time bound is checked throughout, including every 4,096 characters that the shell
word reader reads (about every 8 milliseconds on the measurement host) and each property and path
answered from what the judgement has already read, and once more as the judgement ends, so that a
row identity read or a property scan that ran past the bound gives no answer. Because every value
is read to the end of its element, a search
list's characters grow with the square of its length: a 130,001-character `NAME=/a:/b:...` list of
10,000 entries refuses, while the 77 active units on the measurement host, with 155,976 characters
of properties, read about 8.5 million characters, a quarter of the bound, and made about 4,950
lookups in 0.4 seconds (2026-10-06). This rule is shared with
`recover-absent-validate-rows`, and with a retained run handle's checkout, which the handle census
matches with the rows within its 30-second time bound; that bound starts before the rows' own paths
are read, and also bounds the matching in place of the 20 seconds.

The process table is read both before and after the user-systemd enumeration, which takes about a
second and a half on a busy host. A run that starts and finishes during the enumeration leaves its
unit inactive and unqueued and may leave a child in the unit's control group; only the later table
shows that child, so the later table is the one judged. A process generation present in both tables
keeps the control group it had in the earlier one, and a generation present only in the earlier
table has exited. The later table is itself read one process at a time after its list of PIDs, so a
run that starts during it can be absent from both tables while the first enumeration reads its unit
inactive. The user-systemd units are therefore enumerated again after the later table, and a
retained run unit that is active or queued in either enumeration is `alive`. The retained run
handles are read again after both enumerations, and a handle found by either read is judged. A
handle that only the later read finds, one whose file differs between the two reads (its bytes,
device, inode, size, or modification or change time, so a handle rewritten in place or replaced by
an identical file counts), and one that the later read no longer finds naming the row were written
or removed after both enumerations had begun, so their unit states do not cover its run: its unit
can be queued after them with its job still waiting to start, showing no state, process or member.
Such a handle is `alive`, and a rerun reads it before the units. A handle rewritten with the same
bytes within one file timestamp tick keeps all of those, so when a handle of the first read changed
within the last two seconds (by this host's clock, which the kernel uses for file times), that is
waited out and the handles are read again before the units: a run that has just written its handle
as it finishes is judged, not refused. A handle that appeared, changed or went between the reads
before and after that wait is `alive` as well. A handle that both reads find alike while either
finds it that recent (the clock stands still or went back, or the change time is more than a quarter
second ahead of it and is not waited for) is `alive` too, and so is one that both reads find alike
while this host's realtime clock may have stepped more than half a second against its monotonic
clock during or between them: after a step back into a handle's timestamp tick, a run that registers
again alike leaves both reads equal. Each read of the handles reads both clocks before its first
handle and after its last, and a change time is recent against the earliest realtime value either
reading took. Each reading takes the realtime clock between two readings of the monotonic clock,
which bounds the clocks' offset at that moment; a scheduling pause between the reads widens the
bounds instead of moving them. A step is assumed when the bounds of the four readings that the two
reads take span more than half a second, so a fall within either read (before or after its handles)
or between them counts. A step forward or a suspend (the monotonic clock stops while the host
sleeps) counts too, and so do pauses between the clock reads that together widen the bounds past
half a second; each keeps the run `alive`. A step back does not show if it is undone, or undone to
within half a second, before a realtime read sees it. After the last read of the handles before the
process tables, and just before those tables, the process generation that each handle records is
read from its own entry under `/proc`. The process tables list thread groups and skip terminal
ones. In place of a thread group leader that has exited while other threads of its group run, they
list those threads under their own IDs, but they never show the exited leader's own generation, and
never a thread of a leader that still runs, so a handle recording either is found only through its
own entry, which shows both. A recorded generation that runs then is
`alive` even when it exits before the end, since it may queue its unit after the second
enumeration; one that does not run then cannot act later. Last, the current members of every
control group named after a handle's unit,
and of its descendants, are read from the cgroup v2 hierarchy below the user service manager; a
member there is `alive`. A host without a cgroup v2 hierarchy at `/sys/fs/cgroup`, whose cgroup v2
mount there shows only a subtree of the hierarchy (control groups outside it would read as empty),
with a visible mount below `/sys/fs/cgroup` (a file system over a control group, or a file over its
`cgroup.procs`, replaces what the hierarchy shows there), whose user service manager's control group
is not visible there, or with an unreadable member list is `unverifiable`.

These reads find a run from the moment its unit is active or queued, or while the process
generation its handle records runs. They cannot tell a run whose handle is written before its unit
is queued from a run that finished: both leave a handle that every read finds alike, with
no unit, process or member, and waiting longer does not tell them apart. The wait above does not
either: a handle rewritten alike within its timestamp tick during the wait reads as before. A
`dead` answer therefore relies on a rule for whatever writes a retained run handle: after each
write, including one that leaves the bytes alike, the run must be visible to this evidence (its
unit active or queued, or the process generation that the handle records in `process_identity`,
its `pid`, `start_ticks` and `boot_id`, running) before the write's change time is two seconds old
by this host's clock, which can be one second after the write where file times keep whole seconds.
A launcher meets the rule when it queues the unit before it writes the handle; when it writes the
handle from inside the handle's own unit, or from inside another unit that names the checkout and
stays active or queued without a break until the handle's unit is queued; or when the handle records
a process generation that runs until the unit is queued. Visibility must not lapse in between: a
unit that names the checkout, writes the handle, hands the queueing to another process and ends
before the handle's unit is queued leaves a moment with no unit, process or member, and a judgement
then can answer `dead`. A launcher that writes the handle and only then queues the unit, with no
such process recorded, can have its row judged `dead` when the queueing takes longer than that.

`recover-absent-validate-rows` and `recover-absent-agent-rows` read this evidence through the same
code and in the same order, and refuse wherever the answer above would be `alive` or `unverifiable`:
each first requires the unrestricted host view described above, reads the retained run handles
before and after the process tables and units, and reads the handles' control-group members last. A
validation run can use an agent checkout too, so `recover-absent-agent-rows` judges every retained
run handle whose checkout names the agent row's paths and, like `recover-absent-validate-rows`,
refuses when any handle under `ignored/validate/runs/` cannot be read or parsed.

Audit reports the number of validation rows it judged this way as the liveness phase's
`validation_run_subjects`. A batch removal reads this evidence once while sealing and once more per
slot immediately before deletion. A churning user-systemd snapshot refuses rather than guessing;
rerun the removal. As for agent slots, only `dead` satisfies the reclaim condition, and the exact
owner generation and the full process-use scan must independently agree.

After a validation removal fences its checkout, a fresh scan of this user's processes checks that
none still has its working directory, root, an open file, a mapping or a mount inside it. A process
can fork after any one listing of `/proc`, hand what it holds to its child and exit, so the scan
lists `/proc` again after scanning, scans only the process generations (exact PID and start time)
that the listing added, and repeats until a listing taken after every scan adds nothing. A use it
finds is never forgotten by a later round or retry. A process that exits, or whose PID another
process takes, does not restart the scan: only the newcomer is scanned. The listing is repeated at
most eight times, so a host where new processes keep starting refuses ("did not close"); rerun the
removal. The scan assumes cooperative processes: once the checkout is fenced, a process can only
keep what it already held or inherit it by fork. A process that passes an open descriptor over a
Unix socket to a process already scanned, and closes its own copy before its own scan, is not
detected.

A slot imported from an older state file with no recorded owner identity cannot satisfy the
owner-death condition, even after its heartbeat expires. `recover-unbound-owner` can record what was
inspected but does not turn unavailable process evidence into proof of death. Preserve such a slot
and name it in the migration remainder rather than inventing an owner.

## Per-slot build cache roots

Each slot builds under its own build cache root outside the slot directory (#2946): box launches
export `CARGO_TARGET_DIR=<root>/cargo`, `WRKSLOTS_BUILD_CACHE_ROOT=<root>` and
`WRKSLOTS_BUCK_OUT_ROOT=<root>/buck-out` (#2973 buck-out-cache-root), and the root is
bound writable in the box. The root is derived from the slot name, never stored in slot state:
`<base>/<project>/<slot>/`, where the base is the `build_cache_root` configuration key, else
`$WRKSLOTS_BUILD_CACHE_ROOT`, else `~/agent_scratch/targets` when `~/agent_scratch` exists, else
the feature is off. A `$WRKSLOTS_BUILD_CACHE_ROOT` that is already a slot root of this project —
which is what a box exports — names that root rather than a new base, so `wrkslots` commands
inside a box derive the same roots as the host instead of nesting them again; any other value is
the base. `build_cache_root: "none"` (or
`WRKSLOTS_BUILD_CACHE_ROOT=none`) disables derivation entirely, the rollback switch.
`status` reports the root as `build_cache_root`; `remove` deletes it with the
slot; `clean-caches` measures it as `build_cache_bytes`, deletes its cargo directory, and
empties its `buck-out` while keeping that directory for the redirection that names it.

With `kache: "opt-in"` and a `kache_store` path in the configuration, slot builds also export
`RUSTC_WRAPPER=kache` with `KACHE_RUSTC_PATH_NORMALIZE=0`, `KACHE_CC_PATH_NORMALIZE=0`,
`KACHE_BUILD_SCRIPT_CACHE=0`, `KACHE_CACHE_DIR=<store>`, `KACHE_CONFIG=<store>/kache.toml` and
`KACHE_RUNTIME_DIR=<store>/run` while the shared kache daemon unit is active (`kache_daemon_unit`,
default `kache-engine-449.service`). An inactive daemon, or no `kache_store`, means uncached
builds — the wrapper is never exported without the store it must use, so a build cannot fall
silently to kache's default store — and wrkslots never starts a daemon. Inherited `RUSTC_WRAPPER`,
`KACHE_*` and build-cache roots (`WRKSLOTS_BUILD_CACHE_ROOT`, `CARGO_TARGET_DIR`,
`WRKSLOTS_BUCK_OUT_ROOT`) are never forwarded into a box, so a dirty parent environment cannot wrap
a build, point it at a stale store, or send a slot that has no root of its own into another slot's;
the box exports only its own slot's roots, and `sandbox.env` is applied last and may set any of
them deliberately.
`kache_store` expands a leading `~` and `$USER` or `$HOME`, resolves a relative path against the
project root, and accepts `"none"` for no store. It must not be empty, `/`, the home directory,
the project root, or an ancestor of the project, control, slot or configured validation roots (an active store is bound
writable into every slot box), and while the daemon is active it must already exist as a
directory: the daemon's custody setup creates it, and wrkslots refuses rather than creating or
binding a missing store. List `kache`, `kache_store` and `kache_daemon_unit` in `ignorable_keys`
so an older wrkslots ignores them instead of refusing. One kache store is shared
per filesystem, so compiled artifacts deduplicate across slots while each slot keeps its own
target root. Toggling kache on a populated root refuses by name, because cargo does not rebuild
on a wrapper change: run `clean-caches --only <slot>` first.

The Python full `doctor` checks that identity when kache is opted in: a `kache:` line (and JSON
object) names the store, unit, daemon pid, and whether the daemon provably serves that store --
`fd+env` when an open `index.db` and the daemon's `KACHE_*` environment agree, `fd` or `env`
when only one basis is provable, `mismatch` or `unverifiable` otherwise; an inactive daemon is
a field, not a finding. Only `kache-engine daemon run` in the unit's control group counts as
the daemon (a stale state-file pid is drift, a relative or `~` cache dir is unverifiable), and
the check rides the doctor scan deadline, reporting partial results past it. One bounded,
same-uid `/proc` pass (only wrapper, `KACHE_*`, and slot keys are kept; counts are
host-visible) also names a daemon outside the unit (or of unverifiable membership), an unheld
default store -- a retirement candidate only on a complete scan, unverifiable otherwise -- and
wrappers without the configured store, grouped per session, plus this process and a
`sandbox.env` wrapper. Kache itself is never invoked -- a bare probe can self-spawn a daemon --
and diagnosis deletes and restarts nothing. `doctor --quick` skips the check by name, kache off
pays no scan. Budget, registered bytes, and the GC
trigger are not reported yet (#3067).


## Target routes: zero target folders under worktrees

The environment half of the build cache roots above reaches only boxed slot launches. A nested
worktree (`<slot>/.muse/worktrees/<name>`) is not a slot, a lane started without `--slot` has no
`CARGO_TARGET_DIR`, and several consumers ignore it by design: a launcher that unsets it and builds
in a fixed `target` beside its workspace, a build wrapper that drops it, validation steps that pass
`--target-dir app/target/validation-tests`, and a tool that builds a submodule in place and reads
`target/release/<tool>` from it. The build-output policy is that all of it sits in the central image
with zero target folders under worktrees: symlinks, plus the environment for defense in depth, plus a
guard that refuses a misplaced target (#3472 target-output-enforcement). `python3 -m wrkslots.targetroute`
is that half.

A symlink alone does not last: `cargo clean` and `git clean -fdx` remove the link itself, after
which the next build creates a real directory in the checkout, and a dangling link makes Cargo fail
with "Not a directory". So routing is repaired on use.

```sh
python3 -m wrkslots.targetroute ensure --checkout DIR [--workspace DIR ...] [--route PATH ...]
python3 -m wrkslots.targetroute check  --checkout DIR     # exit 1: each real Cargo output dir and migration leftover
python3 -m wrkslots.targetroute remove --checkout DIR     # one tree root and its links, nothing else
python3 -m wrkslots.targetroute retire --checkout DIR     # unlink the routes below DIR that are provably DIR's
python3 -m wrkslots.targetroute show   --checkout DIR     # the derived tree root
```

- **Derived, almost nothing stored.** A checkout's tree root is
  `<slot cache root>/trees/<leaf>-<hash8>/`, where the slot cache root is the one `build_cache_root`
  derives, `<leaf>` is the checkout directory's name and the hash covers its path relative to the slot
  directory. Each route's store is the same relative path under `routes/` (`routes/app/target`), so no
  two routes can share one. The root carries `.target-route.json` naming its checkout and listing its
  routes, which is what lets `remove` and `--migrate` prove the root is the caller's and bounds what
  `remove` unlinks. `wrkslots remove` deletes the slot's cache root recursively in both editions, so
  every tree root dies with its slot.
- **Routes.** `--workspace DIR` links the `target` beside a Cargo workspace; `--route PATH` names the
  link itself. A route is a canonical checkout-relative path ending in `target` with no other `target`
  component. A route under an uninitialized submodule is skipped, because a link in its empty directory
  would make `git submodule update` refuse.
- **Refusals, by name.** `real-directory` (a non-empty real target: the message gives its size; migrate
  it with `--migrate --floor-bytes N`, which needs no process holding it, no Cargo lock held in
  `/proc/locks`, and N free bytes left on the cache filesystem; it copies, then checks that the copy's file
  contents (SHA-256), links, links to directories and exec bits equal the source's, with the source's names,
  sizes and times checked on both sides of the content read and again just before it is set aside, so a
  write at any of those moments refuses with `migrate-failed`; a directory that cannot be listed stops it
  with `io-error`; it then switches the link atomically and removes the source last, so every file is read
  twice; a crash after the copy resumes from the identical twin under the same checks, a crash after the
  switch leaves a `.target.migrated-<pid>` leftover, and a leftover that cannot be removed is
  `migrate-incomplete`, never "migrated"), `foreign-link` (a link to anywhere but the tree root;
  `--relink` replaces it), `same-filesystem` (the cache base shares a mount or a device with the checkout or
  the home directory, so the central image is not mounted there), `held`, `no-floor`, `below-floor`,
  `marker-mismatch`, `bad-marker`, `orphan`, `bad-route`, `not-a-directory`, `io-error`,
  `misplaced-target`, `lock-timeout`. A marker is trusted only if it is valid UTF-8 and strict JSON (NaN,
  the infinities, a number that overflows to infinity and a lone surrogate escape are refused), an object
  with a `checkout` string and a `routes` list of strings; otherwise it is `bad-marker` in `ensure`,
  `remove` and `retire`, is never claimed, rewritten or deleted through, and the guard refuses the build by
  name. The lifecycle commands' test for an exact link reads the marker's `checkout` only: a marker that
  cannot be read as strict JSON, is not an object or names another checkout makes the link foreign. A checkout whose path is not valid UTF-8 has no tree key: `ensure` refuses it with
  `bad-route` and none of its links is exact. Before anything else, a `.target.migrated-*` leftover beside a
  route whose store is not proved (an existing directory whose marker names this checkout and lists the
  route) makes `ensure` refuse with `orphan`: nothing is created, relinked, replaced, migrated or deleted,
  whatever state the route is in, and the refusal repeats until you restore the leftover or delete it by
  hand. An empty directory, or one holding only Cargo's cache tag and the temporary tag file a build wrapper
  writes before it renames it, is replaced by the link without waiting on any clock: its files are copied
  into the store and the link is swapped in atomically, so a wrapper mid-rename finds its temporary file
  through the link and its rename succeeds; where the system has no atomic exchange, the files are moved
  and the link made, starting over if the wrapper puts something back, and after 20 starts `ensure`
  refuses with `lock-timeout`. A dangling link is repaired.
- **Ignore rules.** A repository's ignore pattern for its target directory carries no trailing slash,
  because a directory-only pattern does not match a symlink; `ensure` also adds an exact line to the
  repository's `info/exclude` (shared by every worktree of it, newline-safe) when a checkout's own rules
  do not cover the link.
- **The slot lifecycle needs no configuration.** Both editions know an exact routed link: a symlink at a
  routed path whose target is the store this configuration derives for that checkout and route, inside a
  tree root whose marker, when there is one, names that checkout. Nothing is followed, so a link whose
  store is gone still counts. It is a kept cache link: `finish` and `audit` do not count it as ignored
  or untracked work (an ignore rule that was lost changes nothing), provisioning never records it, so a
  slot a post-checkout hook routed while it was created, or one recycled with its links kept, still
  finishes after a `cargo clean` removed one, `recycle` keeps it through its clean (the populated
  submodule route `ext/minibeads/target` included), `clean-caches` neither measures, clears nor crosses
  it, and `remove` drops it with its checkout whether or not the store still exists, and whatever
  `WRKSLOTS_TARGET_ROUTE` says. Every other symlink keeps its refusal: a foreign link, a link to a copied
  or moved store, a link into another checkout's root, a link whose marker is corrupt or names another
  checkout; `finish` also refuses a foreign symlink at a path the host lists in `cache_globs` (found on the filesystem, so an ignored parent directory does not hide it), unless provisioning recorded that symlink and it is unchanged. List a routed path in no
  `cache_globs` or `provisioned_allowlist` entry (nothing needs it; a path inside a submodule cannot be a
  glob at all, and a host that still lists the others keeps working: the link is skipped). The stores are
  reclaimed with the slot: `remove` deletes the slot's cache root, tree roots included, in both editions;
  `clean-caches` reports the bytes behind routed links (`routed_target_bytes`), deletes
  `<root>/cargo` and empties `<root>/buck-out`, and never clears a routed store. `retire --checkout DIR` unlinks the routes it can prove are DIR's, whatever the rollback
  switch says, and never deletes a store; no lifecycle command needs it.
- **The guard.** The `shims/cargo` script shipped beside the module, first on a lane's PATH, reads the
  call the way Cargo does (global options with a separate value such as `--color always`,
  `+toolchain`, `-C`, `--config` and `--target-dir` in both spellings, nothing after `--`), asks Cargo
  itself (`cargo metadata --no-deps`) which workspace and which target directory it would use, so
  `.cargo/config.toml`, `--config build.target-dir=...` and `CARGO_TARGET_DIR` are all seen, and then:
  leaves alone a target outside the checkout; refuses (exit 3, `misplaced-target`) a target inside the
  checkout anywhere but under the workspace's own route, however the checkout's path is spelled; repairs a
  missing, dangling or tag-only route; refuses a real directory by name. Commands that never build, and
  `cargo clean`, pass straight through; `cargo install --path` builds in place and is guarded (a registry
  install builds in a temporary directory); an unknown subcommand is treated as building. A Cargo call made
  by a build script or a test binary goes through the shim again and is guarded the same way; two copies of
  the shim on PATH do not exec each other. An internal failure of the guard warns and builds. Its fast path
  trusts a link whose store carries a marker naming the checkout; it does not re-derive the root.
  `WRKSLOTS_TARGET_ROUTE=off` disables the guard and the hook; a fixture that cannot mount a separate cache
  sets `WRKSLOTS_TARGET_ROUTE_ALLOW_SAME_FILESYSTEM=1`, and every call says so on stderr. **Not covered:** an
  alias whose expansion carries `--target-dir`, a `--config <file>.toml` that sets `build.target-dir`, and a
  script that runs the `CARGO` executable Cargo exports into its environment; `check` finds what slips
  through.
- **The hook.** `hooks/target-route/post-checkout`, shipped beside the module, links a worktree made by
  plain `git worktree add`. Install it as the repository's own hook (a symlink at
  `$(git rev-parse --git-common-dir)/hooks/post-checkout` where there is none, or a call from yours);
  do not point `core.hooksPath` at its directory, which replaces the repository's whole hooks directory.
  A submodule initialized later is routed by the shim or by `ensure`.
- **Limits.** Holder detection sees only processes this user can read, never mmap-only use; a build that
  starts after `remove`'s last holder scan can still lose its target. The other edition has no `targetroute`
  command (it recognizes the links; it does not make them) and no `clean-caches`; floors for the cache
  filesystem belong to the build-cache admission work, which this command neither includes nor duplicates.

## Reclaim configured caches

`clean-caches` operates on directories selected by the configured global or per-repository
cache globs, plus each slot's derived build cache. The globs and the default checkout target
are judged with Git, so an Eden checkout contributes neither and nothing inside its mount is
walked; the slot's cargo and buck-out roots live outside the mount and are cleaned on their
derivation alone, links inside them unlinked as leaves and mount crossings refused. Finish and
import journals take the same dispatch. A recycle journal isn't a third case, because its validator
refuses any non-Git checkout and one can't carry Eden at all, while an outstanding `create-eden`
journal still refuses cache cleanup globally, before any slot filtering. It removes those regenerable directories, not a checkout or slot, and therefore does
not require the slot owner or registered liveness source to be dead. A hold still protects the
selected slot and reports `HELD` without deleting its caches.

A name is not enough to make a directory a cache, so `clean-caches` deletes less than its globs
select. Selection itself, with every refusal it raises, is unchanged and is shared with slot
retirement. Of the selected directories, `clean-caches` keeps any that lies inside a package Cargo
unpacked: the directory, or one above it in the checkout, holds Cargo's `.cargo-ok`. A package can
carry a source directory named `target`, and deleting it leaves Cargo unwilling to unpack the
package again. It also keeps a directory that only a glob with a wildcard (`*`, `?`, `[`, or `**`)
selected, unless a build tool marked it as a cache: a `CACHEDIR.TAG` with the standard signature,
or Cargo's `.rustc_info.json`. A glob without wildcards names one path and keeps its plain meaning.
JSON rows list each kept directory and its reason under `skipped`.

Beyond the globs, `clean-caches` also finds cargo target directories
anywhere below a slot root, down to depth 6: a directory holding a `CACHEDIR.TAG` together with a
cargo fingerprint, or a profile subdirectory (`debug`, `release`, ...) holding one. A fingerprint
is the old layout's `.fingerprint` subdirectory or cargo 1.100's
`build/<package>/<16hex>/fingerprint`; an `out` directory alone never counts. The
search never follows symlinks and never crosses onto another filesystem, so nested targets such as
`<slot>/<repo>/target`, `<slot>/temp/<x>/target` and `<slot>/<repo>/temp/cargo-target` are reported
per path and deleted like glob-selected ones; the configured globs still govern non-cargo caches.
The audit cache census doesn't yet match that reach in both editions: Python plans a registered
slot from its checkouts' globs alone and nested-scans only journaled and unregistered slots, while
the other edition nested-scans registered and unregistered slots and plans a journaled slot
from globs alone.

A slot whose gate is running is never cleaned: deleting a running gate's build output fails its
steps or makes them rebuild under memory caps. Before deleting, `clean-caches` reads the gate
admission directory named by `$GATE_ADMISSION_DIR` (the gate runner's default admission
directory when it is unset); a
running or queued ticket whose pid's working directory is inside the slot marks it, and so does
any live gate, validation or cargo build process working inside it. A queued ticket counts as
running, because its gate will build into the slot's caches soon. One read of the admission
directory and one listing of `/proc` answer every slot of the run, whatever their number. Under
`--yes` such a slot is `SKIPPED` with `gate_reason` naming the pid, and its reclaimable bytes stay
in the row; `--only` on it refuses. `--force-running` overrides the rule and is recorded as `force_running` in the
report. The scan can't see a plain buck2 build, though, and adding the token isn't the answer on
its own, because a slot keeps its buck2 daemon and an idle daemon would block every later clean.
Name dead Eden slots one at a time with `--only`, after checking liveness and holders yourself,
rather than trusting a blanket `--yes` to notice a running buck2 build.

With neither selector, the command is a read-only report over all visible registered, journaled, and
unregistered slots. `--only SLOT` is a destructive selector even though it does not use `--yes`; it
may be repeated, emits rows only for the named slots, and refuses if any name cannot be attributed.
`--yes` instead selects every unheld slot. The two selectors are mutually exclusive. `--exclude SLOT`
may be repeated with `--yes` or the read-only report to keep named slots untouched (reported as
`EXCLUDED` with `exclude_reason`); it cannot combine with `--only` and refuses if any named slot is
unknown. Human output is
the default; `--format json` emits the same typed actions, paths, allocated-byte counts, and total
removed bytes for automation.

Every form takes the exclusive project locks while it reads control-plane state and resolves holds,
replaying each machine's event log once for all of that machine's slots. The read-only report then
releases those locks before it measures cache trees, so a long walk does not block other slot
mutations. Its rows are a snapshot: a slot that changes or disappears during the walk reports
`BLOCKED` with its error, and a hold placed after the locks were released is not reflected. `--only`
and `--yes` keep the locks through measurement and removal.

```sh
wrkslots clean-caches --format json
wrkslots clean-caches --only slot01 --only slot02 --format json
wrkslots clean-caches --yes --format json
wrkslots clean-caches --yes --exclude slot01 --format json
```

Targeting is narrow at the storage layer, but authority checking remains global. Before mutation,
`--only` still checks partial control-plane writes and replays every authoritative
`EVENTS.<machine>` shard so an event-only slot or recovery operation cannot be hidden by a stale
compatibility view. It then avoids checkout, Git, and cache-tree traversal for unselected slots. A
global validation runs `_assert_record_paths` for every active row, including unselected rows, so
stored paths cannot escape their managed roots. A scoped `CREATE.*.journal` or
`FINISH.*.journal` carries its length-framed machine and slot in the filename; wrkslots still reads
the complete bounded journal, validates its shape, and requires an exact match with append-only
progress evidence before skipping its checkout, Git, and cache inspection. An unscoped compatibility
`ACTIVE.<machine>.journal` does not carry a slot, so wrkslots performs the ordinary bounded journal
read and validation to discover its target before deciding whether it is selected. A malformed or
ambiguous journal cannot be attributed safely and therefore refuses.

The report is bounded by the configured project and the repositories named by readable rows; the
configuration is not a host-wide Git-worktree registry. Cache globs are operator declarations, not
automatic proof that matching bytes are regenerable. Tracked overlap, unsafe paths, and nested Git
metadata under a selected cache root refuse cleanup. In report-only mode, malformed or otherwise
uninspectable unregistered directories remain visible as `BLOCKED` rows. With `--only`, unselected
rows are intentionally omitted from output and their cache trees are not traversed; global event,
active-record path, and complete bounded journal/provenance checks still run.

### Nested Git repositories in a completed validation's caches

Completed validation removal (`remove --validate-complete` and `remove-validate-batch`) deletes a
nested repository in a configured cache whatever it holds: commits, a stash, uncommitted or
untracked files are not examined, because the rest of the checkout goes with
`git worktree remove --force`. It still judges each repository, before deleting anything, on
whether deleting it reaches outside the cache, and refuses with the same message as an agent
removal (`cache directory contains nested Git metadata: <path>: not provably disposable: <condition>`)
when `.git` is a file or a symbolic link, Git cannot open the repository or reports another
repository or common directory, its config or config.worktree sets `core.worktree` or an include,
or it registers linked worktrees or holds submodule repositories under `.git/modules`. It judges
every cache again just before deleting, and the deletion checks that each `.git` is the directory
it judged. The slot-removed event lists each deleted repository with `contents_judged: false`.
Removal of a validation slot without `--validate-complete` still refuses any nested `.git`. Audit
judges a validation row's caches the same way, so it predicts this removal.

### Raising the validation census bound: `--census-seconds`

The shared process census of a validation removal is bounded: 120 seconds for one slot plus
60 seconds per further slot in `remove-validate-batch` (540 seconds for eight), and 120 seconds
for `remove --validate-complete`, `remove --validation-proof-manifest`,
`recover-ownerless-validate-batch`, and `classify-ownerless-validate-batch`. The bound stays
finite by default. On a saturated host where the census legitimately runs slower, raise it for
one invocation with `--census-seconds SECONDS`, for example
`wrkslots remove-validate-batch --census-seconds 1200 ...`. The flag may only raise the bound:
a value below the computed default refuses, and no value above 3600 seconds is accepted.
Without the flag nothing changes. A census that still exceeds the raised bound refuses with a
message naming the rerun, such as "rerun with --census-seconds 240 to allow a slower census".
A grouped item whose fresh census or deadline check refuses rolls its prepared finish back
first, fence included, so the rerun that message invites doesn't meet its own journal or the
batch seal. A rollback that can't prove its conditions keeps the journal instead, and the
refusal names `wrkslots recover` as the next step.

### Raising the nested-worktree scan bound: `--scan-seconds`

Before deleting anything, a removal scans the slot for an undeclared nested linked worktree
(a `.git` file whose gitdir lives under a `worktrees` directory). The scan never descends
across a mount boundary: the slot's own Eden checkouts are pruned (only their root `.git`
file is probed), a declared Git checkout on its own mount is walked as usual, and any other
mount point inside the slot refuses the removal by name with the declare-or-move remedy,
deleting nothing. A directory or entry the scan cannot list or inspect refuses with a
restore-access remedy (or, when it fails with a dead-FUSE errno, ENOTCONN or EIO, with the
dead-mount remedy); that includes an entry that vanishes mid-scan, a slot directory already
missing when the scan starts, and a `.git` marker that cannot be stated. The
scan is bounded by a CPU hang backstop of 600 CPU-seconds (about 49x the scan measured over
a 255,100-directory tree); raise it for one invocation with `--scan-seconds SECONDS` on
`remove`, `remove-validate-batch` or `retire-pending`, for example
`wrkslots remove SLOT --validate-complete --scan-seconds 1200 ...`. The flag may only raise
the default: a value below 600 refuses, and no value above 3600 seconds is accepted. An
expired backstop refuses (nothing is deleted) and names the retry; it cannot interrupt one
blocked syscall (an lstat into a hung FUSE daemon). Progress is reported on stderr every
4096 directories. The other edition applies the same bound and mount rule; its refusal text
points at this flag in this edition.

A validate slot backed by the worktrees image is deleted subvolume-first: after the census and
fence, the bind is unmounted, anything sitting underneath it refuses (the bind is restored and
nothing is deleted), the slot's whole subvolume is deleted with `btrfs subvolume delete` — which
itself refuses nested subvolumes, so it cannot reach outside the slot. No `git worktree prune`
runs and no branch is deleted (#2392). After the delete has returned, exactly this checkout's Git
registration is retired in every repository that registers it (`registration-removed:`), the
same exact retirement as on the file-by-file path below; one that cannot be retired is reported
`registration-pending:`. Each branch stays and is reported `branch-pending:` (#2406). Recovery
of an interrupted removal does the same once the checkout is proven gone. With a worktrees image,
"proven gone" means that this project's image is mounted at its configured place (btrfs from a
loop device backed by the project's image file; in the direct layout, the validate directory bound
from the image), and that the slot's subvolume is absent from it. A lookup of that place must reach
the image mount itself (the topmost mount there by the mount-id chain, with no other mount laid
over it or over one of its parents); the directory that holds the slot is opened and must be on
that same mount, and the slot's names are looked up through that open directory. A mount at the
slot path itself counts only if it is the slot's own storage (its bind of the image subvolume, or
its per-slot image shown from its root), is what a lookup of the path reaches, and the checkout is
absent when looked up through it. Plain-directory slots need the same kind of proof: the
directory holding the slot must be on the control directory's own mount, nothing may be mounted on
the slot directory, and the checkout must be absent at both the fenced and the canonical path; a
missing slot directory or parent is judged at its nearest existing ancestor, which must be on that
same mount. A slots directory on a different file system from the control directory therefore
always refuses (fails safe). A per-slot image record whose image file is gone refuses, and so does
any bind record, whatever its name, whose target is the slot's fenced or canonical path. Otherwise recover refuses
`checkout-not-proven-deleted` and changes no lock or registration. The per-file emptying walks are skipped, so a
large validation tree goes in one operation instead of file by file. Slots without that backing
(per-slot disk images, plain directories, and image slots with initialized submodules) keep the
file-by-file path: `git worktree remove` in the recorded repository, then, in every other
repository that registers the same checkout, exactly that checkout's registration is retired and
nothing else (#2392): only the administrative directory whose `gitdir` names this checkout's
fenced or recorded path, unlocked, with the path still missing; it is moved out of
`.git/worktrees/` (to `.git/wrkslots-retired-worktrees/`), the path is checked again, and only
then deleted, never through a symlink or across a mount. A locked one, or one whose path exists
again, is kept and reported `registration-pending:`. The directory moved must be the one inspected:
it is re-read after the move, and anything unexpected (a reused name, a lock taken meanwhile, an
error) moves it back; retirements in one repository take turns. If its name was taken again it is parked as `<name>.<hex>.kept` in
`.git/wrkslots-retired-worktrees/`, which wrkslots reports and never deletes. A retirement deletes
the directory only after writing a proof marker (`<name>.<hex>.proven`, its device and inode)
once every check after the move passed. A leftover from an interrupted retirement is deleted later
only when that marker names it, no veto (`<name>.<hex>.veto`, written when a marker cannot be
removed) stands beside it, it is unlocked, and its path is still missing. Anything else goes
back to `.git/worktrees/`, so the next retirement proves it again. No removal route runs a repository-wide
`git worktree prune`, which would also drop other slots' unlocked registrations whose paths are
unavailable at that moment (an unmounted image). `reap-stray-worktrees` runs no prune either, and
retires no absent registration at all: a stray has no slot record, so a deleted checkout
cannot be told from another project's checkout hidden behind storage this registry does not
record (a per-slot-image registration carries no lock). The absence, lock and submodule
proofs only name the row -- `retained-absent-unowned` for a proven absent, unlocked,
unowned registration, with the remedy (restore or mount it, or have the owning project, or
an operator who can prove the deletion, retire exactly that one); `retained-locked` for a
locked stray, which is never unlocked by reap; `retained-registration-kept` with the reason
for any other kept entry; `reaped` only for a registration already gone when rechecked.
Only a clean, present, unlocked stray at its listed HEAD is removed, after a HEAD rescue
ref and the guards again, with a plain `git worktree remove` (never `--force`) read back
afterwards: dirty or untracked work, which the rescue ref does not cover, is
`retained-dirty` by name with its remedy (commit, stash, or copy it out, then rerun), in
the dry run as in `--apply` -- index-hidden work included, since `git status` and a plain
remove both pass over edits under an assume-unchanged or skip-worktree bit (clear the bit
first, as the row names). Ignored paths are regenerable and go with a clean checkout,
and Git itself refuses a checkout containing submodules. The storage-proof classification
runs in the Python edition, so the soak wrapper routes `--apply` there; the other edition
keeps and names absent strays the same way without it. Reap judges absence in the caller's
mount view, so run it where the slots' mounts are visible. `--apply` holds the mutation
locks from its journal and ownership reads through every removal, in either edition, and
refuses while a mutation journal is outstanding.

### Prompt, deterministic teardown: `--unit-proof` (#2392)

`wrkslots remove SLOT --validate-complete --unit-proof --coordinator-pid P --expected-generation G`
removes a validate slot on a worktrees-image bind with no process census, and the command returns
within a fixed bound whatever the kernel does.

In plain words: normal removal reads no /proc; crash recovery keeps one process walk until #2519.
A normal removal never lists `/proc` and never scans other processes. It still reads a few named
entries: its own (`/proc/self/mountinfo`, `/proc/self/stat`), the boot id, the load average for
the result line, and the `stat` of each task listed in the validation's own cgroup when the kill
reports what remains. The one process walk is the helper check of crash recovery, described below.

Every step that can block in the kernel (the kill and its wait, each privileged
`umount`/`mount`/`btrfs` helper, every read of this process's mount table, and in recovery the
helper check and the private-admin inventory described below) runs in a child process. Creating
the child is the one synchronous step; every wait after it, feeding the child its input
included, goes through `poll()` against the step's deadline. At the
deadline it sends SIGTERM, then SIGKILL, waits a fixed 2-second grace, and then ABANDONS a child
it could not reap (one in uninterruptible sleep), reporting it by pid and start time. A
privileged helper that times out is always treated as abandoned, since its root command can
outlive `sudo`. After an abandonment the command makes no further mount or mount-table call, so
the bind state is left unknown, and it refuses by name with nothing deleted on incomplete
evidence. A result is framed and bounded; one over its bound or cut short is refused as
incomplete evidence, never read as a shorter result.

A helper that can change state (the kill, and a privileged `mount`, `umount` or `btrfs subvolume
delete`) is written into a journal BEFORE it starts, with state `launched`, its command line, boot
id, time, and a random launch token that its bootstrap also carries in its own argv
(`--launch=TOKEN`). If that record cannot be written, the helper is not started. Every helper,
the kill included, is written into the slot's finish journal (`x.removal_policy.abandoned`),
which exists, with the slot held, before the first of them runs. A finish journal that still
records a helper is never cleared, so the hold stays with it. The bootstrap reports its pid and
start time and then waits. It
runs the privileged command (or the kill) only after that identity is journaled (state `bound`;
exec keeps both) and it has been sent its go. If the command dies before that, the bootstrap reads
end-of-file and exits without running anything; if the identity cannot be journaled, the
bootstrap is killed before it acts. The entry is dropped when the helper ends, and marked
`abandoned` when it times out.

The bound is on the command's return, not on how long an abandoned helper lives. The step bounds
are listed below; the command's total is their sum plus 2.5 seconds per helper.

What the command still does itself, and can therefore be held by: the registry and control-file
I/O (journal, events, hold) and the preflight every removal runs (owner liveness reads, bounded
Git subprocesses, the admission checks below). A hung control filesystem blocks every wrkslots
command the same way.

**Admission.** Before any target is sealed, killed, held or fenced (the batch writes its own
empty seal journal first), the row must be a Git validate row on a worktrees-image bind with its
bind record: not Eden, not a per-slot disk image, not the direct layout. The bind's identity
must be consistent (the record names one subvolume directly under the image root, and a live
bind shows exactly that subvolume), and no checkout may carry an operator's Git lock in any
repository that may register it (the set the delete step's own lock check uses); a lock state
that cannot be read refuses too. Every
gitlink in the checkout's index is classified: an absent or empty directory (an uninitialized
submodule) passes, and so does one whose Git directory lies inside the superproject worktree's
own Git directory (Git's default for a linked worktree, `.git/worktrees/ID/modules/NAME`, nested
ones too). Anything else refuses `slot-not-unit-proof-placed` by name: a linked worktree of
another repository (shared admin), a repository inside the checkout, and anything that cannot
be classified (a `.git` that is unreadable, malformed or points nowhere, or files with no
`.git`). The delete step checks the same again. What needs the bind down (content beneath it,
the unmount's `EBUSY`) can only refuse there, after the fence, which is then rolled back.

The three steps below are the delete step's, in this order, after the hold, the finish journal and
the path fence. Before step 1 the delete step checks the Git locks again, in every repository that
may register the checkout, at its fenced and its recorded path; this is the same strict check as
admission, and an unreadable lock state or an uncertain repository refuses. A recovered teardown
takes the same steps in the same order.

1. **Kill.** `cgroup.kill` on the validation's slice `validate-SLOT.slice`, then a wait driven by
   `cgroup.events`, at most 60 seconds, for it to empty. Removal of the cgroup counts as empty.
   Past the bound: `cgroup-not-empty`, listing the remaining tasks and their states. An absent
   slice (the validation was not launched under it) prints `slice-absent: kill skipped`, and the
   later steps still run. The step's helper itself has 65 seconds (`kill-timeout`). systemd nests
   slices by dash (`validate-fresh-1.slice` lives under `validate-fresh.slice`) and `cgroup.kill`
   kills the whole subtree, so before any kill the step refuses with `slice-has-child-slices` when
   another active validate slot's name extends this slot's by a dash (a slot `fresh` beside
   `fresh-1`, or `validate` beside `validate-x`), or when the slice's cgroup holds child slices.
   Nothing is killed, unmounted or deleted, and the sweep does not re-attempt it.
2. **Unmount the host binds once, never lazily**, both when the path fence moves the bind and
   when the delete step takes it down. `EBUSY` means some process in this mount namespace still
   has its directory, root or an open file beneath the checkout:
   `checkout-in-use-through-host-path`. No holder scan and no retry run. Every host view of the
   bind is found by the mount table's device and subvolume root, not by the recorded path, so an
   alias bind of the same subvolume is unmounted too. The step, with its mount-table reads, has 30
   seconds (`unmount-timeout`).
3. **Delete** the subvolume with the existing `sudo -n btrfs subvolume delete`, which is O(1);
   the step has 125 seconds (`delete-timeout`, `delete-refused`). An abandoned delete may still
   complete after the command returned; the result says so.

**There is no pass over other mount namespaces, and this is the accepted residual.** A process
outside the validation's slice may hold its own copy of the slot's mount in another mount
namespace: a sandbox, container or session namespace created while the slot was mounted. When
that copy is a slave copy (the usual default), the host's unmount in step 2 removes it too. When
the process made its copy private, the copy stays, and nothing in this teardown sees it. The
kernel refuses neither the unmount nor the delete because of it, so the teardown goes ahead and
that process loses its checkout: its copy then shows an empty directory, and writing there fails.
No other slot is affected. A validation's own processes are in its slice and are killed in step 1
before any of this. An earlier version of this teardown ran a pass that looked for such copies.
It was dropped because finding them means scanning every process's mount namespace through
`/proc`, and normal removal reads no `/proc` process table.

**Open question: the space of a deleted subvolume while a stale copy remains.** Whether btrfs
gives back the space of a deleted subvolume while such a private copy still exists is not
proven. One observed data point, from a real pass on 2026-11-28: a reclaim, run as root, of 24
old validate subvolumes deleted 15 (36,891,334,055 bytes listed), refused 7 (their owning lane
was live), kept 2 (no provable owner) and found 0 busy. About two minutes later the image's used
space had gone from 533.84e9 to 498.08e9 bytes (-35.76e9, about 97% of the listed bytes), and the
trim of the slots image then took the filesystem holding the image from 506.83e9 to 556.63e9
bytes. So for those entries nothing pinned the freed space: not pinned in practice here. That is
NOT a proof for a stale private copy, since none was shown to exist in that pass. Until the
question is settled, treat the space of a subvolume deleted under a stale private copy as
possibly still in use until the last process holding the copy has exited.

That delete is the teardown's only deleter of checkout files, including when `wrkslots recover`
finishes an interrupted teardown. It runs no `git worktree prune` (which is repository-wide) and
deletes no branch. After the delete has returned, exactly this checkout's Git registration is
retired in each repository that registers it: only the administrative directory whose `gitdir`
names the checkout's fenced or recorded path, moved out of `.git/worktrees/` and deleted after
the path is checked again, never through a symlink or across a mount; it is reported as
`registration-removed:` and counted (`registration_removed=N`). One that cannot be retired
(locked by someone else, its path back) stays, reported as `registration-pending:` and counted
(`registration_pending=N`). Each branch stays, reported as `branch-pending:` and counted
(`branch_pending=N`, cleanup in #2406). A private submodule's Git directory lives inside its
superproject's registration and goes with it; one inside a registration that stays is named with
its size, `submodule-admin-pending: PATH bytes=N` (the size is measured within its own 10-second
bound, else `bytes=unknown`) and counted (`submodules_pending=N`). A `slot-state` home of the slot is kept, reported as `state-home-kept:`
(`state_home=kept`). These are retained on purpose; they are not reclaimed. A state outside the
teardown's proof -- a checkout whose Git registration is gone, unexpected entries in the fenced
slot, a leftover fenced path that is not exactly the empty mount point the delete left -- is
`outside-proof-retained`: everything is kept for a person (never swept).

**An interrupted teardown stays a unit-proof teardown.** Before its finish journal is written the
teardown holds the slot (`wrkslots status` shows `held=yes`, reason "unit-proof teardown of
generation G in progress (#2392) ..."), and the journal itself records the policy in its
forward-compatible extension slot (`x.removal_policy`; its `accept_unreadable` member is kept
for compatibility and is always empty). `wrkslots recover` resumes such a journal in unit-proof
mode only (one-shot unmounts, no fallback); any other finish of it refuses by name, and so does
an older wrkslots, whose `recover` refuses the held slot. The journal also records the bare host
directory the fence saw beneath the bind (`x.removal_policy.fenced_underlay`). After a crash
between the subvolume delete and the removal of that empty directory, recovery removes it only
when it is exactly that directory, then completes, reporting each private submodule Git directory again
from the retained registration. That inventory runs in a child, bounded (4096 entries, 16 levels
and a 60-second wall backstop) and never following a symlink. When it cannot be completed it is
reported as unknown with its reasons (`submodule-admin-inventory=unknown: ...`,
`submodules-pending=unknown`), never as a shorter count; nothing in the registration is deleted
either way.

Recovery first checks, in a child, whether each recorded helper (launched, bound or abandoned)
still runs. This check is the one process walk on the unit-proof route: it lists `/proc` once
and reads each process's command line. It runs only in crash recovery, and only when the finish
journal records a helper; a normal removal never runs it. It stays until #2519 replaces it with
a lifetime lock that a helper holds while it runs. A helper counts as running when, on the same
boot:
- a process is alive with its bound pid and start time;
- a process carries its launch token (a bootstrap, before or without exec); or
- a process is running its recorded command line (the root command can outlive `sudo`).

An unknown boot id counts as still running. So does any process whose command line is
unreadable, or empty (after bounded re-reads, since an exec in progress reads empty for a moment)
without proof that it exited, is exiting or is a kernel thread. While a helper may still run,
recovery refuses `helper-still-running` and does nothing else (no restoration, no mount call).

Once they have exited, recovery clears the record and re-derives the state: the bind is
re-established where the subvolume still exists. Recovery of a present checkout then re-enters
the delete step, which runs the same proof as the teardown in the same order: the lock check,
the kill (recorded in the finish journal), the one-shot unmount and the delete. It runs no
process census.

The batch's seal journal records the policy too (`x.removal_policy`, written with the seal), so
every later seal recovery follows it, whatever process runs it. Under this policy no ordinary seal
recovery or seal liveness check runs an operator process scan, and no step lists `/proc` to size
an unused census budget. The one exception is the explicit operator override `wrkslots recover
--override-unjudgeable-seal`, which still runs that scan before it retires a seal. A sealed target
that is absent while its row remains, with its coordinator not proven dead, stays until that
coordinator has exited.

An older wrkslots that meets an interrupted teardown keeps the seal: its seal recovery is paired
with the held finish journal, and its `recover`, `remove` and `create` refuse. On the tested older
release, its `unhold` also refuses while the seal exists, and so does `recover
--override-unjudgeable-seal`. No releasing sequence was observed. An older reader is not bound by
this policy, though, so an operator's explicit override on another older release remains a policy
concern, not a guarantee. The hold is released only under the
registry locks, at the end of the command that completed the teardown, or of the one that ran
or resumed it and was refused with the slot unchanged, when no finish journal is left for the
slot; `wrkslots unhold` refuses it by name while
the journal exists, unless given `--release-unit-proof-hold` (printed on its result line), which
lets an older wrkslots finish the teardown the ordinary way.

A slot that cannot take this path (Eden, a per-slot disk image, the direct layout, no bind, a
shared or embedded submodule) is refused as `slot-not-unit-proof-placed`. There is no file-by-file
fallback. Every refusal before the delete re-establishes the bind and deletes nothing; a refusal
after it (a bind record or journal that could not be written) says the subvolume is already
deleted and never re-binds it. Each teardown prints one
line, for example:

```text
unit-proof slot=validate-fresh-... result=retired at=2026-11-28T15:00:00+00:00 load1=241.3 kill=killed kill_wait_s=0.01 unmount_s=0.05 delete_s=0.2 referenced_bytes=31457280 registration_pending=0 registration_removed=1 branch_pending=1 submodules_pending=0 remove_s=3.1
```

**The result names are a stable interface: new ones may be added, none is ever renamed.** They
are `retired`, `cgroup-not-empty`, `checkout-in-use-through-host-path`,
`checkout-mounted-in-another-namespace`, `namespace-scan-incomplete`, `namespace-unreadable`,
`delete-timeout`, `delete-refused`, `slot-not-unit-proof-placed`, `teardown-stuck`,
`refused-before-proof` (a lock, journal or preflight refusal before the teardown's own steps, or
a step not attempted after an abandoned helper), `outside-proof-retained`, and, since #2392's
supervised steps, `kill-timeout` and `unmount-timeout`, and `slice-has-child-slices`. Since the
namespace pass was dropped,
`checkout-mounted-in-another-namespace`, `namespace-scan-incomplete` and `namespace-unreadable`
are no longer produced; they stay on this list because no name is ever removed or reused.

`wrkslots sweep-validate-teardowns --coordinator-pid P` re-attempts exactly the slots whose last
unit-proof result was transient, once each per sweep, with the same bounds. A slot that fails
three sweeps in a row is reported as `teardown-stuck` and left for a person; every failed
attempt counts once, including one refused before the teardown began, and each sweep line names
that attempt's own result. The last results are kept host-locally in
`$XDG_STATE_HOME/wrkslots/validate-teardowns/` (default `~/.local/state`), one file per slot,
outside the registry and the control directory; a state directory that resolves into the control
directory is refused before anything is written.

What the proof assumes, as the census does: the owner's other processes cooperate. These are
not detected:
- a same-UID process that reaches into a running validation through `/proc/PID/root`, `cwd` or
  `fd`, or ptrace, and keeps a reference;
- a hold through the worktrees image's own root path, which only wrkslots uses;
- a private copy of the slot's mount in another mount namespace (the accepted residual above),
  including one in a mount namespace with no live process.

## Slot-state homes

A slot's private state home (`slot-state/<slot_type>/<slot>` under the control
directory) is reclaimed by `wrkslots remove` together with the slot itself:
removal refuses while a live process uses the home, and any git repository in
the home whose HEAD no remote-tracking ref holds is first kept as a verified
salvage bundle under `wrkslots-salvage/state-home/`. The home is retired by
identity, never deleted by name (#2392): under the registry locks, a home whose
slot name is active again is kept; the path from the control directory down is
opened component by component, each a real directory (never a symlink) on the
control directory's own mount; a mount point at or beneath the home refuses;
and the home is renamed to `slot-state/<slot_type>/.reclaim-<slot>-<token>`.
After the locks the renamed tree is deleted descriptor by descriptor, never
following a symlink or entering another mount. Anything refused is kept and
reported as `state-home-kept:`, and the removal itself still completes. The
unit-proof teardown keeps the home (it deletes nothing outside the slot
subvolume). Homes left behind by
slots that were already removed are listed by `wrkslots reclaim-orphan-state`
(read-only plan by default, keyed to the archived slot records);
`wrkslots reclaim-orphan-state --apply` reclaims them under the same gates,
and refuses while the retire freeze is set. A renamed home left by a crash
between the rename and the deletion is listed as `quarantined-leftover` and
deleted by `--apply` with the same bounded walk.

## Handoffs and retirement

Write a new handoff outside the checkout while its exact owner is still live:

```sh
wrkslots write-handoff SLOT --agent AGENT --owner-pid PID \
  --expected-generation N --from-file /path/to/HANDOFF.md
```

The input must be a regular UTF-8 file outside every Git working tree. This prevents a tracked,
shared repository document from being mistaken for slot-specific retirement intent. Direct-child
`HANDOFF.md` discovery likewise refuses a Git-tracked file; an untracked direct-child
file remains readable for migration.

The bounded UTF-8 contents go to a generation-bound control-plane sidecar, so writing the handoff
does not make a clean checkout dirty. The sidecar records the source classification, absolute path,
and exact file identity alongside its bytes. Before exposing a publication temporary file,
`write-handoff` records an owner-authenticated intent containing that complete deterministic
envelope; only exact canonical verification records completion. Reads accept the sidecar only when
both events match it. The sidecar is immutable once a `handoff-read` with `retirement_enqueued` has been recorded for its generation or an owner-release is in effect for it; `finish` still refuses every tracked,
untracked, or ignored checkout change. In particular, it does not exempt a pre-sidecar `HANDOFF.md`
inside a flat-layout checkout.

Before a `handoff-read` with `retirement_enqueued` has been recorded for its generation and
while no owner-release is in effect for it, the exact owner may replace its checkpoint with
`write-handoff SLOT --agent AGENT --owner-pid PID --expected-generation N --from-file
/path/to/HANDOFF.md --supersede-own-checkpoint --reason TEXT` (`--reason` is required). The command
proves the caller still owns the slot, refuses unless the occupying sidecar is its own completed
schema-2 `write-handoff` publication with no outstanding intent, no `handoff-read` with
`retirement_enqueued` for this generation, and no owner-release in effect, then advances the
generation by one, records one
`handoff-checkpoint-superseded` event, and publishes the new bytes at the new generation in the
same invocation. A flagged re-write whose bytes and source provenance are byte-identical to the
completed checkpoint instead completes in place: it returns the same success output as an
unflagged byte-identical re-write, with no generation advance and no new events. The superseded
checkpoint sidecar stays on disk as audit evidence; only the new
generation is readable for retirement. Once a `handoff-read` with `retirement_enqueued` has been
recorded for a generation or an owner-release is in effect for it, the sidecar stays absolutely
immutable, and the coordinator remedy for a slot whose read was retirement-enqueued remains
`supersede-handoff`. If a flagged write crashes after recording the superseded event but before
publishing the new generation, a `read-handoff` at the new, sidecar-less generation refuses and
names the superseded checkpoint's `superseded_sidecar_sha256` and its sidecar path, which remains
on disk for manual recovery; the exact owner's retry at the new generation publishes as usual.

A linked worktree of another repository nested inside the slot directory does not stop
`write-handoff`: it warns loudly, naming the repository and path, and records both in the
sidecar's `foreign_checkouts`. Removal and retirement still refuse such a slot. Declare the
worktree with `wrkslots adopt-checkout SLOT --repo <name>=<path> --coordinator-pid PID
--expected-generation N` — it verifies a clean linked worktree of a known repository and adds
it to the slot record, after which removal salvages and archives it like any declared
checkout — or move it out of the slot with `git worktree move`.

`wrkslots read-handoff SLOT --coordinator-pid PID` prints the exact sidecar contents and durably
enqueues that slot generation for later retirement. Reading never removes the sidecar, an existing
checkout file, or the slot. If no sidecar exists, the command copies a direct-child `HANDOFF.md` into
the sidecar without moving or unlinking the old file. If both exist, their bytes must agree.
The command does not hold the state lock while it writes up to 1 MiB to the caller: it snapshots the
exact generation and file identity, writes and flushes the bytes, then reacquires the lock and
revalidates both before recording the read. A failed flush or concurrent change records no new read.
When the checkout file genuinely changed after an earlier read, ordinary read refuses and keeps
both copies. Published sidecars are immutable once a `handoff-read` with `retirement_enqueued` has been recorded for their generation or an owner-release is in effect for it: the deprecated adoption option also refuses, so no
command silently replaces either artifact once such a read has been recorded or a release is in effect. Before any such read and while no release is in effect, only the exact
owner's `--supersede-own-checkpoint` write above may advance past its own checkpoint. An operator must preserve and reconcile the disagreement
outside this destructive workflow before a fresh slot can provide new retirement evidence.

Inspect the queue with `wrkslots retirement-queue --format json`. A coordinator may attempt a
bounded group with `wrkslots retire-pending --limit N --coordinator-pid PID --format json`. A
candidate carrying a blocked reason -- a coordinator hold, a recorded owner the liveness authority
reports alive (unless it released the slot, or `--include-owner-consented` is given and step 6
above holds), or a missing or drifted handoff artifact -- is never attempted: it is reported
retained with that named reason, writes no attempt event, and does not consume the batch limit.
Each remaining item runs the ordinary removal state machine independently; fresh heartbeat,
process use, changed handoff, dirty or unpublished work that cannot be salvaged, remote mismatch,
or path-fence race retains the slot in the queue. Successful archived removal clears its sidecar.
Attempt events rotate attempted entries behind never-attempted and less-recently-attempted
entries, so one retained slot cannot starve the rest of a bounded queue.

Nothing runs that queue on a schedule by itself. `wrkslots finisher` is the scheduled runner:
with no flags it is a dry run that reports the queued and expired-unhanded candidates it would
attempt, the TTL teardown-rung candidates, and every skipped slot with its named reason, changing
nothing. `wrkslots finisher --apply --limit N --coordinator-pid PID` delegates to
`retire-pending` (including expired-unhanded slots), so every removal guard still runs and the
coordinator-ancestry requirement still applies: run the apply form from the coordinator's own
process tree. An unattended timer can only produce the dry-run report. Example user units and a
scheduled-tick reminder that prompts the coordinator to apply the hourly report ship with the
package examples (`wrkslots-finisher.service`, `wrkslots-finisher.timer`, and the tick
reminder file beside them); enable them per host only after reviewing the first dry-run report.
TTL teardown candidates are reported, never applied by the finisher: teardown rescues to dated
refs under its own policy and stays an explicit operator decision. Teardown itself refuses a
live owner, a hold, an unread handoff, and any process still using the tree.

When a live lane goes on using a slot its predecessor handed off for removal, the coordinator --
not the lane -- voids the queued entry with `wrkslots supersede-handoff SLOT --agent AGENT
--owner-pid PID --expected-generation N --coordinator-pid PID --coordinator-authorized --reason
TEXT`. It refuses unless the slot is a handoff-read retirement candidate, the new owner PID is
live, and a process in its tree is using the slot (a cwd, descriptor, mapping or mount inside
it). The row is rebound to the new agent, the generation advances (orphaning the superseded
read), and the supersession with its evidence is recorded in the event log. Holds, checkouts and
handoffs are untouched, so a held slot stays held under its new owner. Lock contention is deferred; corrupt,
partial, or indeterminate state stops the batch and requires recovery instead of being mislabeled as
retained. A defect in one item's own storage that removal finds in its first check, before it
changes the slot, such as an active row whose slot directory is gone or a Git worktree registered
inside the slot, is reported as could-not-determine with recovery required. The batch then goes on
to its next item, but only after it reads the registry again under the lock and finds no partial
update, no mutation journal, and the item's row exactly as that check read it; any refusal while it
does so, including a registry file it cannot read or decode, stops the batch, which still reports
what it did. The same defect found at a later step of removal, after it has written the registry,
stops the batch.

A host can be frozen against every retirement and removal with `wrkslots freeze set <reason>`
(or the `retire_freeze: <reason>` config key). While frozen, `retire-pending`, `remove`, the
remove batches, and `clean-caches` refuse with code
`retire-freeze` and the freeze reason for every caller, including `--coordinator-authorized`;
read-only commands keep working. `wrkslots freeze status` reports the state and source, and
`wrkslots freeze clear` removes the marker (a config-key freeze remains until the key is removed).

Every `could_not_determine` row is a stable verdict, not a fresh failure on each run. It carries
`reason_code` (one of `target-storage-drift`, `unchanged-confirmation-failed`, `state-error`,
`refusal-classification-failed`, or `unknown-error`), the human `reason`, and a `remedy` naming
the command or condition that resolves it. `retire-pending` emits at most one row per
(machine, slot, reason_code); a periodic caller should dedupe on that same key and report each
verdict once, acting on its `remedy` instead of re-reporting it as a new failure.
Sidecar cleanup atomically renames the exact inode into content-addressed retired control
storage and never unlinks that retired pathname, so a same-UID replacement cannot be mistaken for
the acknowledged artifact. A direct-child checkout handoff is likewise moved by no-replace into an
identity-bound retired path before its fenced slot is removed; pathname recreation preserves both
copies and refuses. The exact handoff bytes remain in append-only history.

## Handing a slot to the successor of a dead owner

An agent can die and come back: the host reboots, or a supervisor resumes the same conversation in a
new process. The slot still names the dead process generation, so its liveness evidence says
nothing about the agent that is working in it again. `transfer-owner` binds the successor:

```sh
wrkslots transfer-owner kvm-20261012 --agent kvm --owner-pid 4242 --expected-generation 1
```

It refuses unless the recorded owner is provably dead (its boot ended, or its PID exited or was
reused) or none is recorded, the agent name and generation match, and the generation was not
released with `release`. The successor must be in the invoking process ancestry (the agent
transfers its own slot), or run inside this slot's own box: a control group under the slice `run`
and `shell-command` create for the slot (`wrkslots-LABEL.slice`, or `PREFIX-wrkslots-LABEL.slice`
at any depth, where LABEL is the systemd-escaped slot name). The second form lets a supervisor such
as `agentctl restore` transfer a slot to a harness it revived inside that slot's box. A live or
indeterminate owner is refused. Only the owner and heartbeat change, recorded as an
`owner-transferred` active-state event that names the previous owner, its state, and the basis.

A slot created, registered, adopted, or imported with `--task-scope-unit` also records the dead
owner's task scope, which every record binds to its owner generation. The transfer replaces it
along with the owner. When the successor's own control group is a transient scope of your systemd
user manager whose invocation link verifies as `--task-scope-unit` requires, that scope is
recorded, with the successor's PID, start time, boot ID, and cgroup path. Otherwise the record
keeps no task scope; it stays bound to the successor's process generation and only loses the
stronger claim. A note on standard error says which happened. A scope still bound to a live or
indeterminate owner is refused, with `--reopen` too, unless the successor is that owner itself.

Unregistered nested linked worktrees inside the slot (for example under a checkout's `ignored/`)
do not refuse a transfer: they are listed as warnings in the output and in the event, ownership
does not touch them, and removal still refuses them. Renaming the agent is stricter: a blocking
untracked or ignored directory is tolerated only when a descriptor-relative walk on one mount
finds registered linked worktrees of the slot's repository and empty directories, status
diagnostics refuse, and every commit since the recorded head must be in a remote-tracking ref or
patch-equivalent on the landed ref. The guard's Git calls take no optional locks.

Status and doctor counts reflect that ownership. For an agent slot whose recorded owner is alive
and whose liveness command itself answers the bound rc 1 -- not a validation run, re-anchor
evidence or a batch authority, and whatever the heartbeat age -- a nested registration whose path
is a real directory is a `nested_worktrees` row (path, branch or detached HEAD, depth), not a
`git-registration-without-row` inconsistency. An ENOENT path is counted as
`nested-registration-absent`: absent from this view only, never proven gone outside it, and never
a reason to remove anything. A symlink, file or unreadable path keeps
`git-registration-without-row`. The census and acting commands are unchanged, as are dead-owner
slots. `hold` never refuses over registration bookkeeping: it warns per registration and prints
`hold: N nested registrations (P present, A absent)`, appending `, O not a directory` inside the
parentheses when a symlink, file or error occurs. Heartbeat still refuses an absent registration. A released, unremoved generation is not
transferred plainly; a coordinator may rebind it to a live lane, which starts a new generation,
may rename the agent, and records who authorized it:

```sh
wrkslots transfer-owner kvm-20261012 --agent kvm --owner-pid 4242 --expected-generation 1 \
  --reopen --coordinator-authorized --coordinator-pid 1234 --reason "lane resumed after restart"
```

Without `--coordinator-authorized` that rebind refuses. It is recorded as an `owner-reopened`
event naming the coordinator, the reason, and the previous agent and generation.

`agentctl restore` uses `hold` with the reason `reboot: agent NAME waits for agentctl restore` for
the slot of every running agent after it detects a restart, transfers the slot to the agent's
revived harness, and then releases that hold. A slot whose agent cannot be revived stays held, so
no cleanup path retires it before an operator looks.

## Recycling a finished slot

A finished agent slot doesn't have to be removed and recreated for the
next task. `recycle` hands it over under a new agent, keeping the warm
build output a fresh slot would throw away:

```sh
wrkslots recycle parser --agent mu-old --to-agent mu-parser --task parser-fix \
  --purpose "Fix the parser" --expected-generation 3 \
  --coordinator-authorized --coordinator-pid 1234 --dry-run
```

Recycle does no network of its own, so fetch the recorded remote and its
submodules first if the base should move.  A submodule whose base commit
isn't local refuses at admission, a preflight included: a populated one
against its own object store, and an unpopulated one that sharing would
fill against the source checkout's module repository, nested submodules
included. The hooks could only fetch that commit after the clean, and
sharing would only have found it missing after the switch. Admission classifies every commit against the local
remote-tracking refs exactly as they stand, and it resolves each base from
those same refs; wrkslots' own Git won't fetch, list a remote or pull a
missing promisor object, in recovery either. Finish keeps its fetch,
because a handoff is a claim about the remote now, while recycle only
needs a base you chose and leaves the old branch put. Your configured
hooks still run as you configured them, since they're your scripts rather
than wrkslots' Git.

The dry run prints the whole manifest first, and the real run does exactly
that. Each checkout names its exact base commit, when its local ref last
moved (`base_ref_updated_at`) and how old that move is
(`base_ref_age_seconds`), so a stale base shows up before anything is
cleaned. That instant comes from the ref's reflog, which means a fetch
that found the ref already current doesn't move it, and a bare commit or
a ref without a usable reflog reads as unknown. `--preflight` judges
everything except owner death and slot use, so a coordinator can learn
about a dirty tree, a gate or a hold while the lane is still running
rather than after it has exited; it writes nothing and refreshes no refs,
and the real run's admission stays the judge because the lane can dirty
the tree in between. Dirty or untracked work refuses, and so does a
commit the local tracking refs don't account for, because recycle never
deletes work to get unstuck. Gitignored cruft goes to a verified archive,
configured caches and provisioned symlinks stay where they are, and each
checkout takes a fresh branch at its recorded landed ref (`--base` and
`--branch` override per repository) before the hooks run again.

The manifest includes the clean list: exactly what `git clean -ndx` would
remove under the same exemptions, expanded to every directory, file and
symlink with its size and hash. A real run writes that list beside the
archives before the journal, and execute holds the tree to it again,
gates and live processes included, before it cleans anything. Admission
also reconciles the list with the archive inventory it took earlier, so
every file must be archived exactly or sit inside a provisioned path
that's still as recorded, while empty directories need neither. That's
what keeps a file that appears during admission, or in the days before
a recovery, from going away unarchived; once the clean may have started,
what's present must be a subset of the list instead of equal to it.
Recovery judges a checkout that already switched too, before it cleans
or provisions anything. Until a hook has run for that checkout, its tree
must be exactly what the switch left. A hook moves that judgement rather
than ending it: each step that finishes or fails journals the tree it
left, tracked changes and empty directories included, in the same write
as its outcome, and recovery holds the checkout to that snapshot before
it retries a failed hook or provisions anything else. The one hook
exception is a step left running, whose effects nobody recorded, so
`--retry-running-hook` covers that checkout alone while every completed
one still answers to its snapshot. Two differences a resume settles
itself don't refuse it. A journaled tracked change that's gone is the
operator's restore -- a hook that rewrites a lockfile refuses at final
verification, recycle never resets it for you, and restoring the file
then running `recover` finishes the move. And the final submodule
update journals itself per checkout the way a hook does, snapshotting
the tree it starts from in the write that names it running and the
result in the write that clears it, so a crash inside Git resumes with
a plain `recover` instead of asking you to restore a submodule head by
hand; every recovery reruns the update, since a restored file or a
fetched commit is exactly what a completed update couldn't move last
time. Final verification still compares the snapshot whole, and it runs
even when the new row already reached ACTIVE, so work that arrives at
any stage refuses by path instead of becoming provisioning output. One
limit rides in the snapshot itself: a directory past 512 files or
16 MiB carries its file count, total bytes and latest modification
time rather than a hashed manifest, so an edit inside a large vendor
tree that preserves all three won't show. Contents inside an
unpopulated gitlink refuse at
every stage too, because status and a clean can't see them. The
five `--allow-shell-*` flags name the one pane shell generation the
caller recorded, and the host-wide census then doesn't count that
shell's working directory or mount-table references as slot use, because
a boxed pane sits in its own slot. Its other descriptors and its
children still refuse, and recovery reads the shell from the journal, so
it needs no flag. The owner must be provably dead, and the row returns
unbound at the next generation with no handoff, so the next lane adopts
it normally. A journal makes every interruption recoverable through
`recover`.

A coordinator resuming after downtime shouldn't recover a recycle
just because the slot and the kind look right, since somebody else
may have recycled the same slot for another task and stopped at the
same generation. Each `interrupted_journals` report in
`status --format json` therefore carries `recycle_target`. For a
recycle journal that passes the whole check recovery trusts, it
holds the machine, the old row's agent, generation and task under
`previous`, the `new_agent`, `task` and `purpose`, and every
checkout's `old_branch` and `old_head` beside its `new_branch`,
`base_ref` and exact `base_sha`, in the journal's own order. Compare
that target with the plan you recorded, all of it, before you recover
the journal as yours; a base you pinned by commit reports that commit
as its `base_ref` too. Every other journal reports a null target. A
recycle that fails the check earns none, and an unreadable journal
keeps its null slot and kind, so it refuses your comparison instead
of disappearing from a slot filter. A journal whose file never
landed still reports from its append-only copy. The scoped read
itself, `status --slot SLOT`, keeps recycle's boundary in both
editions: the configuration load, the ordinary fallback and the
storage census all run wrkslots' Git with lazy fetching off, and a
network command would refuse by name.

## After a reprovision changes the machine identity

A reprovision can change `/etc/machine-id` while the project, its slots, and their recorded owners
survive. Every owner recorded under the previous identity then reads as belonging to a different
machine, so it stays indeterminate forever: `transfer-owner` cannot prove it dead, `adopt` does not
rebind an existing slot, and heartbeats cannot run. Record the previous identity as an alias of
this host, once, as the coordinator:

```sh
wrkslots host-alias add --previous-host-id OLD_MACHINE_ID --coordinator-authorized --coordinator-pid COORDINATOR_PID
```

Replace `OLD_MACHINE_ID` with the exact previous contents of `/etc/machine-id` (the `host_id` in the
slots' recorded owner identities) and `COORDINATOR_PID` with the live coordinator's PID. The command
refuses unless the coordinator is live, the old identity differs from the current one, this host's
short name is the machine shard, the current boot is none of the boots recorded under the old
identity, and no coordinator recorded under that identity is live now.

The alias is host-local evidence in `$XDG_STATE_HOME/wrkslots/host-aliases.json` (by default
`~/.local/state/wrkslots/host-aliases.json`). It is not registry state: no slot record, journal, or
event changes, and a reader without host-alias support never opens the file, so it keeps failing
closed on those owners exactly as before. Setting `XDG_STATE_HOME` moves where the file is written
and read; it stays under your own account, and an alias can only ever prove old-boot owners dead.
With the alias recorded, the recorded identity counts as
this host only across a boot change: the ordinary boot check proves an old-boot owner dead, while
an owner recorded in the current boot under the previous identity stays indeterminate.
`transfer-owner`, `adopt`, and `recover` then work as usual for the old-boot owners. An identity
that was never aliased still reads as a different machine.

The same alias re-homes validation rows and absent rows (#2100). Recording it refuses with no
evidence: at least one row in this shard must be recorded under the previous identity. Before
anything is written, every such row's recorded paths are checked against this configuration's
layout for the row, and no such row may show a heartbeat at or after the current boot's start
(read from `/proc/stat`, allowing a few seconds of clock skew; a heartbeat inside that margin is
ambiguous and refuses). Say exactly what those proofs establish. The path check proves only
layout consistency: any well-formed row written under the same configuration passes it, including
a row from another machine sharing the registry, and a row from an older layout can refuse
spuriously (which fails closed). It does not tell machines apart. The heartbeat and boot checks
are the separators, and heartbeats are explicit commands, not periodic: a live foreign owner that
has not heartbeated since before this host's boot passes them, so the alias file's trusted,
host-local provenance is part of the proof. A different hostname or a live sighting after the boot
refuses the alias outright. Once the alias stands, the ordinary `retire-pending`, `remove`, and
`recover-absent-agent-rows` / `recover-absent-validate-rows` paths apply to the re-homed rows
unchanged, in both editions. If the alias was already recorded before this behaviour existed, it
never ran the add-time proofs above; only the judge-time boot and heartbeat guards protect it.
There is still nothing to redo: run a build that has it, and those paths accept the rows;
`host-alias add` refuses to record the same previous identity twice, and that refusal is expected.

## Giving a slot back while the owner keeps running

An agent that finishes with a slot often keeps running, for example to take its next task in a new
slot. Without an explicit release its old slot stays until the process exits and the heartbeat
time-to-live expires. `release` lets the exact live owner give one slot generation back at once:

```sh
wrkslots write-handoff SLOT --agent AGENT --owner-pid PID \
  --expected-generation N --from-file /path/to/HANDOFF.md
wrkslots release SLOT --agent AGENT --owner-pid PID --expected-generation N
cd /a/directory/outside/the/slot
```

Who can release. The caller must be the recorded owner process generation or one of its
descendants, proven the same way as for `heartbeat`: the agent name and the full process identity
(PID, process start time, boot identity, and cgroup) must match, and `--expected-generation` must
name the current generation. `release` refuses a validate slot, a held slot, and a slot whose current
generation has no completed `write-handoff` (a direct-child `HANDOFF.md` alone names no writer, so it does
not qualify). It takes the state lock briefly, appends one event, and runs no process census.

What it records. One `owner-released` event bound to the slot, the generation, the agent, the owner
process identity, the heartbeat stamp at that moment, and the path, SHA-256 digest, and write intent
of the handoff sidecar. Rerunning `release` for the same handoff prints `already released` and
records nothing. A release stops applying, and removal returns to the ordinary conditions, as soon as
any of those bindings changes: another owner (for example after `adopt`), a renewed heartbeat, or a
sidecar that is missing or no longer those bytes.

What changes afterwards.

- The heartbeat stops for that generation. `heartbeat` refuses while the release applies, so a
  released slot cannot quietly return to use. A release cannot be withdrawn: the sidecar is
  immutable and the heartbeat stays stopped. To keep working, create a new slot.
- `remove` and `retire-pending` treat the released owner like an exited one for the owner-liveness
  condition only. They do not wait for the owner to exit, for the registered running command to
  report dead, or for the heartbeat time-to-live to expire; the time-to-live would only re-prove
  what the owner already declared, and the heartbeat cannot be renewed. `retire-pending` needs no
  extra flag for released slots.
- Everything that protects work still runs. The coordinator must first read the handoff with
  `read-handoff`, and the read must match the released digest. `remove` refuses while any process,
  the owner and its children included, has its working directory, root, executable, an open file,
  or a mapping inside the slot; only the comparison against the recorded owner's cgroup is skipped,
  because the releasing owner is alive there by definition. Slot contents, uncommitted handoffs, Git
  operation and remote checks, salvage before deletion, holds, and journals are unchanged.

Before deleting anything, `remove` appends an `owner-release-honored` active-state event recording
the release event it relied on, the owner state it observed, the registered running command's answer,
the heartbeat age, and the handoff digest. An interrupted removal of a released slot is resumed by
`recover` only when that record exists and the release still applies.

Where it shows. `status` adds `owner_release` to the JSON row and an indented
`RELEASED by live owner at <time> (event N)` line in text; `doctor` reports an `owner-released`
finding; `audit` reports the release on the row and judges it like `remove` does, so a released and
read slot that passes every other check is `DELETABLE`; `retirement-queue` adds `owner_release` to
the JSON entry and `owner=RELEASED by live owner at <time>` to the text line. A release that no
longer applies is shown with the reason instead (`owner-release-void` in `doctor`). None of these
outputs change for a slot that was never released.

Mixed versions. The release is a separate event kind, so versions of `wrkslots` without `release`
skip it when replaying history and keep working on every slot. They also keep their stricter rules
for a released slot: an older `remove` still waits for the owner to exit and the time-to-live to
expire, and a heartbeat renewed by an older `heartbeat` changes the bound heartbeat stamp, which
voids the release rather than being overridden by it. As with an owner-consented removal, an
interrupted removal of a released slot whose owner is still alive must be finished by a `recover`
from a version that has `release`; an older `recover` refuses and the journal blocks other mutations
until a newer `recover` runs or the owner exits.

## Scheduled jobs: one process as both coordinator and owner

A scheduled job or automation script that runs without a long-lived parent coordinator can still
create, use, and remove its own slot by passing its own PID for both `--coordinator-pid` and
`--owner-pid`:

- **Agent slot** (for a job that commits and pushes a branch, then tears down before exiting):
  create with `--slot-type agent --coordinator-authorized --coordinator-pid "$$" --owner-pid "$$"`,
  do the work, leave the slot directory (`cd` outside it), then publish a handoff and release it
  before removing:

  ```sh
  wrkslots write-handoff SLOT --agent JOB --owner-pid "$$" \
    --expected-generation 1 --from-file /tmp/job-handoff.md
  wrkslots read-handoff SLOT --coordinator-pid "$$"
  wrkslots release SLOT --agent JOB --owner-pid "$$" --expected-generation 1
  wrkslots remove SLOT --coordinator-authorized --coordinator-pid "$$" \
    --expected-generation 1
  ```

  `release` satisfies the owner-liveness and heartbeat-TTL gates while the job process is still
  running, and every content, remote-containment, and process-use guard still runs.

- **Validation slot** (for a job that checks a revision and tears down on pass): create with
  `--slot-type validate --coordinator-authorized --coordinator-pid "$$" --owner-pid "$$"`, and on
  pass remove with `wrkslots remove SLOT --validate-complete --coordinator-pid "$$" --owner-pid "$$" --expected-generation 1`.
  To keep a failed validation slot for inspection, run `wrkslots hold SLOT --reason "..."` instead
  of removing it.

## Removing a slot whose agent was never registered

The registered running command can vouch only for agents its registry knows. A slot created for an
in-process subagent, or held under a placeholder name, names an agent the command has never
recorded. Once the slot's owner process has died, nothing can ever report that agent dead, so plain
`remove` refuses forever, naming the agent and the rerun below. The coordinator that created the
agent is the only party that knows it stopped, and it can say so for one slot:

```sh
wrkslots remove SLOT --coordinator-pid $$ --expected-generation N --coordinator-authorized \
    --attest-agent-stopped AGENT --attest-note 'in-process subagent; its task returned at 10:02Z'
```

`remove` accepts the attestation in place of the command's "dead" only when all of these hold:

- the running command answered with the exact no-record line (exit `2`, one line, the recorded
  agent, `rc=2`, `reason=no-agentctl-record`; see "Time-to-live and process evidence"). Every other
  answer keeps its meaning: an agent that is alive, an active record that was never stopped, an
  incomplete rename, an occupied pane, a missing registry, extra output lines, or any other exit
  status still refuses, and the refusal does not suggest attesting;
- the slot records an owner process generation (not a missing or degenerate one), and that exact
  generation is proven dead: its boot ended, its PID is gone, or the PID was reused. An owner that is
  live, or whose state is indeterminate (for example a different machine identity), refuses;
- the heartbeat time-to-live has expired;
- `--coordinator-authorized`, `--attest-agent-stopped AGENT` naming exactly the slot's recorded
  agent, and `--attest-note TEXT` (one line of at most 1024 characters saying how the coordinator
  knows) are all given;
- it is one explicit `remove` of an agent slot. `retire-pending`, `remove-agent-batch` and
  validation removal do not accept the flags.

Every other guard runs unchanged: holds, the handoff read, the uncommitted-handoff check, the
process-use census, the owner-cgroup evidence, salvage before deletion, and the checks after the
path fence. `--archive-drifted-checkouts` still needs the command's own "dead", so a drifted
checkout must be restored first. When the command does answer "dead", the flags are not needed:
the removal proceeds on that answer, says so, and records no attestation.

Separately, an unverifiable verdict that rests on unattributed panes (live panes running an
agent-capable process that no registry claims) vetoes removal only when a live process actually
references the slot: working inside it, holding a descriptor or mapping under it, or naming it
in its command line or environment. That slot-scoped census runs before the ordinary guards,
which still apply in full; a referencing process refuses the removal and is named by pid. A
pane that references nothing of the slot (a hand-started session elsewhere on the host) is not
evidence about the slot's agent and does not block its removal.

The no-record answer speaks only for the registry the command reads, normally this project's. An
agent registered in another registry looks unregistered here; the attestation is the coordinator's
statement that covers that case, which is why it is recorded rather than inferred.

The attestation is durable before anything is salvaged: an `active-state-recorded` event with action
`unregistered-agent-stop-attested` carries the basis `coordinator-attested-unregistered-agent`, the
generation, agent, owner identity and why it is dead, the actor, the heartbeat age, the command's
exact line, and the note. `reclaim-started` records `registered_liveness: unverifiable`, and the
reclaim evidence repeats the basis and the note. An interrupted attested removal resumes under
`recover` only while that exact attestation is in the event log and the command still answers the
no-record line (or "dead"); a later registration under the name refuses.

A slot with no recorded owner whose agent was never registered is not covered by the attestation
above: its owner cannot be proven dead, so it still needs the command's "dead" — unless its
recorded name is one the tooling cannot judge at all, the case below.

### A slot no agent was ever started in, under a name that cannot be judged

Before `create` refused them, a slot could be recorded under an agent name the session tooling can
never register — capital letters, say. The liveness command answers a usage error for such a name
forever, so it can never say "no record" (the attestation above cannot stand in) and never "dead".
When no agent was ever started in the slot, the proof that it is free is the negative space in
wrkslots' own records, and plain `remove` refuses naming this rerun:

```sh
wrkslots remove SLOT --coordinator-pid $$ --expected-generation N --coordinator-authorized \
    --attest-agent-never-started AGENT --attest-note 'created under an unusable name; no agent was ever started in it'
```

`remove` accepts that statement only when all of these hold:

- the recorded agent name is not one the session tooling can use (not a lowercase letter followed
  by lowercase letters, digits or hyphens within 32 characters, or the reserved `archive`);
- no owner is recorded for the slot, and no event for this slot generation ever recorded one —
  `create` writes the first record snapshot and `adopt`/`transfer-owner` write one when they
  bind, so an owner bound while the event log existed left one behind. A generation that
  arrived through `state-imported` entered the log already formed, and an owner bound and
  released before import left no trace in it; "never" is unknowable for such a generation
  and the attestation refuses;
- the registered liveness command answers unverifiable rather than alive;
- the heartbeat time-to-live has expired;
- `--coordinator-authorized`, `--attest-agent-never-started AGENT` naming exactly the slot's
  recorded agent, and `--attest-note TEXT` are all given, for one explicit `remove` of an agent
  slot. It cannot be combined with `--attest-agent-stopped`; `retire-pending`,
  `remove-agent-batch` and validation removal do not accept either flag.

Every other guard runs unchanged, exactly as for the attested stop, including the process-use
census (which refuses if some process is in fact working in the checkout) and salvage of the
slot's branch. The attestation is durable before anything is salvaged: an
`active-state-recorded` event with action `unjudgeable-agent-never-started-attested` carries the
basis `coordinator-attested-never-started-agent`. An interrupted removal resumes under `recover`
only while that exact attestation is in the event log, no owner has appeared since, and the
command still answers unverifiable (or "dead").

## Remove a batch of agent slots

`wrkslots remove` checks process use several times for one agent slot while the registry lock is
held. `lsof +D` walks the whole slot and every open descriptor on the machine, so on a busy machine
one such check of a large slot takes many seconds: on a 33 GB slot of 68,888 entries, at load
average about 260, one took 9 to 18 seconds. Default `remove` of one agent slot is therefore a batch
of one, as described below: its one `lsof +D` runs before the lock is taken, and its work before the
first deletion has the same per-slot budget as each batch slot (60 seconds, scaled by the slot's
salvage work as described below), with the same exceptions (listed
below). Its fresh `/proc` scan also runs before the lock (#1108), so no process scan holds the
registry lock. However long it then waits for the lock, it goes on (#956): those scans only refuse
early, and the scan after the path fence, which compares every process with the fenced tree by
path and by device and inode, decides and rolls the fence back on a use. A slot that the invoking
`wrkslots` process itself holds open, for example through an inherited descriptor, is refused as
before. `remove --no-lock-budget` runs every check with `lsof +D` under the lock and has no such
limit; use it only for a slot that default `remove` refused for the limit. Validation slots keep
their existing checks. An image-backed agent slot is a batch of one too (#1142), with the checks
after the fence described for image-backed slots below; an agent slot on a host without `lsof` uses
the checks under the lock. To remove many reclaimable agent slots, name each exact slot and its
current generation:

```sh
wrkslots remove-agent-batch --coordinator-pid "$COORDINATOR_PID" \
  --slot example-a=3 --slot example-b=1
wrkslots remove-agent-batch --coordinator-pid "$COORDINATOR_PID" --input /path/to/slots.txt
```

The input file holds one `SLOT=GENERATION` per line; blank lines and lines starting with `#` are
ignored, and `--slot` may be combined with it. A batch accepts at most 128 distinct slots.

Authority and every per-slot check are those of `remove`. Each slot goes through the ordinary
removal state machine in its own registry-lock hold: expired heartbeat, registered liveness, a
proven-dead recorded owner (or instead a release by the live owner, as described above, or, with
`--coordinator-authorized`, the owner-consented handoff exception), holds, handoff checks, salvage
of every commit to the recorded remote with read-back, the path fence, the nested-repository checks,
and the archive. The lock is released between slots, followed by a 0.25-second pause so that a
waiting heartbeat can take it. Each slot waits up to 30 seconds for the lock, or for `--wait-lock`
seconds when that is given.

The process-use checks made before the path fence run once per slot at that slot's turn (#1367),
not once for the whole batch. Before taking that slot's lock, the batch runs one `lsof +D` over
the slot's own directory and attributes each open file to the slot that contains it; a file it
cannot attribute counts against every slot. Right after it, the batch reads `/proc` once for
that slot. Where `remove --no-lock-budget` would run `lsof` before the fence, the batch instead:

1. confirms that the slot directory is still the directory that scan covered, by device and
   inode;
2. refuses the slot if that scan saw any process using it, or if `lsof` printed a warning
   that may concern the slot, exactly as `remove` would refuse on that warning;
3. looks up, in that `/proc` reading, a process whose working directory, root, executable,
   open descriptor, memory mapping, or mount table names the slot, and a live process in the
   recorded owner's cgroup when that cgroup is evidence. The answer is the one a scan of `/proc`
   for that slot alone would give.

The `/proc` reading catches use that `lsof` does not report, such as a root or a mount table, and use
that began while `lsof` ran. The `lsof` scan catches a descriptor opened through a hard link outside
the slot, which no `/proc` path names. Because each slot's evidence is taken at its turn, a process
that began using a later slot after the batch started is seen by that slot's own scan. A slot
checked a second time, after waiting for a holder to exit, has `/proc` scanned afresh for it
alone, and so does every slot when the reading could not be taken. Nothing is deleted before
the fence. A slot that its scan saw in use is refused even if that process has since exited;
run another batch or `remove` for it.

The process-use checks after the fence guard deletion. `remove --no-lock-budget` runs `lsof +D` on
the fenced path for each of them. The batch first scans `/proc` once instead. It records the device and inode of
every file and directory in the fenced slot, then compares each process's working directory, root,
executable, open descriptors, and memory mappings with the slot, both by path and by device and
inode. That is the comparison `lsof +D` makes, so a descriptor opened through a hard link, or a
directory reached through a bind mount in another mount namespace, is found although no path names
the slot. A Unix socket bound below the slot's path counts as use as well. When the scan cannot
decide, `lsof +D` decides exactly as in `remove --no-lock-budget`. The scan cannot decide when:

- the slot spans more than one device, or part of it cannot be read;
- the slot is on a filesystem other than btrfs, ext2, ext3, ext4, tmpfs, or xfs, since on others,
  such as overlayfs, a memory mapping can name a different inode from the one `stat` reports;
- on btrfs, a process maps a file whose inode number matches a file in the slot, since btrfs
  reports each subvolume under its own device and the mapping alone does not tell them apart;
- reading a process fails for a reason other than the process having exited or belonging to a user
  the caller may not inspect.

Processes that have exited, and processes the caller may not inspect, are skipped, as `lsof` run by
the same user skips them. Both `/proc` scans, like the check `remove` makes after `lsof`, also visit
the running threads of a process whose main thread has exited: `/proc` does not list those threads,
`lsof +D` cannot see them, and the process's own entries show nothing, although the threads still
hold its working directory, descriptors, and mappings. A slot such a thread holds is refused, naming
the thread and its process. As with `remove`, descriptors of other users' processes are visible to
neither check without privilege, and every process's mount table is read. The JSON report counts the
scans after the fence in `fenced_process_scans`, their total time in `fenced_process_scan_seconds`,
and the checks that `lsof` decided in `fenced_lsof_fallbacks`, with each reason in
`fenced_lsof_fallback_reasons` and their total time in `fenced_lsof_fallback_seconds`. Like the
checks `remove --no-lock-budget` makes after the fence, the scan and `lsof` read the fenced slot as
it is when they run.

An image-backed slot (see "Disk-image slots" below) gets no process check under the lock. Its fence
unmounts the image and mounts it again at the fenced path. A process can keep the old mount past
that unmount, for example through a detached bind alias in a mount namespace of its own, where no
path names the slot. The image is never attached to a second loop device: while a device still holds
it, which such a process forces, the fence mounts that same device, so the process is using the
fenced mount's own file system; a new device is used only when none holds the image, and then no
such process exists. The check after the fence therefore first confirms that the fenced mount is the
image's only live file system: its device is the one loop device that holds the image and no loop
device holds an image that cannot be identified, or, with FUSE, exactly one `fuse2fs` serves the
image. If not, the slot is refused and the fence rolled back. The scan then counts any use of that
file system as use of the slot, whatever the file, so a descriptor of a deleted file is found too.
The JSON report counts those confirmations in `image_fence_checks`, with their total time in
`image_fence_check_seconds`, and the image-backed slots whose scan `lsof` decided (always, with
FUSE) in `image_lsof_checks` and `image_lsof_check_seconds`.

Slots are fenced in groups of up to 8 consecutive slots (#1201). Each slot of a group goes through
everything above up to its path fence, in its own lock hold. The batch then scans `/proc` once for
every fenced slot of the group together, with the same comparisons and the same answer, slot by
slot, as the scan after each fence described above, and finishes each slot in turn. So a batch of N
slots reads `/proc` about once per group, plus the shared reading, instead of once per slot. The
group scan starts only after the group's last fence. Each slot's verdict is its own: a slot found in
use, or whose scan cannot decide (then `lsof` decides), is refused or checked alone, and the others
go on. Between the group scan and its own finish, each slot's fenced directory is sealed (mode 0),
so a same-user process that lists the slots directory cannot open its way into a fenced tree that
the scan has already cleared. The slot's mode is restored just before its own salvage checks. A slot
that reaches its check after the fence more than 60 seconds after its group scan scans alone
instead. A slot refused before its fence leaves the group. A slot refused just after its fence
leaves its journal for `wrkslots recover`, as a single interrupted removal does, and the batch fences
nothing more; slots already fenced still finish. While a group is fenced, each of its slots has its
own journal, `FINISH.<machine>.<slot>.journal` (an ungrouped slot, and ordinary `remove`, keep the
machine's single journal). After a crash, plain `wrkslots recover` therefore asks for one slot:
run `wrkslots recover --slot SLOT` for each, which restores a sealed directory's mode first. The
report lists those commands in `recovery_commands` (human output: `RECOVER:` lines), and counts
group scans in `group_fenced_scans` and `group_fenced_scan_seconds`, the largest group in
`group_size_max`, slots that scanned alone instead in `group_fallbacks` and
`group_fallback_reasons`, and seals that failed in `group_seal_failures`. The 60-second budget
below counts only each slot's own work: the wait for the rest of its group is not charged.

Each slot's work before its first deletion is limited to 60 seconds of CPU, with a wall-clock hang
backstop beside it. The clock starts before the locks, around the pre-lock Eden pass, and the same
budget resumes through the lock-free validation, the locked phase and the work up to the first
deletion, so other clients waiting for the lock are not kept waiting past their own limits by work
a slot could have done without it. Eden stretches don't spend either clock. Enumeration, salvage,
proof and accounting, peer unmounts, the removal sequence and the teardown are each a stretch, and
the in-process FUSE hashing beside their calls sits inside one too, because a lazy checkout's
Sapling children would otherwise spend this budget many times over and refuse at whichever bounded
step came next. The Eden pools the Eden section below describes bound the calls in those stretches,
not the hashing beside them. Nothing else gets that exclusion, so a mixed row's Git work still
counts in full. The limit scales with the salvage work the slot carries: each initialized submodule
(and each recorded checkout beyond the first) adds 15 seconds, up to a 600-second cap, because
salvage must visit each of them with its own Git commands. A budget refusal names the phase in
progress when the budget ran out (for example `budget phase when it ran out: salvage`), as well
as the exact step. Each Git command, the registered liveness command, each nested-repository check, each
`/proc` scan, and `lsof` receive at most the time that remains. A command still running when the
limit is reached receives SIGTERM, then SIGKILL 5 seconds later if it has not exited, and is then
waited for up to 5 more seconds. The slot is refused and left in place, with its path fence rolled
back if it had been made; retry it later, or remove it alone with `remove --no-lock-budget`, which
lifts the item budget (the undeclared nested-worktree scan above keeps its own
backstop). A slot whose nested repositories take long to check can therefore be
refused by the batch and removed by `remove --no-lock-budget`. Three stretches are not limited, because stopping them
partway would leave a removal that only `wrkslots recover` can finish: the local Git registration
repair that follows the path-fence rename, a rollback of the path fence, and the deletion of the
slot. Once the first file is deleted, the slot's removal runs to completion, and its duration grows
with the number of files in the slot. The JSON report gives the limit in `item_budget_seconds` and
`seconds_before_deletion` for each removed slot. Where the finish ends the item deadline at its
first deletion, which is what the Git finish (a mixed row's finish included) does when it reaches
that point, the field holds the real wall time the item took to get there, Eden stretches included,
since excluding them from the budget doesn't rewrite history. A pure-Eden item reports null. Its
finish never ends the deadline, because no path fence or first Git deletion gives it the point to
end one at, so the field has nothing to hold and the item's `seconds` is the only duration the
report carries for it.

An ordinary `remove` holds the project registry lock only for its state transitions: it validates
the slot, writes the finish journal and renames the slot directory behind its fence, then releases
the lock and deletes the fenced tree, however long that takes, and takes the lock once more only
to record the completion in the registry and the archive. Other commands — admissions included —
are therefore never kept waiting behind a large slot's deletion, and back-to-back removals each
release the lock between their transitions. This is true with `--no-lock-budget` too: that flag
lifts the time limit, not the lock discipline. If a removal dies after the fence was made, its
journal remains and the next `remove` or `wrkslots recover` finishes the removal from it, exactly
as for a removal interrupted in the middle of deleting. The pre-deletion salvage and inventory
work (the per-checkout Git scans and remote checks) runs before the lock is taken; under the lock
only a cheap re-check of HEAD, the remote URL hash and the recorded row runs, and the outside
work is redone if any of those changed.

A refused slot is left in place and reported with its reason, and the remaining slots are still
attempted. A missing row, a changed generation, a validation slot, and a row whose directory is
absent are refused before any scan; use `recover-absent-agent-rows` for the last. Any other
refusal, including one for corrupt registry state, also refuses only its own slot. A slot whose
removal left an interrupted journal, which `wrkslots recover` must settle, stops the batch instead:
the remaining slots are refused and the output ends with `RECOVERY REQUIRED`. Wrkslots records
each operation's progress in this machine's append-only history before it writes the journal file,
so an operation interrupted between the two leaves no file. The batch therefore also replays
that history, and an operation it records as begun and not finished, for the slot or for no named
slot, stops the batch in the same way. So does a history that cannot be replayed. The batch counts
a journal or an unfinished operation only if it is still present while the batch holds the registry
lock, so one that another client writes and retires inside its own lock hold is waited out, not
reported. When the lock is not taken within the lock wait, the batch stops without naming
`wrkslots recover`. The human output is one summary line,

```text
requested=3 removed=2 refused=1 shared_process_censuses=3 fresh_process_scans=3 fenced_process_scans=0 group_fenced_scans=1 fenced_lsof_fallbacks=0 item_budget_seconds=60 seconds=131.4
```

followed by one `REMOVED:` or `REFUSED:` line per slot; `--format json` prints the same content as
one object. An unexpected error, meaning anything other than a refusal, during the shared scan or
a slot's removal stops the batch but still prints the report. The removals already made stand and
are listed; the slot being removed and every later slot are refused; the error appears in an
`ERROR:` line and in the JSON `error` field, which is otherwise `null`; and the traceback goes to
stderr. An unexpected error before the shared scan prints only the traceback and exits 1; nothing
has been removed at that point. Exit status is 0 only when every requested slot was removed, 1 when
any slot was refused (including a batch that removed nothing) or an unexpected error occurred, and
3 when the whole command was refused, for example for a malformed or repeated item.

The batch writes no state of its own. Each slot's journal and events are written and retired
inside that slot's lock hold in exactly the form `remove` uses, so an interrupted batch leaves at
most the state of one interrupted `remove`, which `wrkslots recover` resumes, and no file that an
older client does not recognize.

## Git remotes and salvage

For each `--repo NAME=PATH`, `create` uses the configured `origin` by default. Supply
`--remote NAME=REMOTE` to choose another configured remote and `--remote-url NAME=URL` when the
caller must verify its exact fetch URL. Wrkslots records a SHA-256 identity and refuses if the URL
changes.

Wrkslots also requires Git's single effective push URL to be byte-for-byte identical to that fetch
URL. Any non-empty `remote.<name>.pushurl`, multiple URL, or push-only rewrite such as
`url.<base>.pushInsteadOf` that changes the effective destination is refused; SSH and HTTPS
spellings are not normalized into equivalence. Before agent salvage performs its first fetch, ref
readback, or push, this authority check covers every parent checkout and initialized nested
repository in the salvage set. The exact URL and its digest are captured with each fully checked
salvage candidate and are then the only destination used by isolated network Git commands. A later
checkout-config change can only refuse the operation; it cannot choose a new network destination.
The isolated transport uses plumbing commands that do not apply URL rewrite configuration and
binds the fresh repository's config bytes before execution; changing that config also refuses before
the network command starts. Remote-ref discovery and salvage readback are metadata-only.

Removal decides that a clean checkout is already published without importing the remote's
branches. One `ls-remote` lists the remote's branch heads. A head whose commit is already in the
checkout's object store is compared there. Only when none of those contains the checkout's HEAD are
the remaining heads fetched, and then only their commits (`--filter=tree:0` where the remote supports
it), into an empty temporary repository inside the checkout's own Git directory; no file contents,
no tag-only history, and nothing in the system temporary directory. No ref of the checkout,
including `refs/remotes/*`, is changed. When the slot's owner is already gone (dead or never
recorded, heartbeat expired, no hold, handoff read), removal first checks every checkout and
initialized submodule locally, then asks these questions before it takes the registry lock, and
reuses each answer (or refusal) under the lock for at most 300 seconds for the same commit, object
store, and remote URL, so the lock is not held across that network traffic. The local facts (HEAD,
status, remote URL) are always read again under the lock.

Those local checks run about twenty Git commands per checkout or submodule, and removal used to
repeat them three times under the lock. Within one removal, the facts of a clean checkout or
submodule found before the lock are now reused under it only while a fingerprint read again under
the lock is unchanged: the worktree root and Git directories, HEAD and the branch, every
configuration value Git applies there (and, for a submodule, in its source repository and in a local
mirror its remote names), the index file's identity and times, the status, unfinished operations,
and grafts, shallow boundaries and replacement refs; and for at most 300 seconds. A checkout with
changes is always checked again in full, so its salvage commit holds the content present under the
lock. The list of initialized submodules is likewise read again under the lock. Under the lock a
removal checks the slot for direct use twice before the path fence (before salvage and immediately
before the fence) and once after it.

A submodule that is a shallow clone, whose history stops at a boundary, is accepted only when it has
no changes and a branch of its remote already contains its HEAD. That is decided by fetching the
remote's branch commits into an empty repository and finding HEAD among the commits the remote sent,
never by walking the shallow history, in which Git reports a branch tip with missing parents as
containing any commit. Such a submodule is never bundled or pushed from; anything else about it
refuses ("checkout uses shallow history"), and a shallow top-level checkout still refuses.

When `with-proxy` is installed on `PATH`, Wrkslots uses it for Git fetches, pushes, remote ref
readback, and post-provision hooks. The hook's children, including recursive submodule commands,
inherit the wrapper's environment. A wrapper failure stops the operation; Wrkslots does not retry
without it. On hosts without `with-proxy`, commands use the caller's network environment. Local
Git inspection uses no wrapper, and Wrkslots does not change global Git or proxy configuration.
Network Git commands keep global and system Git configuration disabled, but explicitly use the
GitHub CLI credential helper when an executable `FLEET_REAL_GH` or `gh` is available. This permits
authenticated HTTPS salvage without admitting unrelated global Git configuration into a removal.

A repository path is resolved from the configured project root, not from the caller's current
directory, and must be relative. Use an ordinary path inside the project root, or path components of
the form `../NAME` or `../NAME/PATH` for a repository in one direct sibling directory. This is a
normalized-path rule rather than a byte-for-byte spelling requirement, but every other raw `..`
traversal, every absolute path, and every path with a symlink component is refused. Wrkslots stores
the normalized relative path, including `../NAME/PATH` for a sibling. Worktree destinations remain
confined to the configured managed worktrees directory.

For a dirty or unpushed agent checkout, reclaim constructs a commit without changing the checkout's
ordinary index or branch. It includes tracked and ordinary untracked files except configured cache
paths and handoff files (any basename starting `HANDOFF`, which removal preserves separately). The
commit message names the slot, checkout, and source head, not the registry task. When the remote's
URL is listed in the `salvage_push_remotes` configuration key, reclaim pushes the commit to
`refs/salvage/<machine>/<slot>/...`, reads that exact ref back, and records the result. Salvage may push only to a destination listed by exact normalized repository URL in
`salvage_push_remotes` (#2728, fail closed): a remote that resolves elsewhere — through its
push URL or an insteadOf rewrite — or that cannot be resolved at all is not pushed to. The
work is kept in the verified local bundle instead, and where no bundle can be written and
verified, removal refuses and preserves the checkout. Per path: removal salvage,
ownerless-worktree salvage, absent-agent rescue and TTL rescue all require a listing
for every destination, local ones included (TTL with no config pushes nothing); only
ownerless-clone rescue lets an unlisted local path or file URL through, because its
destinations are operator-authorized exact URLs. Matching is exact, owner/repo case
included: a listing must match the remote's own spelling, else the work is bundled. Absent or
empty, that key allows no remote: the work is kept in a verified local bundle as described below,
beneath the explicit `--salvage-archive-root` or, by default, beneath the control directory's
`wrkslots-salvage/`. If the bundle cannot be written and verified, removal refuses. Wrkslots never
deletes these bundles; each holds the complete history reachable from its salvage commit, so remove
a bundle and its receipt yourself once the work is recovered. Older wrkslots clients refuse a
configuration that contains `salvage_push_remotes`, so upgrade every client that shares the
configuration before setting it. Salvage refs, like the absent-agent rescue refs under `refs/rescue/wrkslots/`,
are deliberately outside `refs/heads/`: they are addressable by exact name but are not branches, so
publishing them does not add branches to a repository that keeps only `main`. Receipts written
before this change name `refs/heads/salvage/...` or `refs/heads/rescue/wrkslots/...` and still
verify against the exact ref they recorded. If the checkout was already clean and published, the existing remote containment
is recorded instead. A failed or unverifiable push preserves the checkout.

Two more cases count as already published (#1153), and the receipt names the proof in
`publication_proof`. With `published-gitlinks`, the checkout's HEAD is on a remote branch, and the
only differences from it are submodule gitlinks pointing at other commits: no file, no added or
removed submodule, no `.gitmodules` change. Each of those commits must be the HEAD of an
initialized submodule of the same slot, and that submodule's own remote must hold it in a branch or
a tag. The receipt's `gitlinks` lists each one with the refs that hold it, so HEAD plus that list
rebuilds the salvage commit's tree exactly. With `remote-tag`, a submodule's clean HEAD is on no
remote branch, but a tag that the remote lists at that moment contains it; the receipt lists those
tags in `containing_remote_tags`. Only what the remote lists counts. A local remote-tracking branch
or tag never counts, because it can name a branch or tag that the remote has since deleted. Every
proof is asked of the remote again right before deletion. If it no longer holds, the checkout's
salvage commit is kept in a verified bundle of the slot's own (`archive_reason`
`publication-proof-lost`), and that receipt replaces the old one before anything is deleted.

A bundle written during removal of an agent slot is shared: it lives in
`wrkslots-salvage/_by-commit/<commit>/`, holds the commit's complete history under the ref
`refs/heads/wrkslots-salvage/_by-commit/<commit>`, and is written and verified once. A
`bundle.json` beside it records the bundle's SHA-256, its size and the passed verification, and is
written only after that verification. A later removal that salvages the same commit, in any slot,
reuses the bundle when its SHA-256 and size still match that record, without verifying it again,
and its receipt says `"shared_bundle": true` and `"bundle_reused": true`. A lock in that directory
serializes removals that bundle one commit at the same time; the second waits and reuses the
first's bundle, and nothing is ever overwritten. Each slot still gets its own `receipt.json` in its
own directory. If a shared bundle no longer matches its record when it is checked again before
deletion, the checkout is kept in a bundle of the slot's own instead. Wrkslots never deletes
anything under `_by-commit/`. One bundle there can serve many receipts in many slots' archive
records, so before you remove one by hand, make sure that no receipt still names it. Bundles written
before this change stay where they are and remain valid.

When an allowed remote cannot accept a salvage ref, a transport outage doesn't need an
operator decision at all: once the failure repeats without redirects, `remove`,
`remove-agent-batch`, `retire-pending` all keep each checkout in a verified bundle, and the pre-lock pregather may
bundle one early, under the default root beside the registry. The three removals run the full
guards under a coordinator; the pregather may only bundle early on the same terms, for a gone
owner and a top-level checkout without submodules, and the locked removal still runs every guard. An operator may still explicitly choose durable
local custody for a push that refuses for any other reason, by adding
`--salvage-archive-root ABSOLUTE_PATH` to `remove`. The
directory must already exist, must be owned by the current user, must not be group/world writable,
must have no symlink component, and must be separate from the managed project tree (the control
directory, which is the default root, is the one exception). Wrkslots still
tries the recorded remote first. Only after a salvage push refuses, for any reason, or after the
initial fetch fails in the transport, does it write one Git bundle per affected
repository under the supplied root. The bundle is thin when the remote proves a
prerequisite at that moment (a ref it advertises under refs/heads/*, refs/tags/*,
refs/salvage/* or refs/rescue/* whose commit is an ancestor of the salvage commit
and is held, with its tree, by an object store that survives this removal — the
shared/source store, not merely a store inside the slot being deleted):
it then holds only the commits the prerequisites do not reach, the receipt records
the proof under `thin_bundle`, and verification unbundles it against those
prerequisites in surviving stores only. A prerequisite only the slot's own store
holds never thins a bundle, and every salvage bundle is verified against the
surviving stores before anything is deleted, refusing when that fails. With no
such proof the bundle is self-contained, as before. Commits
reachable only from the remote's refs/rescue/* or refs/salvage/* count as published
wherever wrkslots asks whether history is already on a remote. A fetch failure counts as a transport failure only when Git's
combined output reports a proxy `CONNECT` refusal, an unresolved host, or a refused, timed-out, or
unreachable connection, and reports none of the refusals listed next. Any line Git
relays from the server (`remote:`), a `remote error:` packet, an HTTP error answer, a proxy `407`
authentication demand, failed authentication, a host key or certificate problem, or a missing
repository still refuses, even when outage text appears beside it. Because a redirect can make Git
report the redirect target's connection failure, wrkslots then asks the recorded remote once more
with HTTP redirects disabled; the checkout is archived only if that attempt fails in the transport
too. Over SSH, Git passes the server's own error text through without a `remote:` prefix and
redirects do not apply, so a server message that reports a connection failure and names none of the
refusals above can still be read as a transport failure; wrkslots then keeps the work in verified
local custody rather than publishing it anywhere. Finally it checks again that the checkout's
remote URL still matches the recorded one. A
transport failure can also happen after an earlier network step succeeded, so an archive records
that the remote could not be used at that moment, not that it was never reached. Each bundle has
a schema-1 JSON receipt binding the machine, slot generation, checkout and repository identities,
remote URL digest, source and salvage commits, status digest, archive ref, byte count, and SHA-256.
Wrkslots clones the bundle into a fresh empty bare repository beside the bundle (never in the
system temporary directory), resolves the exact archive ref, and runs
`git fsck --full --strict --no-dangling` before recording `archived-local`. The same bundle,
receipt, and digest are read back again at the destructive boundary; within one removal, bytes whose
SHA-256 and size match a bundle that removal already restored and checked are not cloned and checked
again. When the slot's owner is already gone (dead or never recorded, heartbeat expired, no hold,
handoff read) and the checkout would be archived because its remote is not in
`salvage_push_remotes`, removal makes and verifies the bundle before it takes the registry lock;
under the lock it finds that bundle, rereads its bytes, and writes the receipt. A bundle that an
earlier, refused removal already made is restored and checked again before the lock, not under it.

An interrupted removal can be resumed with ordinary `wrkslots recover`; its finish journal carries
the verified local receipt. If interruption occurred just before the finish journal was created,
repeat the original `remove` command with the same archive root. The deterministic archive path is
reused only when its receipt and bundle still exactly verify. Work added after salvage refuses and leaves the checkout
intact, because no bundle covers it. A shared bundle that's missing, or that no longer matches
its record, is replaced with a verified complete bundle of the slot's own before anything is
deleted, and the replacement keeps the transport failure that put the work in local custody.
Local custody for a push that refuses for a reason other than a transport outage still isn't
available through `retire-pending`, because selecting that durability boundary must be an
explicit per-slot operator action. A transport outage is different: there's no remote answer to
publish to or trust, so `retire-pending` archives under the default root there, as it already
did for a remote outside `salvage_push_remotes`. Ownerless worktree recovery hasn't gained this
route and still refuses offline.

```sh
mkdir -p "$HOME/temp/agent_checkouts"
wrkslots remove slot01 \
  --coordinator-pid "$CURRENT_COORDINATOR_PID" \
  --expected-generation 1 \
  --salvage-archive-root "$HOME/temp/agent_checkouts"
```

Gitignored content is excluded by repository policy, not by size. It is never added with `--force`,
never included in the salvage status digest, and never uploaded to the recorded remote. Removal
refuses when a checkout holds gitignored files outside the known regenerable caches — the cache
globs `clean-caches` uses, a checkout's own cargo `target`, and marker-proven nested cargo
targets — naming each file with its size. `--archive-ignored` first keeps those files in a
deterministic tar beside the salvage bundles under `wrkslots-salvage/` (at most
536870912 bytes in total), reads it back, checks every file's sha256, and lists each file with
its size and sha256 in the salvage receipt; `--discard-ignored` deletes them explicitly and the
receipt still lists them. `remove-agent-batch --archive-ignored` does the same for every slot of
the batch; without it, a batch refuses a slot for its ignored files before the shared census or
salvage work runs for that slot. Ignored content inside the caches is deleted with the checkout and is
not listed. This guard covers agent slots and ownerless agent worktree recovery; validate slots
are deleted as throwaway run checkouts behind their terminal-record and removal-proof gate and
are not refused for ignored residue (retained validation recovery preserves it instead). Authored work that must survive belongs in tracked or ordinary untracked paths, or
in a separately recorded artifact store; an ignored build tree is not remote preservation
evidence.

Initialized Git submodules are checked separately against the corresponding source repository's
remote URL. Each nested repository gets its own salvage commit and remote readback, so an
uncommitted file inside a submodule cannot disappear behind an outer gitlink that did not move. A nested repository
whose own remote can't be reached gets its own bundle and receipt under the supplied root, or
the default root when none was supplied, and an explicit root does the same for a push that
refuses for any other reason; a successful parent remote publication does not weaken that nested check.
The source checkout is allowed to switch between the recognized GitHub HTTPS, SCP-style SSH, and
`ssh://git@github.com/` spellings only when the lowercase owner and repository components remain
identical. Salvage continues to use and recheck the managed slot's own URL. A different host, owner,
or repository still refuses; arbitrary local URLs and other hosting providers remain byte-exact.

One kind of local URL is accepted: an absolute path naming a local mirror of the source submodule's
remote, meaning the source submodule's own Git directory or another local repository whose own
remote names the same repository as the source's remote. A linked worktree shares its
superproject's configuration, so when that configuration names such a module directory as
`submodule.<name>.url`, `git submodule update` in the slot clones from it and records that path as
`origin`. Removing the slot deletes neither repository, but neither is where work is published, so
the nested checkout's HEAD is judged at the source submodule's own remote, which must lead elsewhere
(a network URL, or an absolute path to yet another repository). Salvage never pushes through that
alias: unpublished nested work is kept in a verified local bundle. A local path to any other
repository, including one whose remote names a different repository or no remote at all, still
refuses.

Two opt-in `remove` flags (also accepted by `remove-agent-batch` and `retire-pending`) reclaim
dead-owner agent slots that the checks above otherwise refuse forever, by keeping the work in a
verified local bundle first. Both are off by default; without them those slots keep their refusals.
A third, `--archive-private-history`, covers unpushed private history in any submodule; it is
described after them.

`--archive-drifted-checkouts` covers a checkout that is on another branch than the recorded one, on
a detached HEAD, or whose remote URL changed ("branch changed ... update the recorded checkout",
"not detached", "remote URL changed"). Nobody can update the record once the owner is gone, so the
flag applies only when the owner is proven dead: its exact process identity is gone (or no owner was
recorded) and the registered liveness command answers dead. A live owner, including one that
consented with a handoff, keeps the refusal; an owner that ran `wrkslots release` qualifies only
once it has exited and the registered liveness command answers dead, and `recover` checks that
again before it resumes such a removal.

For each drifted checkout, removal makes the ordinary salvage commit of its found HEAD and its
uncommitted and untracked non-ignored files. Further parents keep what that commit alone would
lose: a commit of exactly what the checkout's own index stages and a commit of its worktree read
through a copy of that index (a file staged and then deleted, or force-added past `.gitignore` and
edited), when either differs from HEAD and the salvage commit; and the tips of commits that only the
worktree's own HEAD reflog, pseudorefs (`ORIG_HEAD`, `FETCH_HEAD` or any other top-level file of
its Git directory named like one, such as a custom `MY_HEAD`), per-worktree refs (`refs/worktree/`,
`refs/bisect/`, `refs/rewritten/`) or their reflogs reach (both object names of every reflog entry are read) and
that no branch, tag or other shared ref outside `refs/remotes/` contains, since removing the
worktree would leave them unreachable. The salvage commit and the complete history it reaches go
into a self-contained bundle under the control directory's `wrkslots-salvage/` (or
`--salvage-archive-root`), read back by a fresh bare clone, the exact ref, and
`git fsck --full --strict`. Nothing is pushed, and no remote is asked whether HEAD is published,
because a changed remote URL may name a different repository.

A linked worktree's submodule repositories live in its own Git directory and are deleted with it.
The checkout's submodules are never pushed, and each submodule's salvage commit likewise keeps its
index state and every commit that its own refs (remote-tracking refs and tags included), stash,
reflogs and pseudorefs reach, and every commit object in it that nothing names (a dropped stash),
unless a ref of a repository removal keeps contains it: the source submodule repository, and the
submodule's remote when that remote, as configured or as the invoking user's Git configuration
rewrites it (`insteadOf`), is a local repository outside the slot (at its canonical or fenced
path) and outside the Git directories of its checkouts. Every ref of such a repository counts,
`refs/remotes/*` included, and so does every branch and tag the submodule's recorded remote
advertises now (asked only about commits those repositories leave; see "Unpushed private history
in a submodule" below). A submodule whose remote lies inside the slot gets its bundle, and then
refuses after the path fence, because its remote no longer exists where it is configured. A submodule with any such state is kept in its own verified
local bundle instead of being recorded as already published.

Drift archiving refuses what such a bundle cannot keep: a content filter or `lfs.*` setting in a
checkout's or submodule's repository configuration, Git LFS storage in its Git directory, a Git
repository embedded in an untracked directory, a module repository in the worktree's Git directory
that the checkout no longer lists as an initialized submodule, attribute rules in
`.git/info/attributes`, reftable ref storage, and shallow history that holds anything to keep. The salvage receipt, in the event log, the finish journal and
the archive row, records `archive_reason: recorded-checkout-drift` and a `recorded_checkout_drift`
object with the recorded and found branch (null when detached) and remote URL digests. Every later
check, before the path fence, after it, and in `recover`, compares the checkout with that object
instead of the record and derives the salvage commits again, so any further change refuses.
Gitignored files are not kept, and branch refs, including the recorded one, stay in the source
repository, as for every agent removal.

`--archive-nested-cache-repositories` covers a Git repository nested in a configured cache
directory, such as a vendored dependency that a build copied under `target/`, that is not provably
disposable only because of its content: commits no counted remote-tracking ref contains, stash
entries, or uncommitted or untracked non-ignored files (Cargo's `.cargo-ok` marker in a dependency
checkout is one). Every structural check still runs and still refuses: a `.git` file or link, a
bare configuration, alternates, linked worktrees, module repositories, remotes defined in
`.git/remotes` or `.git/branches`, includes, content filters, `core.worktree`, URL rewrites, an
operation in progress, gitlinks, assume-unchanged or skip-worktree entries, `.git/info/exclude`
rules, a self-ignored `.gitignore`, a remote name with `/`, a shallow history, any `lfs.*` setting
in the repository configuration, and any entry in `.git` that is not part of Git's own layout
(Git LFS storage, wherever a setting put it, among them), which a bundle cannot carry. Otherwise the
repository is kept in a bundle under the control directory's
`wrkslots-salvage/<machine>/<slot>/<generation>/nested/` (`--salvage-archive-root` does not apply)
holding every ref, HEAD, every commit object (each commit no other commit names as a parent gets a
ref), one commit of exactly what its index stages when that differs from HEAD, and one salvage
commit of its worktree read through a copy of that index, ignored files included, because an ignore
rule can itself be unpublished work. Nothing is written to the nested repository. The bundle is
unbundled into an empty repository, its refs are compared with the expected ones, and
`git fsck --full` must pass (not `--strict`, which rejects formatting quirks common in third-party
histories); a schema-1 receipt binds its SHA-256. The repository is judged again immediately before
deletion, which finds and rechecks the same bundle. Objects that no ref or commit reaches (a
dangling blob, tree or tag) are not kept. The slot-removed evidence and the human output name the
bundle. The finish journal records the flag, so `recover` judges the remaining caches the same way.
All of this nested work shares the removal's nested-repository time allowance, and a large
repository can refuse for it.

Both flags keep files as their exact bytes: the commands that add them set `core.autocrlf=false`
and `core.attributesFile=/dev/null`, ignore system attributes, and read attributes from the empty
tree instead of any `.gitattributes` in the worktree, committed or not, and they read every tracked
file again rather than reuse a blob that conversion made when it was staged.
`.git/info/attributes` cannot be switched off that way, so a repository with rules there refuses
(a nested repository with one refuses salvage).

### Unpushed private history in a submodule

A slot's copy of a submodule has a repository of its own, which removal deletes with the slot.
Ordinary salvage keeps its HEAD and its worktree. Anything else that repository holds (commits
on local branches or tags, in the stash, in reflogs, or named by nothing) is unpushed private
history, unless something that survives removal reaches it: the salvage commit, a ref of the
source submodule repository in the primary checkout, a ref of a local mirror outside the slot,
or a branch or tag that the submodule's recorded remote advertises now. The remote is asked only
about commits the local repositories leave, so a submodule whose refs those repositories already
hold costs no network call. For a submodule its source still declares, private history refuses
before anything is salvaged:

```text
unpushed private history in submodule product/component: 2 commits on 2 refs not on any remote
(refs/heads/side, refs/tags/local-tag). Removal deletes the slot's own copy of its repository,
so it would delete the only copy. remedy: keep that history in a verified local bundle in the
salvage archive, never pushed, by rerunning 'wrkslots remove slot01' with the same options plus
--archive-private-history; or publish it by hand and rerun remove
```

A remote-tracking ref of the recorded remote counts like any other ref. When the commits only such
refs reach are private, the remote has deleted that branch or moved it to a commit that does not
reach them, and the refusal says which, for example `...; 2 of those commits only on stale
refs/remotes/origin/feature-x, deleted upstream`. In `remove-agent-batch` and `retire-pending`
this refusal is an ordinary per-slot refusal: the slot is reported and left in place, and the
other slots are still attempted.

With `--archive-private-history`, that submodule is never pushed: its salvage commit gains the
private tips and its index state as extra parents and is kept in a verified local bundle, as
described below. Its uncommitted work is salvaged as it always was.

Bundling reads the submodule's objects from its own store (for a submodule in a linked
worktree, the per-worktree module store) with the parent checkout's module store and the
stores its own alternates name as read-only alternates, never with a lazy fetch, so objects
only the parent store holds still bundle. A kept commit whose missing objects are all
promisor gaps — a partial clone legitimately never fetched them — was already incomplete in
every store: it is left out of the salvage commit, the removal says how many were excluded,
and the salvage receipt records each one under `excluded_incomplete_history` with its first
missing object and the reason `already-incomplete history, promisor gap`. A kept commit that
reaches any other missing object still refuses, naming the commit, the object, and every
store searched, and nothing is removed.

When the primary repository no longer initialises a submodule that the slot's checkout still holds,
the slot's copy is judged by its own recorded remote: a published HEAD is recorded as
`remote-verified`, an unpublished one is kept in a verified local bundle, and uncommitted changes in
it refuse ("submodule NAME has uncommitted changes and its source no longer declares it"). Its own
repository is the only copy of everything else it holds, and removal deletes that repository, so
none of its own refs count as kept. As for every submodule, removal asks the recorded remote which
branches, tags and salvage refs it advertises now (`git ls-remote` with the recorded URL, your global Git configuration ignored). A
commit counts as kept when one of those reaches it. An advertised commit already in the submodule
counts directly, and so does an annotated tag whose exact tag object is there, through the commit
it names. When commits remain, the advertised tips missing locally are fetched, commits only, into
an empty temporary store inside the slot, and anything they bring counts too. A local mirror
outside the slot still counts as well. Only the recorded remote is asked; a commit that only some
other repository (an upstream the remote was forked from) holds is not counted.

Whatever remains is unpushed private history: commits on local branches or tags, in the stash,
in reflogs, or named by nothing. Removal refuses and counts it, for example:

```text
unpushed private history in submodule product/component/leaf: 2 commits on 2 refs not on any
remote (refs/heads/side, refs/tags/local-tag). Its source no longer declares it, so removal would
delete the only copy. remedy: keep that history in a verified local bundle in the salvage archive,
never pushed, by rerunning 'wrkslots remove slot01' with the same options plus
--archive-private-history; or publish it by hand and rerun remove
```

If the remote could not be asked, the refusal says so, and nothing counted as kept. To keep the
history, rerun the same command with `--archive-private-history` (also accepted by
`remove-agent-batch` and `retire-pending`). The private tips become extra parents of the
submodule's salvage commit, and that commit goes, with its complete history, into a self-contained
bundle under the control directory's `wrkslots-salvage/` (or `--salvage-archive-root`). The bundle
is read back with a fresh bare clone, the exact ref, and a full fsck, as for every local archive.
Its receipt records `archive_reason: private-history-kept`, and the warning line names the kept refs
and commits. Nothing is pushed: removal never pushes this history on its own. Uncommitted changes
in such a submodule still refuse with or without the flag.

Not everything the scan finds is kept. The remote is also asked for its `refs/salvage/*`, and
what those reach is already published. A stale remote-tracking tip that its reflog shows was
pushed from this slot is kept at any age; one that was only fetched is kept only while the
tracking ref last changed within the repository's effective `gc.pruneExpire` (two weeks by
default). A commit no ref, reflog entry, or pseudoref names (a dangling commit) is not kept
when the source store already holds the commit and its root tree, nor when its object is
older than that expiry — age is measured by object mtime, as `git prune` measures it, never
by committer date. Every salvage receipt counts the tips in
`private_history_counts` by category (`named refs`, `stale pushed`, `stale fetched recent`,
`stale fetched past prune expiry`, `dangling, held by source store`, `dangling, slot-only,
kept`, `dangling, slot-only, past prune expiry`), and removal prints how many it is not
keeping before anything is deleted.

A commit named by a `refs/rescue/*` or `refs/salvage/*` ref is an exception to that age rule:
it is never dropped for age, including when it is only an ancestor of a dropped tip, unless
`--discard-rescue-ref-history` is given. Every commit removal drops, for any reason, is listed
by full SHA and naming ref in the salvage receipt's `dropped_private_history` — up to 64
entries inline, beyond that as a bounded summary (count and canonical digest) plus a manifest
sidecar at `file` in the salvage archive holding the full list. That receipt key is a level-3
record field: it is written only when the project's `writer_ceiling` configuration is at
least 3; below that ceiling the same list is recorded in the `dropped-history/` manifest
sidecar alone, a file no record reader parses. And every checkout scanned
prints a `private-history scan:` keep/drop line, with `nothing private` when there is nothing.
A tip (a ref, reflog endpoint or pseudoref) whose object no local store holds refuses removal
by default, naming every such ref and full SHA; passing
`--archive-unresolvable-private-history` bundles what can be kept instead and names every
unresolvable tip in `dropped_private_history` and on stderr, which is the way past reflog
names in a promisor or filtered clone that name commits the store never held.

To restore the kept history, fetch the archive ref that the receipt (`archive_bundle`,
`archive_ref`) names from the bundle into any clone of the submodule's repository. The salvage
commit's parents after the first are the kept tips, and its message lists them as `kept:` lines:

```sh
git fetch "$ARCHIVE_BUNDLE" "$ARCHIVE_REF:refs/heads/wrkslots-restored"
git log -1 --format=%B wrkslots-restored      # the kept: lines
git branch side <commit>                      # recreate a ref the refusal named
```

An annotated tag is kept as the commit it names, not as its tag object.

### Removal records the refs it found

Each salvage receipt of an agent-slot removal (`remove`, `remove-agent-batch`, `retire-pending`)
carries a `ref_inventory` of the refs that removal is about to delete from that checkout. Removal
gathers it after salvage and before the path fence. You find it in the finish journal, the
slot-removed event and `records[].salvage[]` of `ARCHIVED.<machine>.json`. It is evidence only:
nothing is fetched, and a failure to read the refs is recorded as `{"error": "..."}` instead of
refusing removal.

- `scope`: `repository` when the checkout's Git directory is its repository's common directory (a
  submodule's own repository, or a clone). Removal deletes that whole repository, so every ref is
  listed: branches, tags, the stash, remote-tracking refs and notes. `worktree` for a linked
  worktree of a repository that stays; only its private refs (`refs/worktree/`, `refs/bisect/`,
  `refs/rewritten/`) are listed, since its branches stay in the source repository.
- `head`: the ref HEAD names, or null when HEAD is detached.
- `count` and `sha256`: how many refs, and the SHA-256 of their lines `OBJECT REFNAME` (each ending
  in a newline) in ref-name order.
- `refs`: the `[REFNAME, OBJECT]` pairs, when there are at most 64. Otherwise `file` names a sidecar
  `wrkslots-salvage/<machine>/<slot>/<generation>/ref-inventory/<checkout>.json` in the salvage
  archive root, which holds the same fields and the full list.

To audit a removal later, list each receipt's refs, then check that each object is on a remote or
in the receipt's bundle:

```sh
jq -r '.records[] | select(.slot == "slot01") | .salvage[]
  | "\(.checkout) \(.ref_inventory.scope) \(.ref_inventory.count)"' \
  worktrees/ARCHIVED.<machine>.json
```

For `recover-absent-agent-row(s)`, only the digest of a checkout's remote URL was recorded. A source
repository whose remote has since moved between the GitHub spellings above for the same owner and
repository (for example from `git@github.com:` to `https://github.com/`) is accepted when the
recorded digest is that of one of those spellings; any other change still refuses.

## Import older slots

For a live slot already at its final managed path, run `import-existing` first as a dry run, then
repeat with `--apply --verified-live`, its live `--owner-pid`, and the current
`--coordinator-pid`. The owner may be the invoking process. A coordinator repairing another live
owner's slot must name an owner process that descends from that coordinator and whose working
directory is inside the slot; liveness without that path evidence refuses.

```sh
wrkslots import-existing slot01 --help
wrkslots import-existing slot01 --slot-type agent --coordinator-authorized \
  --agent codex-1 --task task-123 --purpose "continue task-123" \
  --repo product=../product --apply --verified-live \
  --owner-pid "$OWNER_PID" --coordinator-pid "$COORDINATOR_PID"
```

For a slot whose owner has exited, use the older version 3 `worktree-state.json` as evidence instead
of reconstructing ownership from the directory. Run `import-existing SLOT --from-state-file
worktree-state.json --source-host-id ID` as a dry run, then add `--apply` and the current
`--coordinator-pid`. The source row supplies the agent, task, purpose, allocation time, checkout
paths, and exact owner process generation. Because the older owner sidecar omitted the stable host
identity, `ID` must be the current source host's `/etc/machine-id`; a mismatch refuses. The imported
row starts a fresh heartbeat time-to-live. Its prior `active`, `lease-quarantined`,
`owner-lease-revoked`, or `release-requested` status is retained as evidence, never treated as
permission to remove. If the older row omitted its task or purpose, the active record says that the
field was not recorded; it does not invent what the slot held, and the exact source row remains
attached. The slot row's current task is used when present; the owner sidecar is only the fallback
when that row field is absent, because the sidecar describes the owner process at binding time.
Likewise, its agent name is retained as provenance rather than treated as a current assignment:
several older rows may name the same agent, and those rows do not prevent that name from owning one
new live slot. The ordinary registry still refuses two live assignments for one agent. A
source-file import also refuses while its exact recorded owner process is still live; that owner
must use the ordinary live import path instead.

Name each source row's checkout repositories with `--repo NAME=PATH`; `NAME` is the prefix of its
`NAME_path` field. A source row with nested paths remains nested even when newly created slots use the
flat layout. An empty residual slot directory can be imported with no `--repo`: its exact source row
is retained, and removal later verifies that the directory contains no checkout before recording
that there was nothing to salvage. A present checkout without a matching `--repo` refuses and
prints the missing flags. A row with no owner sidecar also refuses before writing a journal or
active row, because its owner death cannot be established.

Every applied import writes the complete candidate row to the append-only operation history before
publishing it in ACTIVE. If the importer exits after that write, any later participant runs
`wrkslots recover --coordinator-pid PID`; recovery does not reread the older state file or depend on
the original coordinator. Other unregistered slot directories are retained while the selected slot
is verified. Source rows whose physical directories are already absent remain in the older
file as history rather than being fabricated as active storage.

## Recover ownerless validation paths

Do not fabricate an ACTIVE owner for an unregistered validation path. `import-existing` remains the
route for a demonstrably live owner or an exact owner generation from a retained row; `remove`
remains the route for a registered row. Destructive recovery of an ordinary ownerless linked Git
worktree is disabled because wrkslots cannot atomically exclude both the checkout and its
same-UID-writable Git administration. Preserve and inspect it. The ownerless recovery route remains
available for `validate-cargo-*` directories:

```sh
wrkslots recover --coordinator-authorized --coordinator-pid "$COORDINATOR_PID" \
  --ownerless-validate-cargo-home worktrees/validate/validate-cargo-example \
  --recovery-note "the retained run handle has no Cargo-home field"
```

The Cargo-home form may instead use
`--completed-record ignored/validate/runs/validate-example.json` to bind cleanup to an exact
terminal run record. A recordless path requires a non-empty explanation, but prose is not
authority: wrkslots records the exact path and filesystem identity and independently verifies that
no retained record names it and no process uses it. Cargo homes must have the exact configured
parent and `validate-cargo-*` name and cannot be Git worktree roots. The cleanup retains positive
cwd, executable, root, descriptor, mapping, and mount checks, then deletes only the excluded path.
Any later participant may resume its journal with plain `recover --coordinator-pid PID`.

Deletion itself needs one deployment provision. After the final liveness census, wrkslots moves
the fenced path into a root-owned mode-000 guard under a trusted sticky parent and deletes it
through held descriptors, so no same-UID process can rename, reopen or replace it in between.
That parent must be a canonical root-owned (uid 0, gid 0) directory with mode 01777 on the same
filesystem as the path being removed. The built-in candidate is `/data/misc`; the
`validation_exclusion_roots` configuration key in `.wrkslots.yml` adds more candidates after it,
and the first qualifying candidate in list order hosts the guard. Configuration only offers
candidates: every one must pass the same ownership, mode, canonical-path and same-filesystem
checks, so listing a directory can never weaken the guarantee. There is deliberately no command
flag for this; the list is project configuration, reviewed with the project.

When no candidate qualifies, cleanup refuses and names the path it judged, its filesystem, and
each candidate with the exact reason it failed (missing, not canonical, wrong mode, wrong owner,
or another filesystem). Provision one directory on the filesystem that holds the validate paths,
then list it and rerun the same recover command:

```sh
sudo install -d -o root -g root -m 1777 <mountpoint>/.wrkslots-exclusion
```

```yaml
validation_exclusion_roots:
  - <mountpoint>/.wrkslots-exclusion
```

`wrkslots doctor` warns, once per validate filesystem, when none of its candidates qualifies;
the warning is diagnostic and does not change doctor's result. Uniqueness among qualifying
candidates is not required: the removal journal records the chosen root, guard and their
identities, and crash recovery revalidates those recorded values.

`--ownerless-validate-checkout` remains accepted so existing automation and pre-upgrade journals
fail with an explicit preservation message. It performs the bounded authored-work,
HANDOFF, submodule, remote-binding, and liveness checks, but it does not create a cleanup journal or
remove the linked worktree. An initialized submodule is itself a preservation reason even when Git
configuration would otherwise hide its state.

This targeted route does not hide anything from ordinary `status`: every other unregistered
directory is returned as a typed inconsistency beside the full readable roster. Status is
diagnosis, not permission to mutate. During a larger deliberate migration, the global
`--allow-existing-unregistered-worktrees` flag may accompany the exact cleanup command; it retains
all other paths.

### Build output in retained frozen checkouts

`classify-ownerless-validate-batch` and `recover-ownerless-validate-batch` keep a current frozen
checkout whose run produced no result only when the clone and every initialized submodule are
pristine. Git reports a fully ignored directory as one `! dir/` line, so a build that writes its
target directory inside the checkout makes every such clone read as not pristine, and it blocks
admission. Name that output in the `reclaimable_ignored_paths` configuration key, as
checkout-relative paths or globs (the same rules as `cache_globs`: a literal first component, no
`..`, never `.git`):

```yaml
reclaimable_ignored_paths:
  - ignored/split/target
  - 'ignored/**/out'
```

When every status line is an ignored path, wrkslots walks it and accepts the clone as pristine only
if each ignored entry is a regular file or directory inside a named subtree, or a directory on the
way to one that holds nothing else. Any other ignored file, a symlink, a special file, a nested
`.git`, or a file-system crossing still keeps the clone preserved. The walk stops after 500,000
entries or 20 seconds, and never runs past the batch's shared census deadline. Hitting either bound
refuses that one checkout (it is kept and blocks admission) and the rest of the batch carries on.
Absent or empty, the key changes nothing: any ignored file keeps the clone preserved. The key only
changes classification; the checkout stays on disk either way. Builds without the key refuse it as
an unknown field, so upgrade every client that shares the configuration before adding it.

### Release one incomplete retained frozen checkout

A frozen checkout whose run ended COULD_NOT_RUN with no result stays on disk for good: the batch
commands keep it, because nothing proves it holds no evidence. When an operator knows it holds none
(say the result was lost to a defect that has since been fixed), release that one checkout:

```sh
wrkslots release-frozen-incomplete --coordinator-authorized \
  --coordinator-pid "$COORDINATOR_PID" \
  --frozen-validate-checkout /srv/.proj-frozen-validate/validate-fresh-abc \
  --completed-record ignored/validate/runs/validate-abc.json \
  --repository repo --reason "result lost to a fixed parser defect"
```

Without `--yes` the command only prints its plan: the checkout's size, the run-record digest, and,
for the clone and each initialized submodule, whether a remote already holds its HEAD. Before
printing anything it applies the same proof the batch uses to retain such a checkout: an
authenticated current incomplete run-record, a dead run process, a pristine clone
(`reclaimable_ignored_paths` applies), and no process, open file or mount using it. It refuses a
checkout with a recorded result (`recover-ownerless-validate-batch` removes those), any live
reference, and a blank `--reason`.

With `--yes` it then:

1. bundles every HEAD that no remote holds, verifies each bundle, and writes its receipt under
   `<control>/wrkslots-salvage/`. It checks the clone's HEAD on the configured remote through
   `--repository`, and each submodule's HEAD in that submodule's own remote-tracking refs;
2. writes a note, `<control>/wrkslots-salvage/frozen-releases/<id>.md`, naming the operator, the
   reason, the checkout, the run-record, the size and the salvage. The notes sit under the salvage
   area, not in a new directory of their own beside it: in the nested layout the control directory
   is also the slots directory, so any unknown directory there reads as an unregistered slot,
   including to builds older than this command. Every build already treats `wrkslots-salvage` as
   storage;
3. proves the checkout again and removes it through the ordinary journaled ownerless validation
   removal. The `ownerless-validate-path-removed` event in the operation log records the release
   id, the reason, the operator and the salvage. The note's outcome line then says when it was
   removed.

An interrupted release resumes with plain `wrkslots recover --coordinator-pid PID`, which checks
the run-record and every salvage bundle again before it goes on. The run-record itself is kept.

## Socket nodes in a tree being recovered

A tree that destructive recovery reclaims may contain filesystem Unix socket nodes: the names a
socket's `bind()` created. A node outlives its socket, so most are stale, but a live one means a
process can still be reached through the tree. Earlier releases refused every tree holding one.
Now each node must be proven DEAD first. Any other verdict refuses the whole tree, naming the node
and the reason.

A node is DEAD only when all of this holds:

- No socket-table dump lists a socket bound to it. Each network namespace that a process of this
  user sits in, holds a descriptor to, or has bind-mounted is dumped through `NETLINK_SOCK_DIAG`.
  Namespaces that appear meanwhile are dumped too, round after round, until a read adds none (four
  rounds at most, then it refuses). A dump records the low 32 bits of the bound node's inode and
  the superblock's device. So an inode match counts as a candidate, never as a nonmatch, and
  where the device numbers differ (as on btrfs), one is calibrated by binding a socket in a fresh
  `.wrkslots-calib.*` directory at the tree's root. That directory is removed at once.
- A stream `connect()` and a seqpacket `connect()`, with no payload, are both refused
  (`ECONNREFUSED`), once before and once after the second dump. `connect()` looks a node's socket
  up by inode, in one table shared by every network namespace. A socket of the other type answers
  `EPROTOTYPE`, so only a node with no socket bound refuses both. Any other answer leaves the
  node not dead: a connection (closed at once), `EPROTOTYPE`, `EAGAIN`, a permission error, or the
  node disappearing.
- The node's device, inode, link count, mode and change time, and its directory's device, inode
  and change time, stay the same throughout.

A dump alone never proves a node dead. The kernel resumes each reply chunk by position, so
sockets closing at the same time can make it skip a live one. A dump can still prove a node LIVE.

Some namespaces cannot be read or entered: a non-dumpable process of this user, or a namespace
whose owning user namespace belongs to someone else (a service with `PrivateNetwork=yes`). These
gaps do not block DEAD once both probes are refused, because the probes do not depend on
namespaces. But they do so only after a self-test passes: a process in a fresh unprivileged user
and network namespace binds a non-listening stream socket, and the probes from this namespace must
answer exactly `ECONNREFUSED` for stream and `EPROTOTYPE` for seqpacket. The self-test runs at most
once per boot in each process. Its socket node is in a fresh 0700
`wrkslots-probe-selftest.<pid>.<start>.<tag>` directory under `/run/user/<uid>` (or `/tmp` when that
is missing), never under `TMPDIR`. The directory is removed on every path, and stale ones from a
crashed run are swept first. If that location lies inside a path being judged, the self-test does
not run and counts as failed. If it fails, every gap leaves its node UNKNOWN. Each overridden gap
is recorded in the verdict as "gap overridden by dual-type probe: ...". The finish journal of a
reclaimed path records them under `x.socket_proof`, along with the number of nodes proven dead.

A crash during calibration can leave a `.wrkslots-calib.<pid>.<start>.<tag>` directory behind.
`doctor` reports one whose creator has exited as `stale-socket-calibration`, and the next recovery
of that path removes it before its census.

### See what recovery would decide: `socket-census`

`wrkslots socket-census PATH...` reports every socket node under the paths, with the evidence about
each. It needs no project, never runs `sudo`, and reads only what this user can read.

```sh
wrkslots socket-census /path/to/checkout
wrkslots socket-census --format json /path/a /path/b
wrkslots socket-census --probe /path/to/checkout
```

Without `--probe` it writes nothing and never reports a node DEAD. A node with no socket in any
dump is reported as NO-OWNER-EVIDENCE, or as UNKNOWN when a namespace was out of reach; each such
gap is listed as REFUSED. With `--probe` it also makes the connect probes and any calibration, and
it removes stale calibration directories at each PATH. The report gives the number of dumps,
namespace rounds and seconds taken, which is the cost recovery pays for the same paths. The exit
status is 0 when no node is LIVE or UNKNOWN, 1 otherwise, and 3 when the census itself refuses.

## Recover registered validation rows with absent storage

If external cleanup removed disposable validation directories without retiring their ACTIVE rows,
generate an explicit bounded input from a fresh `wrkslots audit --format json`. Each registered row
includes its canonical `record_sha256`; copy only the intended rows into this form:

```json
{"schema": 1, "rows": [{"machine": "host", "slot": "validate-fresh-example", "generation": 1, "record_sha256": "<64 lowercase hex digits>"}]}
```

Inspect the read-only plan first, then apply the exact same file:

```sh
wrkslots recover-absent-validate-rows --input /path/to/rows.json
wrkslots recover-absent-validate-rows --input /path/to/rows.json --apply \
  --coordinator-authorized --coordinator-pid "$COORDINATOR_PID"
```

The command refuses agent rows, changed generations or row digests, holds, any path or Git
registration that still exists, unreadable handle/process/systemd evidence (including any handle
that repeats a JSON field), and any live process or
user service that may use the row. A retained run handle contributes its exact service unit and,
when recorded, process generation to the present-tense liveness proof; its run state is not treated as a validation
outcome. The configured agent-liveness probe is likewise not an ownership authority: an agent may
restart elsewhere, while a validation may outlive the agent that launched it. The resource proof is
the exact recorded owner generation, retained service identity when present, an all-process path and
mount census, all user services/scopes/jobs, and absent Git and filesystem state. The same run
handle, process, and user-systemd evidence is the liveness authority for validation slots whose
storage still exists; see "Time-to-live and process evidence".

The whole batch is preflighted before writing. Recovery then appends one archive transition per row,
records that durable prefix, and appends one ACTIVE-removal transition per row. A crash may expose a
prefix, not a fictitious all-or-nothing update; the journal makes that prefix resumable and refreshes
the compatibility snapshots before completion. Every archive keeps the established schema-2 shape,
records physical storage as removed (its disposition at archive time), and states that the validation
outcome remains unknown. Rerunning the same command or plain `wrkslots recover --coordinator-pid
PID` resumes safely. Do not infer a validation result or run number from this registry repair.

A row whose checkout directory is gone while its source repository still registers it refuses
with "Git still registers absent validation checkout". Never clear that with `git worktree prune`:
it is repository-wide, and it also drops the registration of every other worktree whose
directory is momentarily absent (an unmounted image, a bind that is down). Add
`--prune-own-registration` to the `--apply` run instead. It retires exactly the requested rows'
own registrations, each in the row's recorded repository, before the recovery runs.

First, for the whole batch, every check that makes the recovery refuse before a change runs:
partial atomic updates and validation-batch seals (a running `remove-validate-batch` may keep a
registration on purpose), interrupted mutation journals, each row's exact identity and local host,
no hold, no storage left apart from the registration, dead owners, retained validation handles
whose processes are dead, and the host process census. Then every retirement is prepared and
checked; a refusal in any row of the batch changes nothing in any row:

- the checkout is proven deleted by the proof the removal routes use: a missing path proves
  nothing while the slot's storage (a worktrees-image subvolume or bind record, a per-slot image,
  a mount at the slot path) may be mounted where this command cannot see it; otherwise it refuses
  `registration-path-unproven` (refusal class `moment`);
- Git must list exactly one spelling of the path (the recorded one, or the same path through a
  symlinked directory), exactly one admin directory under the repository's `worktrees/` must name
  it, every admin directory must be readable, and Git's lock state must agree
  (`registration-ambiguous`, class `operator`, otherwise);
- a lock with any reason but wrkslots' own `in worktrees image` refuses
  `registration-foreign-lock` (class `operator`);
- the private submodule repositories inside the registration (`worktrees/<id>/modules/`) must be
  counted completely, as the unit-proof teardown requires (`registration-submodules-unknown`,
  class `moment`, otherwise).

Then each prepared registration is retired, one row at a time. Right before each retirement the
row is proven again as the plan proved it (no hold, the exact ACTIVE record and generation, a dead
owner, no interrupted mutation), outside the registry locks and validated under them by the
history tip, as every prove-then-recheck command is (#2125): a hold, an adopt or any other write
in between moves the tip and the proof is redone. Holding the locks only for a few constant-time
steps, seals, partial updates and a fenced path of the row are refused again, and the deletion
proof is read again while wrkslots' own lock is still in place (`registration-path-unproven`
changes nothing). Only then is the own lock dropped (a lock that appeared since the plan refuses
`registration-foreign-lock` and changes nothing) and exactly that admin directory retired the way
a removal retires it after a proven delete: moved out of `worktrees/`, the path checked again,
then deleted. A row archived, replaced by a new generation or changed since the plan is skipped
with a `wrkslots: registration-kept:` line and left to the recovery. No Git command that can
delete files runs. An entry the retirement keeps (the path reappeared, an OS error) stays
registered and refuses `registration-prune-failed` (class `moment`), naming its lock state as it
is now.

Each retirement is reported on stderr as a `wrkslots: registration-pruned:` line (and one
`wrkslots: submodule-admin-retired:` line with its bytes per private submodule repository), as
`PRUNED` lines in human output, and as `pruned_registrations` in `--format json` (repository,
recorded and registered path, admin directory, lock, HEAD, submodule admin), on every exit,
including a later refusal or error. Nothing else records it. The refusal names are a stable
interface: names are added, never renamed. The branch ref stays. Retiring is idempotent, so an
interrupted run leaves an unregistered absent row that the next run recovers. A row refused for any
other reason, or in a batch where any row refuses before the retirements, is not touched; another
repository that also registers the path is not touched either.

Archive readers tolerate newer record shapes (#1582): an archived record whose checkout is
contained in its slot but uses a VCS or layout this build does not know is quarantined and
reported (`quarantined_records`), and the rest of the archive still loads. A Git checkout
outside its slot still refuses the load by name. Archive writers must not emit a new record
shape until the reader-side acceptance has shipped.
Cross-user process evidence uses passwordless `sudo -n` with fixed root-owned `find` and `grep`
binaries and refuses if that read-only census is unavailable or incomplete. Use `--format json` when
another tool needs the typed per-row outcome.

With `--format json` the result is `{"schema": 1, "rows": [...]}` (plus `lock_seconds` after an
apply). Each row names `machine`, `slot`, `generation`, `outcome` (the read-only, recovered,
already-recovered, or refused outcome) and a human-readable `detail`. Every `refused` row also carries
two typed fields, and when a refusal aborts the whole command the same two fields appear on the
top-level object (a refusal before any row could be judged, such as an unreadable input file,
returns a top-level `{"schema": 1, "status": "refused", ...}` object instead):

- `refusal_class`: why the row refused, decided where the refusal is raised, never from its
  message text. `busy` means a live mutation (a lock, a live journal, or a validation-batch seal
  still in progress) holds what the call needs; retry soon. `moment` means the host state at this
  moment (a census bound, changed process evidence, a live process that may still use the row);
  retry later with no row change. `owner` means the row's recorded owner is still live or its
  heartbeat has not expired; it clears when that owner exits or the heartbeat expires. `operator`
  means an operator step is required (lift a hold, run `wrkslots recover`, inspect interrupted
  state, or fix the call). `row` means the row's own record, this host's identity, and the
  wrkslots code decide it (not a validation row, a changed generation or digest, storage or a Git
  registration still present, a row recorded for another host); no retry helps until one of those
  changes.
- `retryable`: `true` for `busy`, `moment`, `owner`, and `operator` (the refusal can clear with
  no change to the row record or the wrkslots code); `false` only for `row`.

Branch on `refusal_class` and `retryable`, never on the `detail` text, which stays free to be
reworded. The fields are output only; nothing about them is persisted.

Root-owned build output inside a slot (left by builds run in a root-isolation box) does not block
removal: before deleting the checkouts, `wrkslots remove` deletes each entry not owned by the
invoking user with one `sudo -n rm -rf` scoped to the fenced slot directory. Every candidate is
checked, after resolving its parent, to lie under that directory; anything outside is refused, a
symlink is deleted as the link itself and never followed, and each deleted path is logged.
Mode-0555 directories the invoking user owns (build output, for example) do not block removal
either: after every judgment and before the first deletion, removal adds owner write and execute
to them on the fenced tree's own mount, never through a symlink, and recovery archives the residue
of a journaled checkout whose `.git` and registration Git already deleted. While a dead remover's
finish journal still fences one slot, another slot can be held or unheld, but a removal that needs a
journal of its own refuses naming the fenced slot, to be recovered first; it never takes over that
journal.

## Relocate a moved source repository

A checkout's recorded repository path is its Git evidence. When the source repository moves, for
example from `../tools` to `../tools/tools`, `status` reports every row that names
it as `repository-evidence-unavailable`, and no mutation of those rows can proceed. First repair the
Git link of each present checkout, then plan and apply the relocation:

```sh
git -C ../tools/tools worktree repair PATH-OF-EACH-PRESENT-CHECKOUT
wrkslots relocate-repository ../tools ../tools/tools
wrkslots relocate-repository ../tools ../tools/tools --apply \
  --coordinator-authorized --coordinator-pid "$COORDINATOR_PID"
```

The command changes only the repository path, and only on rows of this machine that record FROM.
It refuses unless TO is the same repository: FROM must no longer be a Git repository; TO must be the
top of one; every present checkout recorded under FROM must be a linked worktree whose Git directory
lies in TO's common directory, that TO lists, and whose recorded branch exists in TO; and every
affected checkout's recorded HEAD, start point, and remote URL must match TO. A clone of the same
remote holds the same commits and URL, so the linked-worktree check is what tells the repository
apart. A row whose storage is gone has no Git directory of its own, so at least one present checkout
from the same FROM must vouch for the move, and every affected row moves in the same command. Rows
without storage are written first, so an interrupted apply can be rerun while the present checkouts
still record FROM. Each row gets one `repository-relocated` event. The plan prints each row's new
record SHA-256 for a later `recover-absent-agent-row`.

A wrkslots client without `../NAME/PATH` support refuses to read a registry that records such a path.
Upgrade every client of the registry, including other checkouts that run their own copy of wrkslots
against it, before `--apply`.

## Recover absent agent rows and ownerless agent worktrees

Agent storage is never treated as disposable. For an exact ACTIVE agent row whose checkouts are
gone, take `machine`, `slot`, `generation`, and `record_sha256` from a fresh JSON audit and
inspect the read-only plan before applying it. A slot still standing only as its own empty
worktrees-image subvolume belongs to this same command (#3499). The plan names that storage step
first (`detail=empty-slot-subvolume planned_storage_step=remove-empty-bind-subvolume`, or
`direct` in the direct layout), and a plan writes nothing. With `--apply`, recovery proves the
storage exactly as an aborted create's is proven -- this project's image by its loop backing,
this slot's subvolume, no foreign or stacked mount, and emptiness read through the descriptor
whose mount id was checked -- then re-runs the whole census, re-proves the subvolume empty, and
removes it through the ordinary slot removal, which checks beneath a bind and re-establishes the
bind rather than deleting anything it finds there. Content that arrives late, or a mount it can't
prove its own, refuses with the row, journal and slot standing; a census refusal (a process in the
slot, say) withdraws a journal that hadn't pushed or removed anything yet while the subvolume still
stands mounted, exactly as the first census does, so a fresh plan is the retry. The journal names
the subvolume itself, not just its kind, because a crash after the unmount leaves an empty plain
directory and nothing else on disk says which subvolume in the image was this row's: a resume
finishes whichever window it finds (the record dropped, the subvolume deleted, or only the
directory owed) under the same census, and content in the slot or the subvolume still refuses
intact, and a peer view a crash left standing comes down before anything is deleted. Once the
leftover stands unmounted, a census refusal never withdraws that journal, and neither does storage
the recheck can't decide, since no fresh plan could reach the row again. Only that journal selects
the unmounted
shape, so a fresh plan still refuses a plain empty directory. Audit reports the mounted shape as
`RECOVERABLE` with this command as its reason, and a nonempty slot stays blocked. Never
hand-unmount such a slot, and don't reach for `recover --abort-create`: that verb needs a create
journal an ACTIVE row hasn't got.

A gone Eden checkout is judged the same way, in this command. Its backing store must still know
the exact recorded head, which recovery checks with `present()` and `--hidden` so nothing
autopulls and a hidden head still counts. Recovery pushes nothing for an Eden checkout, removes
no Eden registration, and touches no backing store; a missing backing or an unknown head
refuses by name. The archive says so, and it also says the drafts and working copy weren't
judged, because the mount was gone before recovery started.

```sh
wrkslots recover-absent-agent-row SLOT --expected-generation N \
  --record-sha256 SHA256
wrkslots recover-absent-agent-row SLOT --expected-generation N \
  --record-sha256 SHA256 --apply --coordinator-authorized \
  --coordinator-pid "$COORDINATOR_PID"
```

The command requires any recorded exact owner generation to be dead and requires the registered
liveness authority to report dead, with one exception: an authority verdict of alive (exit `1`) is
overridden, with a `NOTE:` on standard error, when the row records a usable owner and that exact
generation (PID, start ticks, and boot) is proven dead from the initial PID namespace. The authority
answers about an agent name, and another live process carrying that name -- a restarted session or a
leaked helper -- cannot use a row whose storage is gone and whose every owner operation binds the dead
generation. Without the exception such a row could never be recovered, and the one-slot-per-agent
rule would refuse every new slot for that agent. An unverifiable verdict (exit `2` or any other
failure) is overridden the same way, with a `NOTE:` on standard error: such a verdict can rest on
live panes the authority cannot attribute to any registered agent, and a pane that references
nothing of this slot is not evidence about this slot's agent. The authority's detail is recorded in
the archive entry's `validation` (and in the recovery journal as `liveness_unverifiable`), so the
unverifiable attribution stays on record. A live or indeterminate owner generation still refuses,
and while any checkout or unproven storage exists the ordinary refusal stands. The command then performs the same full-host process,
cgroup, mount, and user-systemd census used for absent validation rows. It does not claim the
vanished working tree was clean. Each recorded Git checkout commit must be preserved on that checkout's
own remote before its exact stale Git worktree registration is removed, in one of two ways:

- When the remote's URL is listed in `salvage_push_remotes`, the commit is pushed individually to a
  dedicated rescue ref and read back from the remote.
- Otherwise recovery publishes nothing. It accepts the checkout only when a ref already on that
  remote contains the recorded commit. Branches (`refs/heads/*`), rescue refs (`refs/rescue/*`), and
  tags (`refs/tags/*`) are searched first; only when none of them contains the commit are the
  remote's other refs, such as a hosting service's `refs/pull/*` or a user's `refs/archive/*`,
  fetched and searched, because a hosting service can advertise one or two refs per review. Any
  ref name Git accepts qualifies, including one of only two components such as `refs/stash` and one
  whose bytes are not UTF-8: names reach Git as their exact bytes, and output shows unprintable
  characters escaped. Persisted JSON (the journal, archive, events and salvage evidence) holds such
  a ref with each undecodable byte as literal `\udcXX` text, which readers decode back to the
  exact bytes; a ref can hold no backslash, so the spelling is unambiguous, and a valid UTF-8 ref
  is stored unchanged. The remote's refs are read fresh and fetched only into a temporary
  repository, under numbered names in `refs/wrkslots-fetched/`; no ref in the local repository,
  including `refs/remotes/*`, is read or
  changed, although fetched objects are stored in its object store. The plan prints the chosen ref
  as `remote_containment=[...]`, with the object the remote advertised for it (for an annotated tag,
  the tag object). The apply records it in its journal and checks again, with
  `git merge-base --is-ancestor` against a freshly fetched copy, immediately before removing each
  checkout's registration and again before changing ACTIVE. Recovery neither created nor protects
  that ref, so the archive says that the commit stays preserved only while the ref contains it.
  Ancestry is read from the commit objects, never from a commit-graph file. A shallow remote is
  refused: it can advertise a branch without holding that branch's older history, so its refs cannot
  show that it holds the recorded commit. Each fetch asks for complete history, so the remote is
  always asked, and reports whether it is shallow, even when every object is already local. Give
  such a remote complete history, for example with `git fetch --unshallow` there, then rerun.
  Listing the remote's refs is stopped and refused after 120 seconds, and each fetch after 300
  seconds. Each fetch names the recorded commit, and every advertised tip already held locally, as
  history the local repository has, so it does not download the recorded commit's history again. A
  branch whose history reaches local commits only through commits the local repository lacks can
  still download objects the local repository already holds.

  Because such a fetch stops at history the local repository already holds, every check that finds
  the chosen ref containing the commit is confirmed by fetching that ref alone, commits only
  (`--filter=tree:0` when the remote supports filtering; otherwise its full history), into a
  temporary repository whose object store starts empty. The commit must then be an ancestor of the
  ref using only what the remote sent; a remote whose own grafts or replacement refs hide part of
  the ref's history, or that lacks it, is refused. Push the commit to a branch on that remote, then
  rerun.

A checkout whose remote is not listed and that no such ref contains is refused by both the plan and
the apply. A resumed recovery whose recorded ref no longer contains
the commit is also refused, and it keeps the ACTIVE row, the journal, and the remaining
registrations. The archive is durable before
ACTIVE is changed and explicitly records that uncommitted, untracked, ignored, and HANDOFF contents
could not be inspected because storage was already absent.

Removing a linked worktree's registration deletes what Git keeps only for that worktree, under
`<common>/worktrees/<id>/`, and both a rescue ref and an existing remote ref preserve only the
recorded commit's history. On both paths, the plan, the apply, a resume, and the step immediately
before removal therefore each refuse while that directory holds any of the following:

- An index that stages content, or holds an unmerged conflict, that the recorded commit does not
  contain. Commit and publish that content, or reset the index to the recorded commit if it is not
  wanted, then rerun. Staged path names are read as the bytes Git stores, and the refusal shows
  unprintable bytes escaped.
- A per-worktree ref (`refs/worktree/*`, `refs/bisect/*`, or `refs/rewritten/*`) naming anything
  outside the recorded commit's history. Publish its commit and delete the ref, or delete the ref if
  it is not wanted, then rerun. A ref name that is not UTF-8 is shown escaped.
- A resolve-undo entry in that index whose content never appeared at the same path in the recorded
  commit's history. Resolving a conflict keeps the conflicting versions in the index, through later
  commits, and only that index keeps them. Path names are compared as the bytes Git stores, so a
  name that is not UTF-8 or that holds a carriage return is checked exactly; each history command
  is stopped and refused after 300 seconds. Publish that content, or reset the index to the recorded
  commit if it is not wanted (`GIT_INDEX_FILE=<common>/worktrees/<id>/index git read-tree <commit>`),
  then rerun.
- An unfinished merge, cherry-pick, revert, rebase, or bisect (`MERGE_HEAD`, `CHERRY_PICK_HEAD`,
  `REVERT_HEAD`, `BISECT_LOG`, `rebase-apply`, `rebase-merge`, or `sequencer`). Finish or abandon it,
  then rerun.

Reflogs, `ORIG_HEAD`, and `FETCH_HEAD` record past positions rather than unfinished work, and they
are deleted unchecked, as by every `git worktree remove`. Every remote check for a checkout runs
first. The final checks and the removal then run while recovery holds that worktree's `index.lock`,
so no Git command can stage or commit there in between. An `index.lock` that already exists belongs
to a Git command recovery cannot see, running or stopped, and refuses until it is gone. A resumed
recovery that finds the recorded commit pruned from the local repository fetches it back from the
remote ref that preserves it before making these checks.

Git also keeps a full clone of each submodule of a linked worktree in that directory, at
`<common>/worktrees/<id>/modules/<name>/` (a nested submodule under
`.../modules/<name>/modules/<nested>/`), so a submodule commit that was never pushed may exist
nowhere else. Before writing its journal, recovery examines every such repository. A commit is
unpublished when HEAD, a ref outside `refs/remotes/`, or a reflog names it, wherever it is stored,
or the repository stores it in its own object directory, loose or in any kind of pack, and nothing
names it, and no remote-tracking ref of that repository, or of the shared submodule repository
`<common>/modules/<name>`, reaches it. Recovery salvages each unpublished commit HEAD or a ref names
and each that no other unpublished commit has as a parent, so their history holds every unpublished
commit. A commit the repository stores whose history is incomplete refuses. A commit the repository
reads only through `objects/info/alternates`, and that nothing in it names, may belong to another
repository that shares that object directory; when no remote-tracking ref and no commit recovery
salvages reaches it, the row refuses, because it can be shown neither published nor salvaged. One
stored in the own object directory of another of these repositories that recovery examines is not
counted that way, since examining that repository covers it. A
reflog entry naming a commit Git cannot read refuses too (`git reflog expire --stale-fix --all`
drops such entries). Git skips a pack it has no usable index for without failing, so recovery
refuses a pack, in the repository's own object directory or one it borrows from, whose index is
missing, fails its checksum, or was not made for that pack (only the pack's header and trailer are
read), and also refuses when Git reports anything while listing the stored objects. An index that
passes those checks yet maps an object name to another object in its pack is not detected. A repository
using SHA-256 object names refuses. The plan prints what will happen to each submodule as
`submodule_salvage=[...]`.
For each submodule with unpublished commits:

- When the submodule's remote is listed in `salvage_push_remotes`, each commit is pushed to
  `refs/rescue/wrkslots/<machine>/<slot>/<checkout>-<generation>-submodules/<submodule>/<commit>` on
  that remote and read back. A remote given as a local path must keep its objects and refs outside
  the administrative directories recovery deletes. It refuses when the repository, or a directory
  of objects or refs it uses (an alternate it borrows from included), lies inside one of them, or
  it or a directory below it is one of them under another name, as a bind mount makes it; when a
  symbolic link lies below such a directory of objects or refs; and when a mount point lies below
  any of them.
- Otherwise, or when that push is refused, the commits are written with complete history to a local
  bundle under `wrkslots-salvage/`, verified like the salvage bundles described above. Before the
  removal, recovery refuses when the bundle's directory, or a directory below it, is a directory of
  the `worktrees/` directory of the common Git directory under another name, as a bind mount makes
  it, or when it is on storage the checks below refuse.

If salvage fails, the row is refused before its journal is written, and nothing is moved or
removed. Rescue refs already pushed and bundles already written for the row's other submodules
stay; a rerun accepts a rescue ref or bundle that already holds the same commits. Submodule state that salvaging commits
cannot keep also refuses: an unfinished operation, staged content or a resolve-undo entry in a
submodule's index, a shallow clone, a submodule repository with worktrees of its own, a ref naming
something other than a commit, a missing or unreadable commit, a Git lock file (left by a running or
stopped Git command), or an unsafe directory entry.

Recovery never deletes these repositories. While it holds the worktree's `index.lock` it renames
`modules/` to `wrkslots-recovery-modules/` and puts a regular file at `modules`, so a Git command
already running cannot make a repository there anew, then examines them once more; any unpublished
commit outside the recorded salvage refuses. Immediately before removing the registration it moves
them, by one rename and with their reflogs, to
`<common>/wrkslots-retained-modules/<slot>+<generation>+<digest>+<id>/modules/`, where `<digest>` is
the first 16 hexadecimal digits of the row's `record_sha256`, so neither a later row that reuses the
slot name nor a later checkout that reuses Git's `<id>` shares the directory. Recovery first writes
`wrkslots-retained-owner.json` there, naming the machine, slot, generation, `record_sha256`, and
`<id>`, and listing each entry of the administrative directory with its kind. A process that already
held a working directory or directory descriptor inside them follows the renames, so a commit it
makes after that last examination is neither salvaged nor recorded, but it stays in the retained
copy.

Removing the registration deletes everything below the administrative directory, and Git walks into
a mount point there and deletes what the mounted file system holds. A mount point at or below
`<common>/worktrees/<id>/` therefore refuses the row. Recovery also refuses when retaining the
repositories would lose an object they read: a symbolic link anywhere in `modules/`, or an
`objects/info/alternates` entry, followed as deep as Git follows them, that names a different place
once the tree is moved (an absolute path into `<common>/worktrees/<id>/modules/`, or a relative path
that leaves the moved tree into the administrative directory) or that names a place in the
`worktrees/` directory of the common Git directory, which Git deletes with a registration. Git
resolves an entry following symbolic links in order, so a `..` after a link climbs from where the
link points; recovery checks that place and also the one the entry names when normalized without
following links. A relative entry that stays inside the moved tree, or one that names the common
directory's own objects or a place outside the common directory, still works from the retained
copy. Any such place outside the moved tree refuses, though, when it or a directory below it is a
directory of `worktrees/` under another name, as a bind mount makes it, when anything below it is a
symbolic link, or when a mount point lies below it: Git reads objects there that the removal may
delete.

An entry that leads into a proc file system refuses, whatever it resolves to: `/proc/self/...`, and
`/dev/fd/...` or `/dev/stdin`, links into `/proc/self/fd`, name a different place for each process
that reads them, so recovery cannot see what a Git command already running there reads. The same
holds for a rescue remote given as a local path: the path, and each gitfile, `commondir`, or
alternates entry Git follows from it, as written and joined to where Git reads it, refuses when it
leads into a proc file system, since the Git command serving the remote resolves it from its own
place, not recovery's. The mount holding such a place outside the moved tree, a rescue remote's
storage, or the bundle's directory is examined too. A union file system refuses: one that does not
show its layers (`aufs`, `fuse-overlayfs`, `mergerfs`, `bindfs`, and the like), and any overlay
mount. The mount table names an overlay's layers only by the paths they had when it was mounted,
while the kernel holds the directories themselves, which a rename since can have put anywhere,
the administrative directory included; nothing shows which directories they are now. Storage
another mount namespace, a network file system, or a FUSE file system other than those named shows
is not seen.

Recovery makes these storage checks before it lists the objects of any repository, so a link,
alternates entry, or mount they refuse is reported as that, not as whatever Git reports while
reading through it. It reads `/proc/self/mountinfo` while examining the checkout and again before
moving the repositories. After moving them, immediately before the removal, it repeats every check above on
the retained copy, and also refuses a mount point at or below the retained directory. It checks the
retained directory itself as well, since a rename since the move can carry it into the
administrative directory: `wrkslots-retained-modules/`, the row's directory in it, and its
`modules/` must each still be a directory and not a symbolic link, `modules/` still the directory
moved, as identified before it was moved; resolved, they must name the place below the common Git
directory where recovery put them; and neither that place nor anything below it may be a directory
of the administrative directory under another name. Every directory of the repositories examined
there must still be at its place below `modules/`, the same directory: one gone, or another put in
its place, refuses, since the one examined may now be anywhere, the administrative directory
included. Each salvage is then checked again: a bundle and its receipt must still be where they
were written, below private directories outside every administrative directory recovery deletes,
and still hash to what was verified; a rescue remote given as a local path must still keep its
objects and refs outside those directories, and its rescue refs must still name the commits. A
rescue remote reached through the network is not checked again. Something made after that last
check is not seen. When that last check refuses, the repositories stay where they are (the refusal names the place to put them back if
they were moved) and a rerun moves them back.

A recovery stopped before the removal moves them back to `modules/` when it resumes, before checking
anything; until then every check of that checkout refuses. It moves nothing back, and refuses, when
the owner file names another row or directory, when the retained directory holds anything recovery
did not put there, or when an entry of the administrative directory that the owner file lists is
gone or has changed kind. That last means `git worktree remove` stopped partway, so Git may no
longer register the checkout: the repositories stay in the retained directory, and once nothing
left in the administrative directory is wanted, remove it by hand and rerun. Moving the
repositories back removes the owner file, and the directory recovery made to keep them once
nothing else is in it. Once the registration is removed, wrkslots never removes a retained
directory: inspect it and delete it yourself once nothing in it is wanted.

To plan or recover many such rows, name each exact row as `SLOT=GENERATION=SHA256`, with the
generation and `record_sha256` from the same audit:

```sh
wrkslots recover-absent-agent-rows --row example-a=3=SHA256 --row example-b=1=SHA256
wrkslots recover-absent-agent-rows --input /path/to/rows.txt --apply \
  --coordinator-authorized --coordinator-pid "$COORDINATOR_PID"
```

The input file holds one row per line; blank lines and lines starting with `#` are ignored, and
`--row` may be combined with it. A batch accepts at most 128 distinct slots, all on this project's
machine. Each row goes through `recover-absent-agent-row` unchanged, with the same authority,
journal, and proofs, in its own registry-lock hold; nothing is shared between rows. The lock is
released between rows, followed by a 0.25-second pause, and each row waits up to 30 seconds for the
lock, or for `--wait-lock` seconds when that is given. On a busy machine one row's plan takes 5 to
20 seconds and its apply 20 to 40 seconds, all of it inside the lock and most of it the full-host
process and user-systemd censuses, which each apply runs three times.

A refused row is left in place and reported with its reason, and the remaining rows are still
attempted. Corrupt or interrupted registry state stops the batch, refuses the remaining rows, and
prints `RECOVERY REQUIRED`; a rerun of the same batch resumes an interrupted row's recovery and then
continues. The human output is one summary line,

```text
mode=apply requested=3 would_recover=0 would_resume=0 recovered=2 already_recovered=0 refused=1 seconds=71.4
```

followed by one `WOULD-RECOVER:`, `WOULD-RESUME:`, `RECOVERED:`, `ALREADY-RECOVERED:`, or
`REFUSED:` line per row, each followed by that row's single-row output indented by two spaces;
`--format json` prints the same content as one object. The two `WOULD-` outcomes appear only
without `--apply`: `WOULD-RESUME:` names the row whose interrupted recovery an `--apply` run would
finish first. Exit status is 0 only when no row was refused: without `--apply` every row would be
recovered or resumed or was already recovered, and with `--apply` every row was recovered or
already recovered. It is 1 when any row was refused, and 3 when the whole command was refused,
for example for a malformed or repeated row.

The local branch is separate evidence, not the salvage authority. It may be absent or may directly
name the recorded commit, an ancestor, a descendant, or a divergent commit. Recovery records that
exact state, issues no source-repository command targeting the branch for mutation, and requires the
same state immediately before and after registration reconciliation. Only the recorded slot HEAD is
given a rescue ref; a distinct local branch tip is left in place without a separate rescue ref. The
branch witness expires after the registration removal is durably journaled, so the archive tells the
operator to re-read every local branch rather than asserting its later state. Symbolic branch refs,
a rescue destination colliding with any recorded local branch, relative local remotes, and local
remotes whose Git common directory aliases any source repository in the row all refuse before the
journal or salvage push.

An unregistered agent worktree is recovered without assigning it an owner, task, or handoff. Supply
the exact path and the Git identities established during inspection:

```sh
wrkslots recover-ownerless-agent-worktree worktrees/slots/example \
  --repository repo --head COMMIT --branch agent/example --remote origin \
  --remote-url-sha256 SHA256 [--handoff-sha256 SHA256]
```

A worktree with a detached HEAD takes `--detached` instead of `--branch`. It is accepted only while
a branch of the recorded remote contains HEAD; that is checked against a fresh listing of the remote
before every destructive boundary, and a HEAD no remote branch contains refuses. Everything else is
judged as for a worktree on a branch.

Repeat with `--apply --coordinator-authorized --coordinator-pid "$COORDINATOR_PID"` only after the
plan agrees. The worktree must be one direct child of the managed agent root. A HANDOFF.md requires
the exact digest supplied after the coordinator reads it; the command rechecks it before every
destructive boundary and preserves it through the same remote salvage path. An unread or changed
handoff, any live process or user unit reference, a path or inode change, non-ordinary Git state, or
an ACTIVE/archive identity collision refuses. Tracked and ordinary untracked files outside
configured cache paths, and initialized nested repositories are committed to verified salvage refs
before the exact inode is fenced and removed. Any later participant can resume the journal with
ordinary `recover`.

The same proof path serves `remove` (#2947): `wrkslots remove <slot> --remote-proof FILE`
(repeatable, one proof per remote URL the slot needs) replaces the removal's own remote
listings when the removing process has no egress to the remote. Containment and landed
ancestry are still proven against the checkouts' own objects and the proof's listed tips;
a remote no proof covers refuses by name; salvage pushes refuse under a proof (local
bundles still work); stale proofs (over 600 seconds) refuse before any write. Produce
proofs where egress works with `wrkslots capture-remote-proof`. A proof file is
caller-supplied evidence: its provenance (captured from the real remote, for the
checkout's own remote URL, inside the freshness window) is the caller's
responsibility, and a forged proof can only misstate what the remote holds --
loss stays bounded because unproven work still salvages locally and every
containment judgement runs against the checkout's own objects. The option does not
apply to validation removal (`--validate-complete`), which still fetches.

The journal names the worktree by device, inode and file handle. These name the same directory
from every mount namespace, so a journal written inside a sandbox can be resumed from the host.
Journals written before that (device, inode, mount ID) resume on their device and inode, and are
upgraded once the worktree's Git facts are proven again. Before `--apply` writes the journal, it
reads every remote that salvage will need. A missing credential helper or an unreachable remote
therefore refuses with nothing recorded. The `--apply` commands for ownerless worktrees, clones
and caches accept the same host-context handoff that `remove` and `recover` accept.

A journal that never acted can be set aside without resuming it. That means it is still in phase
`prepared`, has no salvage receipt, has no fenced path, and its worktree has the same device and
inode or is gone. Add `--abandon-prepared` to the same command line as the `--apply` that wrote
the journal. The dry run prints the journal's `journal_sha256`. Then run it again with
`--apply --coordinator-authorized --coordinator-pid "$COORDINATOR_PID" --journal-sha256 SHA256
[--reason TEXT]`. The journal moves into the control directory's `quarantine/` folder, an
`operation-quarantined` event records it, and the worktree stays where it is. Any other shape is
refused, because that journal has acted and must be resumed.

### Ownerless standalone clones

A leaked directory may hold its own Git directory instead of being a linked worktree of a source
repository: a standalone clone, a directory holding several checkouts, or a bare repository.
`recover-ownerless-agent-worktree` refuses those because the repository is inside the removal
target. Deleting such a directory deletes every ref and object in it, so its proof is stricter and
nothing is salvaged from a dirty tree:

- every checkout inside (the clone's own, nested clones, submodules and linked worktrees) must have a
  clean index and working tree, with no unfinished Git operation and no assume-unchanged or
  skip-worktree entries; an untracked nested repository is judged on its own. A file hidden only
  by `.git/info/exclude` or an excludes file counts as untracked, because those are local settings;
  a file hidden by a tracked `.gitignore` outside `cache_globs` is listed by the dry run and is
  deleted only with `--discard-ignored`. A linked worktree whose directory is gone still has its
  HEAD and per-worktree refs inventoried, and anything staged in its index refuses, as does
  anything staged in the index of a Git directory with no working tree. Status runs with the
  clone's `core.fsmonitor`, `core.untrackedCache`, `core.ignoreStat` and `core.ignoreCase` (among
  others) overridden, so its own configuration cannot hide a change. Every file the walk finds in
  a checkout must also be one Git reports, tracked or untracked; a file Git cannot see, such as one
  inside a gitlink directory without `.git`, refuses. Worktrees kept inside a Git directory (a bare
  repository with worktrees) are checkouts like any other, and every worktree a Git directory
  registers inside the clone must be found as one. A tracked file under `cache_globs` refuses, as
  it does for every other removal. Inside each Git directory, every entry must be shaped like
  Git's own, by name and type: an unknown top-level entry, anything in the object store that is not
  a loose object (with a zlib header), pack-family file, commit-graph or index, anything under
  `modules/` that is not a module repository, a non-empty `branches/`, `remotes/` or `lfs/`, a lock
  file, a ref file Git silently skips (a dot-file or `*.lock` under `refs/`, which is what a ref
  update killed partway leaves, or a ref outside the per-worktree namespaces in a linked worktree's
  `refs/`), and an unknown entry of a linked worktree's directory refuse, as do a configured content
  filter (in the repository's or a linked worktree's configuration)
 (`filter.*.clean` or `filter.*.process`, which can make an edited file look clean);
- nothing may lie outside a checkout or Git directory, except a handoff;
- no Git directory may use grafts, shallow history or replacement refs, and no worktree a Git
  directory inside registers may exist outside the directory;
- no process may use the directory. lsof diagnostics that the worktree commands attribute to
  unrelated paths count as indeterminate here and refuse, with one exception: lsof's
  `can't stat() FSTYPE file system POINT` warning (and its `Output information may be
  incomplete.` trailer and an `assuming dev=DEV for POINT` note whose DEV is the device the mount
  table gives that mount) is tolerated when the mount table lists a FSTYPE mount at POINT;
  POINT is not the directory, an ancestor or a descendant of it, either by path or under
  another name (no directory above POINT is, by device and inode, the directory or one of its
  ancestors such that POINT is the directory, above it or below it, as a bind mount would make
  it); no mount at POINT shares the device of the directory or of the mount holding it, nor that
  mount's type and source; and none is an overlay or union file system or has a source naming a
  related path. lsof matches open files by device and inode, so a mount it cannot stat hides
  only files on that mount, which those checks show are not the directory's. Each tolerated
  mount is printed as a `NOTE lsof could not stat ...` line;
- every handoff (a `HANDOFF*` file outside a checkout, untracked or ignored inside one, or a
  wrkslots handoff sidecar for the slot name) must be read and its SHA-256 supplied;
- every ref (every namespace, including `refs/remotes/*`), HEAD, `ORIG_HEAD`, `refs/stash` entry,
  worktree HEAD and per-worktree ref of every Git directory inside must be reachable from the remote named
  for that Git directory. A commit counts as reachable when a commit the remote advertises reaches
  it; an annotated tag, tree or blob only when the remote advertises that exact object. Each object
  that is not reachable is pushed, in one atomic push per Git directory that refuses to replace any
  ref, to `refs/rescue/<slot>-<UTC date>`, then `-2`, `-3` and so on, skipping names the remote
  already has, and every ref is read back before anything is fenced.

Each Git directory is keyed by its path relative to the directory: `.git` for a clone,
`.git/modules/NAME` for a submodule, `sub/.git` for a nested clone. Name the remote for each one
with `--remote-url KEY=URL`. The configured `origin` is not trusted: a leaked clone's `origin` is
often another leaked slot. A remote that advertises no commit the Git directory holds refuses, so a
mistyped URL cannot receive a whole history. A local remote must be an absolute path outside every
managed slot root (another slot is not durable storage), must not be shallow or a partial clone,
and its Git directory and every object directory it borrows through alternates must lie outside
the clone and the slot roots; a remote that stored its objects in the clone, or lacked the history
its refs name, would report everything reachable and lose it. Repositories
that borrow objects from the clone through alternates are searched for, to a bounded depth, in
the slot roots and the project root; one found refuses.

```sh
wrkslots recover-ownerless-agent-clone worktrees/slots/old-clone \
  --remote-url .git=https://github.com/example/product [--handoff-sha256 SHA256 ...]
```

The dry run changes nothing. It prints every Git directory with its configured remotes, every ref
with `reachable` or the rescue ref it would get, every handoff, every blocker, an inventory digest,
and the exact apply command. Apply repeats every check, refuses unless the inventory still has the
reviewed digest, and is journaled:

```sh
wrkslots recover-ownerless-agent-clone worktrees/slots/old-clone \
  --remote-url .git=https://github.com/example/product \
  --inventory-sha256 DIGEST --apply --coordinator-authorized --coordinator-pid "$COORDINATOR_PID"
```

After the rescue push it lists the remote again and requires that nothing is unreachable, copies
each in-tree handoff beside the registry as `HANDOFF-OWNERLESS-CLONE-RETIRED.*.md`, renames the
directory to a fence, compares a fingerprint of the whole tree (object stores aside) with the one
taken before the rename, repeats the process census, and only then deletes it. A failed check after
the rename restores the directory to its path. The `ownerless-agent-clone-removed` event is the
archive record: every ref with its object and `reachable-from-remote`, the rescue ref this run
pushed for it, `kept-by:<ref>` when only an existing `refs/rescue/*` or `refs/salvage/*` ref names
it, or `reachable-only-via-rescue-or-salvage-refs`. Apply runs the process census and lists every remote before it writes its journal. A
refusal after that, while the directory is still (or again) at its own path, retires the journal
with an `ownerless-agent-clone-abandoned` event naming any rescue ref already pushed, so a removal
that will not happen does not block other mutations; run the dry run again before another apply. A
run that dies resumes with the same command or with `recover`; one that died after the fence but
before deletion began moves the directory back and proves everything again. A dry run is not
stopped by another operation's journal, but notes it, because apply refuses while any journal is
outstanding.

Not preserved: reflogs other than `refs/stash`, objects no ref names, a Git directory's `config`,
`logs/`, `info/`, `hooks/` (the dry run names custom hooks), `rr-cache/` and message files
(including those of linked worktrees), untracked files under `cache_globs`, and, with
`--discard-ignored`, the gitignored files the dry run listed. Tracked files with the `ident`
attribute refuse, because an edit inside `$Id$` can read as clean.

The `worktrees/slots/ignored` path is not an agent worktree. Only when it contains the command's
one exact supported cache hierarchy can it be relocated intact outside the managed slot root:

```sh
wrkslots recover-ownerless-agent-cache
wrkslots recover-ownerless-agent-cache --apply --coordinator-authorized \
  --coordinator-pid "$COORDINATOR_PID"
```

This command accepts no arbitrary path, refuses symlinks, mounts, `.git`, `HANDOFF.md`, unexpected
top-level content, live use, or an occupied destination, and journals the same-inode relocation.

## Eden slots

A slot can hold one EdenFS checkout instead of Git worktrees
(`create --eden NAME=BACKING`). The mount lands outside the project
checkout, at `<eden_mount_root>/<slot-type>/<slot>`, with the daemon
state at `<slot>/.eden-state` — a private `--config-dir`, so every
Eden slot gets its own `edenfs` daemon and never registers with the
user's default daemon. The slot's record names the mount (an absolute
path); its records, locks, journals and `.eden-state` stay in the
slot directory. Eden mounts must stay outside any other working
tree: discovery from inside a mount can walk past its `.hg` symlink
to an outer repository, which is why the mount no longer lives under
the project's worktrees or validate directories.

A checkout whose root holds `.buckconfig` is a buck2 project: create
writes `<mount>/.bucksettings.local.toml` with `[resource_control]
status = "off"`, so the buck2 daemon inherits the slot's cgroup
slice instead of spawning in buck2's own `buck2.slice`, and the
slot's CPU and memory caps hold for the daemon and its actions. The
file is checkout-local (never checked in) and dies with the slot;
checkouts without `.buckconfig` get no file.

Register one with an isolated project (its own `.wrkslots.yml`, its
own worktrees root, never another team's registry):

```bash
wrkslots init <project> --worktrees-dir worktrees/slots \
    --liveness-command <probe>
# in <project>/.wrkslots.yml, under configuration:
#   eden_host_cap: 10        # see the cap note below
#   eden_mount_root: /home/<you>/local/eden-mounts   # host-local, outside the project
wrkslots --project-root <project> create <slot> --slot-type agent \
    --coordinator-authorized --coordinator-pid <coordinator-pid> \
    --owner-pid <owner-pid> --agent <agent> --task <task> \
    --purpose <text> --representation worktree \
    --eden main=<backing-repo>
wrkslots --project-root <project> status   # eden: outer=N cap=C
eden --config-dir <slot>/.eden-state list
eden --config-dir <slot>/.eden-state info <eden_mount_root>/agent/<slot>
```

`configuration.eden_mount_root` is an absolute, host-local directory;
a value inside the project checkout refuses at load. When the key is
absent, a per-host default under the user's local directory is
derived (keyed by machine and project), so two projects on one host
never share a mount namespace.

With `configuration.eden_in_image_mounts: true` (requires
`worktrees_image`), mounts live inside the worktrees image instead:
the mount root derives under the image mount directory
(`.slots-image/eden-mounts`), and every create proves Sapling
discovery from the host namespace in both forms (`sl -R <mount> root`
and `sl --cwd <mount> root`) before recording the slot. An ancestor
repository that discovery would escape to refuses the create by name
and rolls it back clean (daemon stopped, storage removed, nothing
recorded); the ancestor scan and proof are recorded in the slot's
`.eden-state/wrkslots-discovery.json`. Doctor reports an in-image
discovery mismatch as an ERROR finding, and `restart-slot-daemons`
refuses such a slot without starting its daemon. Redirections bind
their targets (host-verified private) with a recorded symlink
fallback; the forms live in `.eden-state/wrkslots-redirections.json`
and teardown unbinds them. The `buck-out` redirection targets the
slot's scratch buck-out root (`<build-cache-root>/buck-out`, beside
`cargo`), so buck-out dies with the slot's build-cache root;
`clean-caches` reports `cargo_bytes` and `buck_out_bytes` separately.
`configuration.eden_mount_protocol: nfs` mounts new slots over
Eden's NFS protocol (per-slot `edenfs.rc`, verified against the host
mount table); the default stays FUSE.

With `configuration.eden_in_image_mounts: true` (requires
`worktrees_image`), mounts live inside the worktrees image instead:
the mount root derives under the image mount directory
(`.slots-image/eden-mounts`), and every create proves Sapling
discovery from the host namespace in both forms (`sl -R <mount> root`
and `sl --cwd <mount> root`) before recording the slot. An ancestor
repository that discovery would escape to refuses the create by name
and rolls it back clean (daemon stopped, storage removed, nothing
recorded); the ancestor scan and proof are recorded in the slot's
`.eden-state/wrkslots-discovery.json`. Doctor reports an in-image
discovery mismatch as an ERROR finding, and `restart-slot-daemons`
refuses such a slot without starting its daemon. Redirections bind
their targets (host-verified private) with a recorded symlink
fallback; the forms live in `.eden-state/wrkslots-redirections.json`
and teardown unbinds them. The `buck-out` redirection targets the
slot's scratch buck-out root (`<build-cache-root>/buck-out`, beside
`cargo`), so buck-out dies with the slot's build-cache root;
`clean-caches` reports `cargo_bytes` and `buck_out_bytes` separately.
`configuration.eden_mount_protocol: nfs` mounts new slots over
Eden's NFS protocol (per-slot `edenfs.rc`, verified against the host
mount table); the default stays FUSE.

The coordinator PID must be live for the whole create-to-remove
sequence; a PID read from a short-lived shell is dead by the next
command. Run the sequence under one long-lived coordinator process
(or one script whose `$$` is the coordinator), and record that in
the run book.

The host cap counts only OUTER Eden checkouts (checkouts inside a
worktrees image are bounded by the image instead). It is
`configuration.eden_host_cap` (default 3, minimum 1; count a large
number as unlimited), and it judges the measured host rather than
wrkslots' own slots: the census reads the kernel mount table, so a
checkout cloned by hand outside wrkslots holds the cap exactly as a
slot does. Bind copies of one checkout count once, and the daemons
wrkslots manages (each slot's own `.eden-state` dir, in any project
on the host) add the NFS slots and configured-but-unmounted
checkouts a mount table can't show. The census never runs eden
against the user's default instance, nor reads its files; unmanaged
state dirs are named in `unmanaged_state_dirs` while their mounts
count through the table. The census fails closed when a managed
daemon can't be queried, when the host table can't be read, and
inside a slot's box, whose private table would undercount by
construction: a create refuses, while status and doctor report the
error in the `eden` object instead of inventing a count.
Two blind spots remain by design. An unmanaged checkout that's
unmounted, as everything is right after a reboot, stays invisible
until its daemon remounts it, and an unmanaged NFS checkout stays
invisible while it's mounted, because its table row carries no Eden
marker; seeing either would mean reading that instance's files or
guessing at another tool's NFS mount. The `eden` status object no
longer reports a `default_instance_reserve`, since there's no reserve
left to report.

Restarting dead slot daemons (`wrkslots eden restart-slot-daemons`)
is a coordinator/restore action, not a lane-shell one. Health is
proven against the daemon itself: its socket must accept a
connection and the mount must answer from the host namespace, so a
stopped daemon reads unhealthy even though its on-disk config still
answers. Dead daemons are started only through the user manager
(the slot's own `edenfs@` unit), which puts the mount in the host
namespace; a lane already running in a box must then be restarted
to see it. A dry run reports `would-restart` without contacting
the manager, so its `already-healthy` skips the host-namespace
mount read and is a socket-level judgement only. A daemon already
served by a hand-made unit, a live daemon whose mount does not
read, an `edenfs@` unit that is active while its daemon does not
answer, a missing `edenfs@` unit, or an unreachable user manager
refuses that slot and starts nothing.

JSON rows stream in processing order (refused unknown-slot rows
first, then slots in sorted order); a hard failure mid-run can
leave a partial JSON document, from which restore salvages the
finished rows.

Two configuration keys tune this (both absent by default):
`eden_hand_unit_patterns` lists unit-name patterns with one
`{slot}` placeholder for per-slot daemons started by hand outside
wrkslots (empty: no hand-made unit is consulted), and
`eden_probe_slice` names the slice for the host-namespace probe
service (absent: the user manager's default slice). Host-specific
values belong in the host's own configuration, never in the tool.

With a worktrees image, `configuration.worktrees_image.eden_backing_repo`
names the in-image backing repositories `create --eden` may clone
from, each under `<image mount>/.eden-backing/`: one plain name, a
list of names, or a map of name to relative path suffix. `create
--eden NAME=<name>` selects one by its configured name (or resolved
in-image path); anything else refuses and lists the configured
entries. Seed each with `wrkslots worktrees-image seed-eden-backing
--name <name>`, which lazily clones the host backing's remote
upstream and fetches into an in-image cache. The list and map forms
need every wrkslots reader on the host to include the multi-backing
change: an older reader refuses a non-string `eden_backing_repo`
value, so upgrade all readers before using them.

Clones live at the mount under `eden_mount_root`;
measure the disk with `df` on that filesystem, never with `du` or
`find` over the mount (walking a mount fetches the whole repository
and the daemon escapes caller scopes). A large backing repo needs
its own disk and authentication budget, decided before cloning;
a small local Sapling repo is enough to exercise the path.

Finish accounting for an Eden checkout counts only that
checkout's own Sapling drafts. All Eden checkouts on a host can
share one backing store, in which `draft()` names every lane's
drafts; wrkslots therefore records each checkout's draft stack
(the draft ancestors of its working-copy parent) in a ledger
under the slot's `.eden-state/wrkslots-drafts/` at create,
heartbeat, write-handoff and finish, and accounts only those
nodes and their rewrites (each capture is serialised by a
`<checkout>.json.lock` file beside the ledger). A stack the
slot built and then left between captures is caught at finish
as an unjudged candidate: drafts outside the stack and ledger
(hidden included) that no slot's ledger records refuse finish
until an operator judges them; drafts another slot recorded
are marked with that slot, obsolete predecessors of the stack
or of recorded drafts never list, and the creation date only
marks a candidate as possibly this slot's or predating it
(commit dates can be backdated, so dates never filter a
candidate out). A failed capture is
recorded in the ledger and is cleared only by an explicit
capture-drafts judgement, never by a later successful capture.
A draft that
became public counts landed even without a Differential
Revision; a ledger draft that is now hidden stays unaccounted
and finish names its newest hidden successor and the ledger
node to judge (never `sl unhide` a draft you have not proven
is yours: unhide changes the shared store for every slot).
A node the store no longer knows
is reported, never fatal: every ledger-node query wraps its
hashes in `present()`, so an unknown node (another backing
repo, a pruned entry) yields nothing instead of aborting, and
the repair `wrkslots capture-drafts <slot>
--rebuild` re-runs the candidate judgement below from
scratch: every recorded node must be re-included or
explicitly disowned (a recorded node that became public is
carried out as landed), and a corrupt ledger is
repaired only with `--acknowledge-unreadable-ledger`, which
carries nothing automatically.

A slot created before this accounting has no ledger, and for
it the window is wider: everything off the working copy's
current stack at the first capture. Finish therefore refuses
it, naming `wrkslots capture-drafts <slot>` (owner or
coordinator only). That first capture lists every shared-store
draft outside the current stack, of every date, with its
author and date, marking recorded, successor and hidden
drafts, and writes nothing until the operator judges
each one: `--include NODE` for this slot's (repeatable),
`--disown NODE` for each that is not (or `--disown-from FILE`
with one node per line), or
`--none-of-these-are-mine` to declare the unrecorded drafts
of a list an earlier capture already showed (the
shown list is remembered in a `<checkout>.listing.json`
marker beside the ledger; recorded, successor, and
recorded-by-another-slot drafts always need their own
per-node judgement (`--disown-from FILE` is the bulk form),
and drafts created
since the last listing simply list again) —
each declaration is recorded in the ledger per node, with
who declared it and when. An explicitly named recorded draft
may be disowned even when hidden: that is the remedy for a
ledger polluted with another checkout's drafts, and it
changes only attribution, never the store.

Drafts of another checkout are not this slot's unaccounted
work merely for sharing the store, and `--discard-unaccounted`
never discards an Eden draft (it applies to Git checkouts
only). One exception is labelled at finish: if this checkout
stacked, rebased or moved onto another checkout's draft, that
draft is in this ledger as an ancestor; finish labels it
"ancestor not authored by this checkout", still refuses on
it, and `--discard-unaccounted` will not discard it — rebase
off it, or let its own slot land it.

Wrkslots judges and records an Eden checkout by the
`working_copy_parent` that `eden info` reports, because that's
Sapling's `.` while `checked_out_revision` can stay at the base
the daemon checked out (#3372 eden-salvage-working-copy-parent).
A daemon that doesn't report the parent falls back to the
checked-out revision, and one that reports it as anything but a
node refuses, since falling back there would judge a revision
that may lag the working copy. The current position still decides
what's owned: a working copy in the middle of a rebased stack
salvages the drafts under it, while a tip above it that no capture
saw takes custody in the receipt and stays in the backing. A
rewritten draft reads `bundle-only` there too, because amending or
rebasing leaves extras in the commit that `sl export --git` doesn't
carry, so no patch can reproduce its node; the bundle beside the
patch carries the exact commit, and verification reads the extras
from that bundle rather than from a checkout that may be gone.

Retirement is `wrkslots remove <slot> --coordinator-pid <pid>
--expected-generation N` (there is no `retire` verb;
`retire-pending` only batches `remove`). Eden salvage runs on
one path only: a coordinator-authorized dead-owner removal
(`--coordinator-authorized` with the exact owner generation
proven dead, its heartbeat TTL expired, and registered liveness
dead or an attested-stop / never-started substitution). On that
path, remove first salvages Sapling work lock-free — working-copy
files copied byte for byte (symlinks by target; each modified,
removed or missing tracked path also keeps its parent version's
bytes under `parent/`, with parent sizes and kinds read in
batches of changed paths and only the content staying one
streamed call a path, never a listing of the revision, so a
missing file is preserved and not merely named), a
draft bundle of the ledger's unaccounted and trailer-only open drafts
(landed drafts get no bundle; a trailer does not prove the
current node was pushed) against those
drafts' maximal public ancestors with a per-commit patch for
each salvaged non-merge draft, and a working-copy patch — then
read-back verifies the archive (every working-copy and parent
file re-hashed, the bundle proved from its own bytes with every
revision it carries hashed to its node and its exact node set
and draft parents checked, patches imported exactly without a
working copy in a store-isolated scratch where there's a patch
to import and the chain is importable; a draft or working-copy
patch whose import proof is unavailable is recorded per item in
the receipt and downgrades its result to `verified-downgraded`,
never plain `verified`) under
`<archive-root>/wrkslots-salvage/<machine>/<slot>/<generation>/<checkout>-eden-<digest>/`
with a `receipt.json` naming the coordinator, the basis and
the verification result. Cache-glob and unchanged provisioned
paths are excluded and counted in the receipt; `HANDOFF*`
entries refuse before anything is copied. An archive written
before parent bytes existed counts as an older filenode archive
only when it carries a parent filenode for every changed tracked
path, modified paths included even though the old code could
leave one out, because otherwise a new archive with its parent
records deleted could pass as an old one. That doesn't lose
anything while the checkout is still mounted, since salvage
treats such an archive as no proof and rewrites it, but a gone
or not-mounted checkout refuses on it rather than tearing down
on a parent version neither shape proved.

The bundle is drafts against held bases, not a self-contained
repository, and verification prices itself that way (#3500
eden-salvage-narrow-verification). Restoring it needs a Sapling
repository holding the bases the receipt names, because the
bundle carries the drafts and the trees and file revisions
Sapling wrote for them and never the public ancestry behind
those nodes. The old read-back seeded a scratch with the bases
and their whole ancestry to check that, which on a large lazy
repository spent the whole pool moving public history while the
drafts bundles themselves took seconds, so the reader now
reconstructs every commit, file and tree revision in the bundle
and hashes each one to its node, and then checks what the drafts
name rather than only what arrived. That second reading matters
because Sapling unbundles the damaged shapes cleanly and stands
them as drafts while their files abort on read, so it's worth
saying exactly which entries it covers. Each changed path is
walked through trees the bundle carries, and a standing file has
to name a carried revision or one a carried parent held. A
merge's root has to stand here however few files the merge
names, which is the case the changed paths can't see: a
conflict-free merge with one public parent names none, tree
nodes hash their parents so its root stands with nobody else,
and a merge-only bundle with its treegroup dropped would
otherwise verify with no trees at all. Where every parent's
manifest stands in the bundle, the entries are compared with the
parents' too, and an entry no parent held has to be carried. An
empty single-parent commit needs no tree of its own, because it
points at its parent's manifest. The reader takes changegroup
version 02 and 03 alike, since which one Sapling writes is the
repository's business and a large lazy repository wrote 03 for
every bundle it retained; the version adds storage flags to each
revision and an empty chunk between the manifests and the files,
and a revision whose flags say its text is censored, an ellipsis
or a pointer to content stored elsewhere refuses by name, as do
directory manifests inside the changegroup and any other version.

Two limits stay with that proof, and the receipt names them
rather than calling the bundle a closure down to the bases. A
subtree below a merge's root isn't proved where a parent stands
with the bases. An absent one reads the same whether it's that
parent's own, which a repository holding the bases can fetch and
an honest merge-only bundle doesn't carry, or a new combination
of both parents' changes in one directory, which a conflict-free
merge makes without naming a file; untouched entries keep
pointing at the bases in the same way. A mode change against a
public base is the other place the bytes run out, since Sapling
writes no file revision for an executable bit and a missing file
group leaves the same bytes. The draft's own patch -- or a scoped
diff in the source for an ancestor with no patch, with an empty
diff against one parent of a merge counting the same way -- has
to show only the mode changed, and a path neither can place fails
the proof by name. That evidence places the content and the
mode, not the file node. A forced copy of an identical file
beside a chmod writes a new revision carrying copy metadata and
still exports and diffs as three mode lines, so a bundle that
lost that revision verifies on the same evidence as an honest
chmod; the content is the parent's and the tree records its mode,
and `import --exact` catches a draft Sapling will import, but a
bundle-only draft keeps the limit. The receipt records these
paths as `bundle_mode_only_files`, and that row is a record
rather than evidence: a re-verification once the checkout and
the backing are both gone can't place an intermediate ancestor's
chmod from it, and the failure names the path instead. Phase is
another thing those bytes don't carry, since Sapling writes no
phase part into these bundles; the
recorded draft phase is judged as recorded, and where a lazy
scratch stands Sapling itself confirms the drafts read back as
drafts. That scratch is a lazy no-update clone of the backing's
remote upstream where one stands, with the bundle unbundled into
it and its draft set read with auto-pull off, so a hash lookup
can't fetch a draft the archive was supposed to carry. A
selective clone doesn't promise the bases, so a base the scratch
doesn't hold is pulled by name first; the ordinary clone already
holds them and keeps its calls. A backing
with no remote keeps a local clone whose sharing is proven off.
Nothing checks a tree out in either: draft patches import with
`--exact --bypass`, and the working-copy patch rides a
synthesized header at the source revision, with scoped reads
comparing the commit Sapling made. Those reads are judged on
their stderr beside their code, because an absent path, a bad
revision and a tree fetch that never landed can all leave an
empty answer, and only the first is a removal; the one line that
isn't an absence is Sapling's warning that a requested name like
`a[1].txt` looks like a glob, since that read answered perfectly
and a bracketed filename shouldn't fail a working copy. A draft whose
patch carries a diff trailer Sapling won't let an agent import
reads `bundle-only` by name. The guard fires before Sapling
judges the patch, so no import check ever sees a trailer draft;
what the bundle's bytes prove, limits included, and the patch's
re-hashed sha256 are what carry it, and the receipt says so
instead of claiming more. A timed-out data call names its
kind, the owned draft and bundle-node counts, the bases, the
sizes involved and the host load, so a refusal says which call
spent the pool without anybody opening staging.

Only the ledger is work this slot provably owns, and only the
ledger feeds draft classification, the bundle and the exports.
The bundle's contents run wider than its input, since a bundle
carries intermediate draft ancestors down to the public bases,
so a custody draft can ride in one as an ancestor of a ledger
draft — an owned merge's foreign parents are in the bundle and
in custody at once — while the exports still come from the
ledger alone. The unrecorded candidates after draft attribution
— a stack this slot abandoned between captures, but just
as readily a sibling's amended versions and hidden predecessors,
a removed slot's leftovers, or anything committed directly in
the backing, since siblings mark exact nodes and dates never
filter — go into the receipt's `unjudged_custody` list instead:
the backing repository, then one row a candidate with its node,
author, date and subject. That's a custody record rather than a
copy, because `eden remove` doesn't destroy those drafts.
Removal takes the mount, the per-slot daemon and the slot's
state, while the backing is shared storage outside the slot, so
the drafts stay readable from the backing or any sibling
checkout and what's actually lost is the context the receipt now
keeps. A draft a sibling's ledger records isn't custody, since
that slot is still its judge, and a disowned draft stays
disowned. A recorded capture failure doesn't refuse salvage
either, because the census covers the unrecorded candidates,
hidden ones included, so a stack the failed capture never
recorded still takes custody. It isn't unfiltered, though: the
census accounts for the ledger's and the stack's successors and
predecessors and a disowned draft's predecessors before it
lists anything, so rewrite relatives of recorded drafts stay
accounted, and a hidden predecessor is in neither custody nor
the bundle. This is what makes a clean
checkout in a busy store removable at all: the removal that
found it enumerated 859 drafts for a review slot at its recorded
head and spent Sapling's whole call cap writing an 885 MB
partial patch for a merge older than the slot, and no pool number
fixes a census that wide.

Custody alone still counts as needing salvage, since the receipt
is the point, so that checkout takes the gated path and its
archive is a receipt and nothing else — no export, no bundle, and
no clone, because the read-back only clones where a non-merge
draft patch or a working-copy patch needs proving in one. A
merge this slot does own isn't exported either. `sl export --git`
diffs a merge against its first parent, so its patch carries the
second branch plus however far the two bases drifted, while
verification only ever re-hashed that file; a header record
naming the node, its parents and the bundle as the carrier keeps
the receipt's shape and the same `bundle-only` proof level, for
this reader and an older one alike. The custody list sits
outside the manifest digest for a similar reason: the digest
binds what this checkout holds, while custody reads the shared
store at one moment, so a sibling committing during a removal
can't invalidate a proof that already stands, and reuse keeps
the archive's own snapshot instead of re-exporting this slot's
work over a draft that isn't its. That snapshot binds only while
a proof stands: a list edited or deleted while a proof stands
in memory fails the re-check by name, but a well-formed list
edited between attempts is the snapshot reuse adopts, since
nobody can tell it from a store a sibling moved and comparing
custody against a fresh census would let sibling activity
invalidate that proof. The one shape reuse won't adopt is a
hollow archive, a custody-only receipt with its custody emptied
or deleted and so with no files, no drafts and no custody at its
recorded head, because no version wrote that — an older archive
always had files, drafts or a moved revision. Verification
fails it by name and salvage rewrites it from the current census
while the checkout is still mounted, as it does a malformed
list; a gone or not-mounted checkout refuses on it, since no
working copy stands to census again. An orphan appearing after a
clean census is the other side of that choice. No proof stands
there and no salvage runs in the finish, so the removal refuses
and the rerun records the custody before the locks. Whoever
judges a custody draft later reads it from the backing the
receipt names, which is also the limit to know about: nothing yet
refuses to delete or reseed a backing while custody receipts
name unjudged drafts in it, so don't tear one down on the
assumption that wrkslots checked.

Ordinary Eden removal then defers its finish, so the slow
proof doesn't run under the registry's mutation locks. The
locked phase judges the registry -- this slot's record and
generation, the configuration and the journal, and the
admission removal already requires -- writes the finish
journal, and takes the deletion flock inside that same lock
scope, so no window exists where a remover is live but
unflocked and a concurrent `recover` reports busy instead
of finishing the same slot. On a deferred removal no
Sapling or Eden call runs under the locks. That isn't
registry work alone, though: the caller's process-use
check can still run an unbounded `lsof +D` on routes
without batch evidence, other repositories' Git worktree
calls stay beside it, and admission makes a bounded
liveness call, so a stuck `lsof` can still delay the locked
phase in a way the Eden budget below doesn't govern.

With the locks released, the finish proves the checkout
afresh immediately before `eden remove`, because Eden
has no fence and the checkout stays live and mutable
throughout. It re-probes mount state rather than trusting
the pre-lock reading, enumerates an agent checkout in
full and reads a salvaged archive back in full, and runs
the clean agent's handoff judgements and process-use
check there; a validate checkout gets a clean check
pinned to the journaled head. Redirect and `du` probes,
the peer unmount, the `removing` journal write, Eden's
removal sequence and storage teardown follow in that
order, and completion re-takes the locks only to compare
this slot's record and record the result against the
current tip. Salvage that cannot complete, or a checkout
that changes after salvage, refuses and keeps everything;
rerun remove so the new state is salvaged. On a deferred
removal, a fresh agent checkout that wasn't mounted
before the locks refuses in the locked phase, before any journal, even beside a
salvaged sibling in a multi-checkout record -- nobody
enumerated its working copy, and it may have been
remounted and dirtied meanwhile -- so remount it or
repair its daemon and rerun. That strictness reaches the
deferred routes only. The inline branch still accepts a
not-mounted agent checkout, and a salvaged sibling skips
the handoff tail that would otherwise refuse it, so an
inline record with two Eden checkouts can delete exactly
the shape a deferred removal refuses. Real records hold
one Eden checkout, which is why the gap is a stated limit
rather than a live route, but it isn't covered by the
refusal above. Removal journals a checkout
as `removing` before Eden takes it, cleans only the
slot's proven derived redirections after its daemon
stops, and judges what is present then. A validate
checkout that Eden already removed — mount absent and
unlisted by the slot's own instance — finishes on an
ordinary retry even with no journal; an agent checkout
in that state finishes only under the journaled intent.

Not every route defers. Clean and salvaged agent
removals, plain validate, `--validate-complete` and serial
and grouped validate items defer where the pre-lock plan
reconciles with the record exactly. Recovery, a proof
manifest, a mixed Git-and-Eden row, a dirty or
down-daemon validate checkout, a direct finish and any
removal without a complete reconciled plan stay inline.
Their external proof calls draw on the locked proof pool
below, but that pool bounds calls rather than the lock hold:
wrkslots itself still hashes working-copy files through the
FUSE mount, walks provisioned and expanded directories,
re-hashes the salvage archive and builds its scratch proofs
there, and a hung daemon can hang a plain read under the
mutation locks on those routes. Deferral is what takes that
work out of the locks, and it doesn't reach them.
Recovery stays inline because one lock scope covers far
more than its finish, and an interrupted removal still
re-derives its proof from the archive and the recorded
basis events there, with a resume after `eden remove`
verifying the receipt standalone.

Every process-use check treats the slot's own Eden daemon the
same way, ordinary `remove --no-lock-budget` included. A process
whose command line proves it's this slot's daemon, its privhelper
included, is the process `eden remove` stops rather than a foreign
user, and a record under this slot's `.eden-state` -- the daemon's
log above all -- isn't a use on its own. Everything else a process
holds still refuses, so a checkout descriptor beside that log
keeps the slot, and it's the record the refusal names. Only a row
that's Eden throughout earns this, matching the batch census and
the `/proc` scan; a mixed Git-and-Eden row keeps their stricter
reading. Salvage reads Sapling just as literally: `-v` is
Sapling's global verbose flag, so a `pre-files` or `post-files`
hook announces itself on stdout around the `sl files -v -0`
records, and the parser strips exactly those whole lines where
Sapling puts them. A path may hold a newline and then spell a hook
line itself, so nothing inside a record is touched, and anything
else a hook prints still refuses the salvage by name.

One slot's removal shares three wall-time pools across
all its checkouts, and the Sapling, Eden, daemon-unit
`systemctl`, peer-unmount and host-table calls of its proof
and removal sequence draw on them. It gets
**900 seconds** of pre-destructive calls for enumeration,
salvage, verification, probes and the peer unmounts; those
unmounts charge this pool even though they do unmount the
FUSE peer copies of the mount, because they run before
the `removing` journal write and the pools are split by
that write, not by whether a call changed anything. A destructive reserve
of **300 seconds** for the removal sequence, untouched
until the `removing` journal write so a slow proof can't
starve `eden remove`; and **240 seconds** of locked
proof calls, which pre-destructive calls made under the
mutation locks charge beside their phase pool rather than
instead of it. The reserve isn't clipped by that proof pool,
because an inline or recovery proof with 0.1 seconds of it
left would otherwise start `eden remove` with 0.1 seconds,
while keeping 240 seconds as a total would leave the proof
only 60 once the remove keeps its own cap. External calls
under the locks can therefore reach the proof and destructive
pools together. A sequence whose reserve can't give its
first call -- `eden remove`, or `eden stop` where Eden already
took the checkout -- that call's whole cap refuses before the
checkout joins the journal, so a second checkout never starts
on the seconds a first sequence happened to leave. A
caller that wraps `wrkslots remove` in its own timeout
therefore needs well above twenty minutes per slot for
the Eden calls alone, since termination grace and
reaping can push the final call a little past its pool,
and it needs that allowance for each slot in a batch,
because every slot gets its own budget. File copying and
hashing -- the FUSE working-copy reads and the archive
re-hash above all -- waiting for locks, process censuses
and storage teardown sit outside the pools as well, so twenty
minutes doesn't make a caller safe; it's the floor the
Eden calls set. There's no flag to raise any of this,
because raising the bound back into a hang isn't a
remedy, and a real removal refusing on a healthy host is
exactly the evidence a follow-up would need to move a
number. The numbers come from the per-call caps below
and the shape of the sequence, not from timing a real
removal.

These pools are the only bound Eden *calls* answer to. The
in-process work beside them now answers to no time bound at
all: this process hashing through the FUSE mount, the archive
re-hash and the storage teardown's recursive deletes sit
outside the pools, as the paragraph above says, and the
exclusion below takes the item budget off them as well, which
is the honest consequence of that exclusion rather than a
bound of its own. A hung daemon can still hang a plain FUSE
read on the inline routes. The item budget an agent removal
carries -- 60 seconds before the salvage work it carries
scales it, up to 600 -- doesn't charge an Eden stretch on
either of its clocks, whether the stretch is the pre-lock
enumeration, the archive, a locked inline proof, the handoff
tail's draft accounting, or the removal sequence and teardown
themselves, and whether the time went to Sapling children or
to this process hashing through the FUSE mount. That matters
because the item clock starts before the pre-lock pass and
counts reaped children in full: a clean checkout that fits
its pools used to spend the budget many times over, and
removal then refused at the registered liveness command
without ever spawning it. The phase names the Eden pass while
it runs and gives the earlier phase back afterwards, so a
later refusal doesn't blame the stretch that can't have
spent anything. Admission and liveness, censuses and scans,
registry work and every Git command keep the item budget
exactly as they had it, mixed Git-and-Eden rows included.

Each call also gets the smallest of its own cap and what
its pools have left, so a hung call refuses by name. A plain
file read isn't a call, which is the inline limit above.
Every bounded external command on this removal path runs in
its own session, the peer unmounts and the redirection
unbind included, and a timeout terminates and reaps the
process group the caller can reach under a bound. What every
route gets is a bounded caller, which isn't the same as a
helper that's always gone. In a coordinator box the peer
unmount goes through `systemd-run --user --wait --pipe`, and
outside the host namespace the unbind does too; that command
is a transient service whose parent is the user manager, so
it isn't in the client's process group at all. A root
command under real `sudo` can likewise outlive the `sudo`
that started it. The group is reaped where the helper is in
it and the caller can signal it, while a privileged helper
may outlive the refusal. That's why nothing further runs
against the mount namespace in that removal: a peer unmount
timeout refuses the removal, and a timed-out redirection
`umount` stops the unbind there, with no mount-table
verification for that redirection and no attempt at the next
one. Supervision already tainted its scope for exactly this
case. An ordinary `umount` failure is a command that
finished, so the remaining redirections still get their
attempt, and a fresh host mount table judges the failure
itself. That table matters because the privileged `umount`
runs in the host namespace wherever wrkslots itself sits --
outside it the command becomes a user-manager service there
-- while an ordinary process's own table in a peer namespace
needn't hold the mount point at all. A mount point doesn't go
away when its bind does, and nothing removes it behind a
problem, so a retry after a partial unbind repeats a finished
`umount` and hears `not mounted`. A mount point the fresh
table proves absent is already unbound, while a bind the
host table still shows, or a host table that can't be read,
keeps the original problem. A successful `umount` gets the
same host table, since this process's own view couldn't show
a stacked copy the host still holds either. A timeout earns
no table read in its own attempt, since the helper may still
hold the namespace; the retry is where a helper that
eventually succeeded gets recognized. The read runs in a
killable child on every route -- through the user manager in
a coordinator box, and everywhere else supervised inside a
scope or in a bounded process group outside one -- rather
than reading `/proc/1` direct with no bound at all. On the
budgeted route it draws on the removal pools like any other external call. A pool
with nothing left before the read refuses by name and the
read never runs, but a read that spends what was left doesn't
refuse that way: outside supervision its timeout is just an
unreadable table, so behind a failed `umount` the original
problem stands, while behind a successful one there isn't an
original problem and the verification problem (`cannot verify
redirection unbind`) stands instead. Only the next external
call, if there is one, meets the spent pool. The same unbind
runs in a create rollback, where the umount keeps the
privileged command's own bound rather than
a removal budget and the table read takes its per-call cap,
and there any unbind problem ends the rollback before it
deletes anything. The redirection record lives
in the slot's `.eden-state` and it's the only record the
unbind reads, so keeping the storage is what lets a
`cleanup-failed` retry unbind the bind instead of later
reporting a rollback clean beside it. Before you rerun
remove or run `wrkslots recover`
after a privileged timeout, check that the helper has
finished, because the journal can't tell you that. This
bound also doesn't cover every bounded image command:
the image backend's `sudo` probe and its FUSE mount keep
their own `subprocess.run(timeout=...)`, and neither one is
on the Eden removal path:

- Sapling probes and revsets (`status`, `log`, `files` and `root`)
  get 120 seconds each. Its data calls -- the drafts `bundle`, `unbundle`, `export`, a `diff`,
  one file's `cat`, and the verification `clone`, `pull` of a missing base, `reset` and `import` --
  take whatever their pools have left, since they're sized by the slot's own work and a loaded
  host shouldn't refuse an honest bundle with most of the pool unspent; a locked proof still
  can't borrow the unlocked allowance.
- Eden probes (`info`, `list`, `redirect list` and `du`) get 15 seconds each.
- The daemon unit's `systemctl` calls get 20 seconds each.
- `eden remove` gets 180 seconds, and `eden stop` gets 60 seconds.
- Peer unmounts and the host mount table get 120 seconds each.
- The redirection unbind gets 120 seconds.

What you do after a budget refusal depends on the journal
state, not on which pool ran out, and the journal is the
authority where the two could differ. A spent pool, a
timed-out call, or the check before the `removing` write
can all refuse a fresh removal before that write, keeping
the slot -- which isn't the same as nothing destructive
having happened, since the peer unmounts run before the
check, so a refusal there can leave the slot kept with its
peer copies already unmounted. The rule is whether a
journal still stands. A fresh removal's prepared journal,
with `removing` and `removed` both empty, normally clears
itself on such a refusal, and where no journal stands you
check Sapling and the slot's daemon and rerun remove. Any
journal still standing goes to `wrkslots recover`
-- not a rerun of remove, which would refuse on its own
journal:
that covers a non-empty pair, which is never cleared, and
an empty prepared journal whose cleanup couldn't prove
its conditions -- a busy lock, a changed journal or a
missing slot directory, for example. A
deferred removal settles that itself and its refusal names
recovery. The budget refusal itself names what already
happened either way: the peer copies it unmounted, and the
checkouts the journal names removing or removed. That second
part matters for a record with more than one Eden checkout,
where the destructive phase is scoped per checkout and a
second checkout's probes are pre-destructive again after the
first one is `removed`; the refusal there names the removed
sibling and sends you to recovery, not to a rerun of remove
on its own journal. Real records hold one Eden checkout
today, but the code has always looped. A
refusal during recovery likewise leaves the journal where
it was, and the next recovery gets a fresh budget. Kills
and unexpected errors always keep the journal. One
consequence surprises people: a budget refusal during
draft-ledger capture records the ledger's `last_error`,
whether the pool was already spent so the capture never
ran or the capture ran and timed out, because either way
the window it would have seen is real, so the rerun may
demand an explicit `capture-drafts` judgement before
anything else proceeds. Make that judgement rather than
editing the ledger; only it clears the error.

The bounds don't promise that a very large changed tree,
or a genuinely large stack this slot owns, fits them. An owned
draft still costs an export and a bypass import, so such a
slot can refuse on the pool over its own work, which is at least
a sizing question about real evidence. Draft classification
and parent sizes are read in batches now, but parent content is still one streamed
`sl cat` per changed tracked path in each enumeration,
and a salvaged removal enumerates twice and re-reads
every parent into the archive. A slot with a thousand
changed tracked files may therefore refuse on a hot or
lazy host even when nothing is hung. Recovery of such a
slot is worse, because it enumerates twice under the
locks and those calls won't fit the locked proof pool at
Sapling startup cost alone. That refusal is the bound
working as designed rather than a hang, and nothing has
made it a guarantee yet.

Every other removal gets no Eden salvage: a live owner
(including an owner-consented one), a validate slot and the
owner's own `finish` refuse a dirty or unaccounted Eden
checkout by name and archive nothing, so the work is finished
or preserved by hand first. Use an agent slot when the salvage
evidence matters. Never delete a checkout by hand to make a
registry look consistent.

Authentication is Sapling's and the submit tool's, tested inside
the checkout once it exists: `sl id` and `sl status` must answer in
the mount, and the submit tool must accept its session
before any work is entrusted to the slot. Test outside any existing
checkout that belongs to someone else.

Daemon containment (#1423) remains open: an Eden daemon is not
confined to the slot's scopes, so never walk a mount and treat any
daemon you cannot stop with `eden --config-dir <dir> stop` as a
finding, not a process to kill.

## Disk-image slots

A slot can be stored in one of two representations, chosen per slot when it is created:

- `worktree`: plain directories. Checkouts, caches, and build outputs are ordinary directories
  on the host file system.
- `image`: the slot directory is the mount point of one sparse ext4 image file. The host sees a
  fixed handful of files per slot, however many files the agent creates inside it:

  ```text
  <control>/slot-images/<slot-type>/<slot>/
      IMAGE.json   representation record (location, backend, ceiling)
      slot.img     sparse ext4 image mounted at the slot directory
      state.img    sparse ext4 image for the sandbox's per-slot private HOME layer
      state/       mount point of state.img
  ```

Why this helps: a slot's millions of small build files become metadata inside the image instead of
metadata of the host file system. A runaway writer fills its own image and gets "no space left on
device" instead of filling the host. Reclaim unmounts and deletes one file instead of walking a
tree.

Representation is a storage choice only. Ownership, heartbeats, salvage, handoffs, and reclaim
are identical for both. Git linked worktrees are still used; only the checkout files and anything
written below the slot live in the image. The Git common directory stays where it was.

### Choosing the representation

`init` writes `slot_representation: image` for a new project. Rerunning `init` on an existing
project keeps what it has, and a configuration without the key means `worktree`, so upgrading
wrkslots never converts a live project. Change the default for future slots with:

```sh
wrkslots image set-default image      # or: worktree
```

`create --representation worktree|image` overrides the default for one slot. Existing slots keep
their representation; `wrkslots image convert SLOT --to image|worktree` migrates one idle slot in
place (below).

### Sizing: a ceiling, not a reservation

Images are sparse and are never pre-allocated. `configuration.image.ceiling_bytes` (default
512 GiB; set with `init --image-ceiling-gib`) is only the largest the slot may grow. A fresh
image costs about 70 MiB of host space (the ext4 journal and metadata). Deleted files return
their blocks to the host: kernel mounts use online discard, FUSE mounts return them on
`wrkslots image trim` or unmount. `wrkslots image grow SLOT --ceiling-gib N` raises a ceiling
without copying anything. `create --image-ceiling-gib N` and `create --image-state-ceiling-gib N`
size one new slot's slot image and state image instead of the configured ceilings; the sizes are
recorded in that slot's `IMAGE.json`, the configuration is not changed, and both options are
refused for a slot that will be stored as plain worktrees.

**Budget uncompressed bytes for a per-slot image on a btrfs host.** Each slot and state image
is created in this order: a zero-byte owner-only (0600) file, `chattr +C` (no copy-on-write,
NOCOW) while it is still empty, truncation to the ceiling, then `mkfs.ext4`. The order is
load-bearing on btrfs, because setting `+C` after the truncation can silently leave the flag
unset. Per-slot creation ignores a failed `chattr`, so a host that rejects the attribute still
gets an image, without NOCOW. Where the flag is set, the host does not copy-on-write-fragment
the backing file into a new extent for guest writes. The price is that btrfs NOCOW also turns
off host compression and host data checksumming for that file, and the ext4 file system inside
has no compression of its own. The source measurement recorded for #1600
imagehelper-root-ops-docs is one build-output tree that took 419 MB inside an image versus
119 MB compressed, about 3.5 times as much host space. That ratio belongs to that tree, not to
every slot — incompressible output gains little from compression either way — but it is the
right order of magnitude to budget with for compressible build output. No setting trades
NOCOW back for host compression on a per-slot image. The worktrees image below is the
compressed alternative: its backing file is NOCOW too, but the btrfs file system inside it
mounts with `compress=zstd:3`.

Host-wide space is still finite. Watch it with `wrkslots image status`, which reports each image's
host-allocated bytes, bytes used inside it, and inode count.

### Mounting without host configuration

Nothing is written to host configuration; mounts are created and removed by wrkslots itself.
`configuration.image.backend` selects how:

| Backend | Mechanism | Needs | Trade-off |
|---|---|---|---|
| `kernel` | the `imagehelper.py` root helper through `sudo -n` (loop device, ext4, `discard`; every operation is listed under "The root image helper" below) | passwordless sudo for the helper | native speed |
| `fuse` | `fuse2fs` as the invoking user, in a transient user service | `/dev/fuse`, `fuse2fs` | no privilege; metadata-heavy work is about ten times slower |
| `auto` (default) | `kernel` when `sudo -n true` works, else `fuse` | either | |

Some fuse2fs builds (1.47.1 in the report behind #1599 image-fuse-otrunc) ignore `O_TRUNC`:
rewriting a file shorter leaves its old tail, which corrupts files Git rewrites shorter, such as
submodule `.git` pointers. Provisioning therefore warns by name when `auto` falls back to fuse
because `sudo -n true` failed, and probes every fresh fuse image before any checkout exists --
write 41 bytes, rewrite 6 with `O_TRUNC`, compare the read-back -- refusing and unmounting it,
naming the observed bytes, when truncation is ignored; on a successful unmount the fresh images, record, and mount point are removed too, so the slot stays plain worktrees and conversion or creation can be retried, while a failed unmount leaves the remains for recovery. Conversion to an image provisions the same
way, so it is covered too. There is no fallback to offer on refusal (the kernel backend was
already unavailable or fuse was chosen explicitly): use passwordless sudo, a truncate-honouring
fuse2fs, or the worktree representation. Existing slots are never probed on remount: probing a
populated checkout would write into it and could trap a slot out of removal and recovery, so a
slot provisioned before this probe on a bad fuse2fs keeps mounting unprobed -- convert it to
worktrees if you suspect one.

`WRKSLOTS_IMAGE_BACKEND` overrides the choice for one command. Every wrkslots command first
mounts any image-backed slot whose image is not mounted (after a reboot, for example), at the
location its `IMAGE.json` records, so lifecycle logic always sees the slot content. A slot that
cannot be mounted does not stop the others: each failure is printed as a warning naming its slot,
and `wrkslots image mount` mounts every slot it can, then lists each failure and exits 3.

A mount point cannot be renamed, so the path fence that removal uses unmounts the image, renames
the empty mount point, and mounts the image again at the fenced path. The unmount refuses while
something uses that particular mount, which is the same refusal the fence already expects. A process
working in another mount of the same file system, such as a bind copy in this or another mount
namespace, does not stop it. Such a process keeps the image's loop device, and the fence then mounts
that same device, so it is using the fenced mount's file system, where the checks after the fence
find it (see `remove-agent-batch` above).

### Mounts copied into other mount namespaces

A process that creates a private mount namespace while slot images are mounted (a sandboxed build,
a container, a per-session namespace) keeps its own copy of every slot mount. An unmount on the
host does not reach that copy, so the copy keeps the image's loop device bound and the image file
open. wrkslots handles such copies as follows.

- **A slot's own mount is recognised by what it is, not by a path.** sysfs renders a loop
  device's backing file relative to the root of the mount namespace that attached it; once that
  namespace has exited (a session that ended, for example) the rendering resolves nowhere. wrkslots
  therefore identifies the file system a loop device holds by its UUID: ext4 derives
  `statvfs().f_fsid` from the superblock UUID, which `mkfs` makes unique for every image and which
  is read from the user-owned image file; failing that, a backing path that does resolve to the
  image file's own device and inode, or udev's probed `ID_FS_UUID`. A backing file shown as
  deleted never matches the image now at that path. No privilege is needed. A loop mount at a
  slot's location that cannot be identified is treated as unknown: unmount, removal and conversion
  refuse rather than take it for "not mounted", and doctor reports `image-identity-unverifiable`.
- **A copy of the slot's own mount is storage, not use.** The process-use census ignores a mount
  line in any process's table only when it has the slot's own device, mounts the whole file system
  (mount root `/`), and sits at the slot's recorded location. Every process-level check still runs
  for every process, including those in the namespace holding the copy: a working directory, root,
  open file or mapping inside the slot refuses as before, and so does a bind of part of the image.
- **An image is never attached to a second loop device.** When the slot is mounted again while a
  copy still holds its device (for example at the removal fence, or after a host-only unmount), the
  root helper mounts that same device, re-checked on a descriptor it holds across `mount(2)`, so
  there is still one file system. `image mount` prints "reusing /dev/loopN, which a copy in another
  mount namespace still holds". If two devices already hold the image, it refuses.
- **Unmounting releases the copies.** After a host unmount, if a device still holds the image,
  wrkslots replaces the empty mount-point directory with a fresh one; the kernel detaches every
  mount on the removed directory entry, in every namespace (lazily: a copy still in use keeps
  working until it is left). `image unmount` exits 3 when a device still holds the image afterwards,
  because the image file is then still open: do not copy it yet.
- **A busy FUSE mount is detached lazily, never left behind.** When a reader still holds a FUSE
  slot image, the plain unmount is refused and wrkslots falls back to a lazy detach (`fusermount
  -uz`); success is the mount leaving the mount table on read-back, so the image then reports not
  mounted while the reader keeps a live file system until it closes. The fuse2fs server outlives
  the unmount for exactly those readers, so `image unmount` exits 3 naming it instead of promising
  a remount, and mounting, growing, moving, or deleting the image refuses until the readers close
  and the server exits; retry then.
- **Offline image tools refuse while a device holds the image.** A kernel image grows online only:
  `image grow` mounts it first (reusing a held device) and never runs `e2fsck` or `resize2fs` on the
  image file. A FUSE image is resized offline only when no loop device provably holds it, and not at
  all while an unidentifiable loop device exists or a fuse2fs still serves it.

**An image attached twice** (left by versions that attached a new loop device on every mount) holds
two independent ext4 file systems on one file. Doctor reports `image-attached-twice` with both
devices. The root helper refuses to mount, unmount or grow such an image, and the census reports
the other attachment as use (`mount=<slot> [stale-image-copy=/dev/loopN: ...]`), because salvage
reads only this host's own file system and the stale copy writes its old metadata into the image
when it is released. To retire such a slot, while this host mounts one of the two devices:

```sh
wrkslots remove SLOT --coordinator-pid $$ --expected-generation N \
    --coordinator-authorized --discard-stale-image-copy
```

This refuses unless nothing can be working in the stale copy:

- every process whose mount table holds the stale device shares this process's root;
- no process has its working directory, root, executable, an open file or a mapping on the stale
  device. This is found by device, not by path: a namespace can show the copy at a second path too
  (a bind of the home directory shows it under its underlying data path), where neither the path
  checks of the census nor lsof on this host's own device look. A holder whose entries this user
  cannot read refuses; another process's unreadable entries are skipped, as lsof skips them;
- every mount of the stale copy sits on the slot's own mount-point directory entry: its recorded
  path, or another path to the same entry (the same name in the same parent directory, by device
  and inode, walked from the holder's root without following a symbolic link). Replacing that entry
  is how the copies are released, so a copy mounted anywhere else would survive the removal.

Every process-use census of the removal checks all three again, so work begun in the stale copy
after the decision still refuses before the path fence moves the image and before anything is
deleted. The removal records an `active-state-recorded` event with action
`stale-image-copy-discard-authorized` (the stale devices, their holder PIDs and mount namespaces)
before salvage, and the reclaim evidence repeats them as `image_copies`. Anything written only
through the stale copy is lost. A slot whose image is attached twice while this host mounts neither
device cannot be salvaged, so it refuses: release one of the copies (stop the processes holding it)
first.

While the stale copy is discarded, the image's record (`IMAGE.json`) enters phase
`discarding-stale-copy` before the host's own mount is unmounted, at the path fence (which must
move the image) and when the image is destroyed. The fence mounts the image again only when no loop
device holds it after the unmount and the release of the copies, and then only from the image file
(`mount --fresh` in the root helper, which refuses while any device holds the image); the record
then returns to `ready`. If a device still holds it, the fence refuses before renaming anything:
mounting would reuse that device, and so put the stale file system where the slot's content was.
The slot stays where it was, unmounted, in that phase, and is never mounted again automatically:
every command reports it as not mounted, naming the device, and the census counts every device
holding it as stale. Its content as of the removal is in the removal's salvage. Once nothing holds
the image (stop the processes whose mount table holds the device), check the image file
(`e2fsck -fn`), because a stale copy released after the host's own mount may have written its old
metadata into it, and run `wrkslots image mount --coordinator-authorized`, which mounts it from the
file only and returns it to `ready`.

**An interrupted removal of an image-backed slot.** A removal interrupted after `git worktree remove`
leaves its finish journal in phase `fenced`. For a flat image-backed slot the fenced directory is
then still the image's mount point, empty and with no `.git` file. `recover` recognises that Git
removal finished, either because the journal lists the checkout as removed (refused if Git still
registers it) or because the mounted image root holds nothing but `lost+found` and Git lists the
checkout at neither its fenced nor its canonical path. It runs no Git repair for that checkout and
goes on to unmount and destroy the image and archive the slot. When the image is also attached to a
stale second device there, recovery refuses before unmounting anything, naming the device, unless
the coordinator decides to discard the stale copy:

```sh
wrkslots recover --coordinator-pid $$ --coordinator-authorized --discard-stale-image-copy
```

Recovery establishes the conditions again: such a copy must exist (otherwise it refuses and plain
`recover` is the command), and the three conditions of `remove` above must hold. It records
`stale-image-copy-discard-authorized` naming the journal's archive id, the stale devices with their
holders, and the journal's salvage receipts, before anything is unmounted. A removal that was
itself given `--discard-stale-image-copy` resumes with plain `recover`, but only while every stale
device is one that removal recorded and those conditions hold again. The decision is bound to that
removal: the event remove writes just before its finish journal names the decision's event, so a
discard recorded by an earlier removal that refused before writing its journal never carries over
to a later removal given without the flag.

**A stray `.git` in an unmounted mount point.** Older versions repaired a moved checkout with
`git worktree repair`, which rewrites every linked worktree's `.git` and so wrote into the empty
mount points of unmounted image slots of the same repository; wrkslots now rewrites only the moved
checkout's own link. A mount point left holding exactly Git's pointer to its own slot's worktree
registration (one `.git` file of at most 4096 bytes reading `gitdir: <admin>` for this checkout,
whose `<admin>/gitdir` names the mount point) is reported by `image mount`, which removes it only
when given `--coordinator-authorized` and records `stray-git-pointer-removed` in the event log.
Anything else in a mount point is never removed. While an image is not mounted, no Git check,
salvage or repair runs against its mount point: the row reports `image-not-mounted` in `status` and
`doctor` (a finding about that row only; commands naming other slots proceed with a warning), and
commands naming the slot refuse with the reason.

The end-to-end check with a real private-namespace copy, `wrkslots/tests/e2e_foreign_namespace.sh`,
needs passwordless sudo and unprivileged user namespaces.

### The root image helper: every operation, for a sudoers audit

Kernel mode does not run `sudo mount`. For a per-slot image it runs one checking helper as root:

```text
<sudo> -n -- <real path of the running interpreter> -I <imagehelper.py> OPERATION ARGS...
```

`<imagehelper.py>` is that file in the resolved directory of the wrkslots package that is
running; there is no setting that points wrkslots at a second copy. Read the warning on
user-writable copies before writing any sudoers rule for it. In a coordinator box the same
sudo command is reached through the user's systemd manager, so the mount lands in the host
namespace. Image creation (`chattr`, truncation, `mkfs.ext4`), the truncation that starts a
grow, and every FUSE mount run without privilege. This list is every helper operation: the per-slot kernel backend, plus the
reservation image's two loop operations (#2814). The worktrees and reservation image mounts
themselves, root sandbox isolation and cgroup limits run their own direct `sudo -n` commands,
so a grant for this helper does not enable them.

The helper accepts exactly these eight operations, with exactly these arguments. An unknown
operation or the wrong number of arguments prints its usage and exits 2, and an option an
operation does not list is refused:

```text
mount IMAGE MOUNT-POINT [--fresh]
umount IMAGE MOUNT-POINT [--discard-stale-copies]
rmdir-lost-found IMAGE MOUNT-POINT
trim IMAGE MOUNT-POINT
grow IMAGE MOUNT-POINT
detach-orphan DEVICE IMAGE MOUNT-POINT
verify-loop DEVICE IMAGE
detach-remove-loop DEVICE IMAGE
```

Every operation requires an effective uid of 0 and a non-zero `SUDO_UID`, as recorded by
sudo, and takes that as the invoking user. It runs no shell. Its only child process in any
operation is `resize2fs` in `grow`.

**The existing-mount check** serves `umount`, `rmdir-lost-found`, `trim` and `grow`, so each of
them names the image as well as the mount point. The mount point is opened once, without
following a symbolic link (`O_NOFOLLOW`, as a directory), and its descriptor must show the
root of a loop mount: loop major number, ext4 root inode 2. The image is opened without
following a link and must be a regular file owned by `SUDO_UID`. Sysfs is asked only which
`/dev` name the mounted device has. The identity check is the kernel's own
`LOOP_GET_STATUS64` record for that device, which must name exactly the image file, by host
device and inode, so the backing path sysfs renders is never trusted. The mount descriptor is
held across the operation, except in `umount`, where an open descriptor would keep the mount
busy. Where an operation refuses an image attached to two or more loop devices, it finds the
attachments by reading `LOOP_GET_STATUS64` for every bound loop device in `/sys/block` and
matching the same device and inode. A device that vanishes or is unbound during that scan is
skipped, and a device it cannot inspect for any other reason refuses the operation.

- **`mount IMAGE MOUNT-POINT [--fresh]`** attaches or reuses a loop device and mounts it. The
  image is opened read-write without following a link, held across the mount, and must be a
  singly linked regular file owned by the invoking user. The mount point is pinned by an
  `O_PATH` descriptor opened without following a link, and must be an empty directory the
  user owns, with nothing mounted on it: its device must be its parent's device, and it must
  not be that parent. If one loop device already holds the image, the helper opens that
  device read-write and re-checks `LOOP_GET_STATUS64` on the descriptor it will hold across
  `mount(2)`. The device must still be backed by that image, with no offset, no size limit
  and not read-only. Two or more devices refuse, and `--fresh` refuses while any device holds
  the image. Otherwise it takes a free device from `/dev/loop-control` (up to eight tries
  when a device is busy) and attaches the open image descriptor with `LOOP_CONFIGURE`, or
  `LOOP_SET_FD` plus `LOOP_SET_STATUS64` when that ioctl is refused as invalid or unsupported,
  with the autoclear flag either way. It then calls `mount(2)` on the device name and
  `/proc/self/fd/<pinned mount point>`, as ext4, read-write, with `MS_NOSUID`, `MS_NODEV` and
  `MS_NOATIME` and the ext4 option `discard`. Execution is allowed, because slots run the
  programs they build. A failed mount detaches only a device this call attached, never a
  reused one. After a successful mount the mount-point path must show that device, and the
  helper prints `attached /dev/loopN` or `reused /dev/loopN`.
- **`umount IMAGE MOUNT-POINT [--discard-stale-copies]`** runs the existing-mount check and
  closes the mount descriptor, so it does not keep the mount busy. It refuses an image attached
  to two or more loop devices, unless `--discard-stale-copies` records the caller's decision to discard
  the stale copy (see the image attached twice, above), and checks by `lstat` that the
  path still has the device and inode it checked, and calls `umount2` on that path with
  `UMOUNT_NOFOLLOW` only. There is no lazy, forced or expired unmount in the helper, so a busy
  mount refuses. Autoclear frees the loop device once nothing holds it.
- **`rmdir-lost-found IMAGE MOUNT-POINT`** is the root fallback for the `lost+found` directory
  `mkfs.ext4` leaves at a fresh image root, after wrkslots has tried to remove it as the user.
  It runs the existing-mount check and makes one call, `rmdir("lost+found")` relative to the
  pinned mount-root descriptor, so no path can redirect it and no other name can be removed. A
  missing entry is a no-op. The helper does not check who owns the entry, and `rmdir` itself
  refuses a non-empty directory or anything that is not a directory.
- **`trim IMAGE MOUNT-POINT`** runs the existing-mount check with a read-only mount descriptor
  and issues one `FITRIM` ioctl on that descriptor, from offset 0 over the whole file system
  with a minimum length of 0. That returns blocks freed inside the image to the sparse host
  file. Kernel mounts already discard online, so this is a backstop. Unlike `mount`, `umount`
  and `grow`, neither `trim` nor `rmdir-lost-found` makes a double-attachment refusal.
- **`grow IMAGE MOUNT-POINT`** grows a mounted image online. wrkslots first truncates the image
  file to the larger ceiling as the user. The helper then runs the existing-mount check with a
  read-only descriptor held across the operation, refuses an image attached to two or more loop
  devices, issues `LOOP_SET_CAPACITY` on the mounted loop device so it picks up the larger
  file, and runs `resize2fs /dev/loopN` with no other argument, under a 600-second timeout.
  `resize2fs` is never taken from the caller's `PATH`: the helper takes the first executable
  of that name in `/usr/sbin`, `/sbin`, `/usr/bin` and `/bin` that is owned by root and writable
  by neither group nor others, and refuses when there is none. The device name comes from the
  mounted device's sysfs entry, never from an argument. The helper does not check that the
  file grew, so `resize2fs` decides what a same-size device means, and it runs as root on a
  file system the invoking user owns and could have written by hand.
- **`detach-orphan DEVICE IMAGE MOUNT-POINT`** is the one mount operation that cannot run the
  existing-mount check, because the image file was deleted while still loop-mounted and its
  device and inode no longer exist. `DEVICE` must be `/dev/loop` followed by digits. The
  backing file the kernel renders in `/sys/block/loopN/loop/backing_file` must end in
  ` (deleted)` and otherwise be exactly `IMAGE`, as a string. That path, normalised, must end
  in `slot-images/<type>/<slot>/slot.img` or `slot-images/<type>/<slot>/state.img`. An
  `IMAGE.json` beside the image is read as root when one exists, and an unreadable or invalid
  record refuses. A state image must be mounted at the `state` directory beside it. For a slot
  image, a recorded `location` must be the mount point; with no record, or no location in it,
  that part of the check has nothing to compare. Last, `/proc/self/mountinfo` must show that
  device's major and minor numbers mounted at exactly `MOUNT-POINT`, with only an escaped space
  decoded. Only then does it call
  `umount2` on that path with `UMOUNT_NOFOLLOW`, refusing a busy mount rather than unmounting
  lazily, and issue `LOOP_CLR_FD` on the device, where an already-autocleared device is
  success. It prints the device, deleted image and mount point it acted on.

- **`verify-loop DEVICE IMAGE`** and **`detach-remove-loop DEVICE IMAGE`** serve the reservation
  image (#2814). `DEVICE` must be a whole `/dev/loopN`; `IMAGE` is opened without following a
  link and must be a regular file owned by `SUDO_UID`, so no invoker can name another user's
  device. The device is opened read-write and `LOOP_GET_STATUS64` on that descriptor must name
  exactly the image by host device and inode, with no offset, no size limit and not read-only;
  the backing path sysfs renders is never read. `verify-loop` then closes it and changes
  nothing. `detach-remove-loop` issues `LOOP_CLR_FD` on the same verified descriptor, so no
  rebind can slip between check and detach, then `LOOP_CTL_REMOVE` on `/dev/loop-control`:
  a reservation device's disabled discard queue is one-way, so it is removed from the pool
  rather than returned trim-incapable, and a busy removal is an error.

**A loop mount whose backing image was deleted** is what `detach-orphan` exists for: a teardown
that removed the slot tree under a live mount, for example, leaves the loop device stranded,
because the normal unmount verifies an image that is gone. Detach exactly that device with:

```sh
wrkslots image detach-orphan --device /dev/loop7 \
  --image <control>/slot-images/agent/slot07/slot.img \
  --mount-point <slot location>
```

For a state image, `--image .../state.img` takes `--mount-point <image directory>/state`. A
backing file that is not deleted refuses: use the normal unmount.

**What the checks do not prove.** An auditor should price the grant on these limits, not on the
slot layout wrkslots happens to call it with:

- `mount`, `umount`, `rmdir-lost-found`, `trim` and `grow` have no registry or path allowlist.
  Whoever holds the grant can call the helper directly, and can mount any singly linked ext4
  image file they own on any empty directory they own, then trim or grow it while it is mounted.
  `MS_NOSUID` and `MS_NODEV` contain the setuid programs and device nodes inside, and execution
  stays allowed. The kernel still parses and writes a file system the user could have crafted
  byte by byte, and `resize2fs` reads and writes it as root. That kernel and tool surface is the grant.
- `detach-orphan` cannot prove ownership of a deleted file. It requires a non-zero `SUDO_UID`
  and then never compares it with anything, and the `IMAGE.json` it reads is an ordinary
  user-writable record, not root-owned evidence. The deleted backing string, the
  `slot-images/<type>/<slot>/` shape and the mount table are the whole check, so it can detach
  any mount on the host that meets that shape, including another user's stranded slot image.
- `verify-loop` and `detach-remove-loop` have no registry or path allowlist either. Whoever
  holds the grant can verify, and detach and remove, any loop device backed plainly by a
  regular file they own, whether or not wrkslots attached it; the kernel still decides what a
  detach of a device other holders keep means, and a busy removal refuses.
- Descriptors pin most of the work, with path-shaped ends. `mount` names the loop device by
  its `/dev` path while holding it open, and checks the mount-point path afterwards. `umount`
  and `detach-orphan` call `umount2` on a path, after the checks above and with
  `UMOUNT_NOFOLLOW`, so a directory entry swapped between the last check and that call is not
  descriptor-proven the way a pinned descriptor is.

**A narrow sudoers rule, and when it is sound.** This grants the kernel slot-image backend and
no other privileged command wrkslots runs. Replace the user and every path, and check the result
with `visudo -c`:

```text
alice ALL=(root) NOPASSWD: /usr/bin/true "", /usr/bin/python3.12 -I /usr/local/lib/python3.12/site-packages/wrkslots/imagehelper.py *
```

- **A user-writable helper makes this rule passwordless root, not a narrow grant.** The helper
  path is always the `imagehelper.py` in the running wrkslots package, with links resolved,
  so a source checkout, a user virtual environment and a user site installation all name code
  the granted user can edit and then run as root. Write this rule only for a root-owned
  installation that wrkslots actually runs, where the helper, every directory above it, the
  interpreter and the libraries and site directories it loads are writable by neither the
  granted user nor any group they hold. `-I` isolates the interpreter from `PYTHONPATH`, the
  user site directory and the script directory, and the helper imports only the standard
  library. Do not add `SETENV`.
- **Every path must match what wrkslots runs, exactly.** The interpreter is the real path of the
  running interpreter, so a `/usr/bin/python3` link to `python3.12` is granted as `python3.12`.
  The helper path has its links resolved too. `/usr/bin/true` stands for the path sudo resolves
  the bare word `true` to on that host. An installation path holding a space or a sudoers
  metacharacter (a comma, colon, equals sign, backslash or wildcard) does not fit this template
  as written.
- **The `true` entry is load-bearing.** Backend selection probes `sudo -n true`, not the helper,
  so a helper-only grant leaves `kernel` refused and lets `auto` choose FUSE. The `""` grants
  `true` with no arguments at all. Root sandbox isolation probes the same way, so it gets past
  that check on this grant and is then denied at its own helper.
- **The `*` is the helper's arguments, and it matches across whitespace**, as sudoers wildcards
  in command arguments do. The interpreter, `-I` and the helper path before it are fixed, and
  the helper refuses an operation or option outside the eight above. Split the entry into one per
  operation (`... imagehelper.py mount *`, and so on) to withhold `detach-orphan`, which only
  the recovery command needs, or to make an upgrade that adds an operation ask for a new rule.
  As written, `*` grants whatever operations the installed helper grows.
- **Update the rule with the installation.** A new interpreter or a moved package no longer
  matches. The `true` probe still succeeds, so `auto` selects the kernel backend and the helper
  call is then denied by sudo, rather than anything falling back quietly.

### Converting an existing slot in place

```sh
wrkslots image convert slot07 --to image       # plain directories -> image
wrkslots image convert slot07 --to worktree    # image -> plain directories
```

Conversion refuses while any process has files open in the slot or works inside it (an idle
agent may stay registered). It copies the content, proves the copy matches file by file (path,
type, size, mode, and modification time), swaps it in at the same path, and re-verifies every
checkout's Git identity. The branch, registry record, and path are unchanged. `--keep-original`
keeps the pre-conversion copy for inspection; use it for the first conversions of a project.
Conversion is not journaled: convert only idle slots, and if a conversion is interrupted, inspect
the slot, its image directory, and the kept copy before retrying. Converting to `worktree` discards the sandbox state
image (the slot's private HOME layer).

## Disk pools: summed reservations at create

A host pool file can make slot create admit against summed reservations instead of a free-space
floor alone (#3485 backed-production-admission, wrkslots 0.31.0). The file lives at
`~/.local/etc/host-limits/disk-pools.toml` (override `$DISK_POOLS_CONFIG`), it carries every
number the owner owns, and an absent file means admission isn't enabled: creates behave exactly
as they did before, and a project no pool covers stays inert too. A present but malformed file
refuses by name, because a budget an operator tried to set must never silently vanish.

```toml
version = 1
[[pools]]
id = "slots"
kind = "ledger-only"
control_dir = "/srv/disk-pools/slots"
budget_bytes = 3000000000000
metadata_reserve_bytes = 10000000000
unallocated_floor_bytes = 50000000000
contingency_bytes = 20000000000
default_lane_bytes = 100000000000
default_validate_bytes = 50000000000
ceiling_bytes = 800000000000
lease_seconds = 86400
drain_date = "2027-03-31"
free_path = "/srv"
free_floor_bytes = 50000000000
project_roots = ["/srv/project"]
gate_roots = []
gate_classes = {}
```

Required numbers have no wrkslots defaults, so a missing one refuses by name. One pool names
exactly one control directory, and its ledger lives there rather than with whichever registry
asked first, which is what stops two registries selling the same unspent bytes. Pools never blur
their classes. A backed pool sells only against allocated bytes and qgroup evidence, while a
ledger-only pool caps its summed ledger, still checks the live free-space floor because a ledger
can't see writers outside it, carries a drain date, and says "ledger-only, not backed" in the
status and refusal that names the pool. No lane can be created in a reservation image yet, so a
backed slot pool refuses create as `reservation-lane-lifecycle-missing` rather than pretending.

The example covers slots alone, which is what an empty `gate_roots` and `gate_classes` mean. A
ledger-only pool also charges validation gates when a `gate_roots` entry is the gate's working
directory or one of its ancestors, while a backed gate pool refuses by name, since the gate has no
backed image lifecycle to judge it with. `gate_classes` then has two keys the gate looks up, in
the shape `gate_classes = { shared = <bytes>, exclusive = <bytes> }`, where each value is a
positive integer byte count for one gate in that class. `shared` charges the default class: an
ordinary gate running in the counting slots, reruns of ordinary steps included. `exclusive`
charges a gate that runs alone, which means `--exclusive`, a rerun naming a timing-sensitive or
unknown step, and a nested exclusive phase whose parent doesn't already hold that pool's
reservation. A pool needs a key for each class it'll admit, and no other key names a disk class.
Heavy and light belong to the memory floor, so a file that puts them here prices no gate at all,
however willingly the parser reads the table. A covering pool with no positive need for the
gate's class refuses the start as `disk-pool-gate-class-missing` before a ticket exists, and
`--disk-need-bytes` can't cure that, because it can only raise a class floor that stands, never
lower one or stand in for a missing one. The need's declared when the ticket queues and the
bytes are reserved only at the grant, so a queued gate holds nothing idle, and the row goes back
when the run finishes. The numbers are the owner's, with no code default behind them; the test
fixtures use `{ shared = 100, exclusive = 200 }` at fixture scale, which illustrates the shape
and recommends nothing.

Create charges the covering pool just before its journal, under the journal's own operation id,
and the journal names the reservation back on every rewrite; commit lands between the active
write and the journal clear, and removal through a finish journal releases the row once the slot is proven gone, while other removal routes leave it for reconcile. A retry that resumes its own stranded row renews the lease, so an expired row never rides into a journal.
`--override-disk-floor` bypasses only a ledger-only pool's live free floor and records itself in
the sidecar. It never reaches past a summed budget or proven backing, because an override can't
manufacture allocated bytes. A refusal shows the arithmetic, the largest admissible request, the
holders, and the remedy, so a coordinator can act on it without opening the ledger. Holder-clean
build output gets no protection: it's always reclaimable without an owner ask, admission doesn't
count it as committed, and reconcile frees it at any time.

`wrkslots disk-pools status|reconcile|reserve|commit|release|grandfather` works with no project
anywhere, in human or JSON form. Reconcile is a dry run by default; `--apply` frees expired
reserved rows no journal knows, holder-clean build output, and rows whose allocation is provably
absent, while unattributed bytes are never auto-deleted. Existing slots enter as grandfathered
rows at measured bytes plus headroom, never at their ceilings, and those rows only shrink.
Cleanup stays ungated by free space, since a tool that can't clean below its own floor has
made the floor permanent, while reconcile pauses by name where its evidence fails. The other edition refuses `disk-pools` by name, and a standing pool file refuses its writers
host-wide, since it doesn't parse the file; readers keep working.

## The reservation image: a second, budget-sized image (substrate only, proof pending)

The opt-in `reservation_image` section (#2814 wrkslots-image-reservations) names a second project
image beside the worktrees image. **Do not deploy this key anywhere yet.** S1 shipped the plumbing
below and S2 the substrate: `wrkslots reservation-image create` (a zero-byte owner-only file,
`chattr +C` with NOCOW read back, `fallocate` over the whole `size_bytes`, attestation,
`mkfs.btrfs -K`, attestation again, then the explicit-loop ensure; it refuses anything already at
the path and, when a provisioning floor is configured, an allocation that would leave the host below it), extent
attestation on every ensure, admission and launch (allocated blocks covering the budget plus
FIEMAP coverage of `[0, N)` with only LAST/UNWRITTEN flags allowed, plus NOCOW — a gap, a shared
or inline extent, or a FIFO or symlink at the path refuses by name), versioned reservation
sidecars under `<control>/reservations/` with one admission lock and fail-closed sysfs arithmetic
(sidecars at `max(face, referenced, limit)`, the top-level tree the one uncapped qgroup, unnamed
qgroups counted, stale-zero named at zero, anything nested, uncapped or unreadable pausing by
name; admission refuses, never queues), and `wrkslots reservation-image status`, read-only and
unprivileged, degraded by name (a stacked mount included) with `identity_verified: false`.
What does not exist yet: the explicit-root throwaway proof (real FIEMAP shapes on a dirty mounted
image, FITRIM, unmount/ensure, delete-lag and reserve sizing), any lane or slot lifecycle calling
admission, qgroup-limit application, image grow, and writers-outside reporting. Until the proof
and the lifecycle land, no slot can be created in the image and the key stays undeployable.

The section is exactly `{path, size_bytes, default_lane_bytes, metadata_reserve_bytes, machines?}`.
Lane and reserve bytes are required integers with no wrkslots defaults, so an uncapped lane is not
representable; the reserve is a byte floor for metadata and block-group pinning, never a fraction
alone. Filesystem, mount, layout, and quota mode are not choices: btrfs, kernel binds, simple
quotas only (a full-qgroup image refuses, with no fallback), and level-0 limits when lanes land.
The key is a storage fence, and deployment order is part of it: deploy a reader that knows the
key before adding it, and never list it in `ignorable_keys` (current code refuses that
combination; an old reader told to ignore the key would). With the section absent, behaviour and config rendering
are exactly as before.

The image mounts at `<control>/.reservations-image` by explicit loop attach: a census first, a
plain `losetup --find` (never `--nooverlap`, which could return a racing hand's attachment as
this call's own), a census again, kernel verification of the device in the root helper
(`verify-loop`: `LOOP_GET_STATUS64` device and inode, no offset, size limit or read-only flag,
image owned by the invoking user), the loop queue's `discard_max_bytes` written 0 and read back,
then `nodiscard`. That queue setting is one-way for a loop device's lifetime, so a self-attached
device is detached and removed from the pool in one verified helper operation
(`detach-remove-loop`, `LOOP_CTL_REMOVE`) rather than returned trim-incapable, and a failed
removal is reported, never suppressed. Establishing loads and every launch re-prove a standing
mount and refuse by name a wrong backing, a second attachment, a foreign root, a read-only
mount, or more than one mount stacked at the image or slot point (table order is not stacking
evidence) (`reservation-image-identity-mismatch`), a discard queue or `discard` superblock option
(`reservation-image-discard-capable`), or quotas that are not simple
(`reservation-image-quota-mode`; ensure enables `--simple` when quotas are off, full qgroups
refuse with no fallback). Read-only loads only classify and run no privileged call, and an
establishing failure that only warned cannot launch anything: launch re-proves all of it.

Bind records live in `<control>/reservations/bind-records.json`, separate from the worktrees
image's. Only a missing path is absence: a symlink, directory or other non-regular record
refuses in both editions, and a reservation record must be a shape the binder could write (a
slot name, that slot as its subvolume, a normalized target naming the slot or its fenced
sibling under one of the project's slot roots), and a real directory (never an existing symlink
or non-directory) must stand at the bind's source and target, before any privileged bind; a root
unmounted while its slot binds live is simply mounted again beside them. A recorded slot
launches only when its mount-table identity (filesystem major:minor, recorded subvolume root,
inode 256, read-write, kernel-verified loop backing, simple quotas) matches, judged by target
as well as by name; a coordinator `box` or `shell-command --box` whose working directory is
inside a recorded slot is refused on the same check. A box landing elsewhere still has the
project writable, as coordinator boxes do: not writing into an unproven slot from there remains
the coordinator's responsibility. The other edition validates and renders the section
identically and keeps its readers, but every mutating, shell, image, and removal verb refuses
by name while the image applies on this host or reservation records exist, and any reservation sidecar (or a non-directory sidecars path) gates its writers even
without the key; this edition is the only writer.

## One image for every slot: the worktrees image

Instead of one image per slot, the opt-in `worktrees_image` section puts every slot of the project
in one sparse btrfs image, one subvolume per slot, so slots can reflink and snapshot between each
other and a per-slot qgroup limit (`slot_quota_bytes`) bounds each one. Mounting is kernel-only
(`sudo -n mount -o loop,compress=zstd:3,noatime`, run directly rather than through the per-slot
root image helper above; btrfs has no unprivileged FUSE fallback). Every command remounts the
image on load, and slot-writing commands refuse unless it is verifiably mounted, so a slot is never
written onto the host file system underneath an empty mount point. Scope the section to the hosts
that have the image with its `machines` list (see "Host-scoped sections").

Enabling takes three steps, in either order for the first two: create the image file
(`wrkslots worktrees-image create`, or `worktrees-image create --path <file> --size-bytes <n>`
before the section exists), add the `worktrees_image` section naming that file, then
`wrkslots worktrees-image mount`. Until the image exists and is mounted, slot-writing commands
refuse — including `create` — so run no slot command between enabling the section and mounting.
The image file is created owner-only (0600): it holds every slot. Its create order is the
NOCOW order above and, unlike a per-slot image, a failed `chattr +C` refuses the creation and
removes the new file: a zero-byte file first, `chattr +C`, truncation to size, then
`mkfs.btrfs`. NOCOW costs this image no compression overall, because the host file gives up
host compression while the btrfs file system inside compresses with `compress=zstd:3`; the
419 MB versus 119 MB measurement above is the per-slot ext4 cost.

`mount_at` chooses the layout:

- `binds` (the default): the image mounts at `<control>/.slots-image` and each slot subvolume is
  bind-mounted at its slot path, recorded in `<control>/.worktrees-image.json`. Validation slots
  stay at `worktrees/validate/<slot>` and are bound the same way. Every such bind is made private
  at creation, on every mirrored view of the slot path, so a mount namespace that starts later
  (a sandbox, a system service with a private mount namespace) does not inherit a copy that
  could pin the slot's removal; removal privatises again before unmounting, retries a busy
  unmount a bounded number of times, and otherwise names the processes and units still holding
  the mount. A bind an older version left shared becomes private at the next mount or removal,
  and config load never re-binds a slot whose removal is journaled or fenced.
  Config loads establish each bind under the bind-records lock, so two loads after a boot cannot
  stack two binds of one subvolume on a slot path. A stack left by an older version is reported by
  `wrkslots worktrees-image status` as doubled binds and repaired explicitly, never on load:
  `wrkslots worktrees-image collapse-binds` prints each doubled target and what it would do, and
  with `--apply` unmounts only the top copy of an identical stack (same device, root, source,
  fstype, options and propagation, in mount-id order), skipping and reporting a busy layer and
  exiting non-zero when anything was skipped. Run `collapse-binds --apply` BEFORE removing or
  relocating a doubled slot: removal unmounts only the top layer, and relocation re-stacks the
  bind at the source when its rename then fails, so a doubled slot must be collapsed first.
- `worktrees_dir`: the image mounts at the slots directory itself and agent slot subvolumes are
  its top-level entries; there are no per-slot binds and no bind records. Validation slots stay
  at `worktrees/validate/<slot>` in this layout too: their storage is the image's top-level
  `validate` directory (one subvolume per validation slot), bind-mounted as a whole at
  `worktrees/validate` by wrkslots. That is the layout's only bind, and `worktrees-image status`
  reports it. The agent slot name `validate` is reserved, because that top-level entry inside
  the image holds the validation storage. The image root is owned by the invoking user so slot
  creates and removal fences (renames of a subvolume) work without privilege beyond the mount
  itself.

Switch layouts with `wrkslots worktrees-image migrate-layout --to direct|binds` once no slot is
in use: it refuses on a live or unverifiable owner, a hold, any process found by the removal
census, an existing validation slot, or an entry in the slots directory that is not a recorded
slot. Going to `direct` unbinds every slot, deletes the stale host original a `migrate` kept
beneath each bind (the image copy is the slot), and mounts the image at the slots directory; the
configuration is rewritten only after every slot verifiably sits in the new mount, and on failure
the old layout is re-established with the configuration unchanged.

`quota_mode` chooses quota accounting for a new image: `simple` (the default) enables btrfs simple
quotas where kernel 6.7+ and btrfs-progs support them, falling back to full qgroups; `full` always
uses full qgroups. Mounting never changes an existing image's mode, and `wrkslots worktrees-image
status` reports the active mode (`none`, `full`, or `simple`). Convert an existing full-qgroup
image by hand while no slot is in use: `sudo btrfs quota disable <mount>`, then `sudo btrfs quota
enable --simple <mount>`, then re-apply each slot's `sudo btrfs qgroup limit <bytes> <slot>`
(disable drops the limits). Simple quotas only account extents written after they are enabled, so
existing slot data is under-counted - and a slot can sit over its nominal limit - until it is
rewritten.

When the image is unmounted (before the boot mount, or after a manual unmount) every slot path
looks missing, and a `git worktree prune` in a source repository would detach every slot's
worktree registration. Slots born in the image therefore carry `git worktree lock --reason "in
worktrees image"`, taken at create and at migrate. Removal drops only that exact lock, after its
fence and use census; a lock with any other reason still refuses removal. `worktrees-image status`
and `doctor` report image slots whose lock is missing (`worktrees-image-lock-missing`); take it by
hand with the same command until the slot is next migrated or recreated.

A failed mount at configuration load warns once per process on stderr (`wrkslots: WARNING:
worktrees image not mounted: ...`, the same grammar as the per-slot image warning) and leaves
stdout clean for JSON output; `wrkslots image status` and `wrkslots worktrees-image status` both
report the image's state and mount point. Reviving slot agents while the image is down would
start them in the bare mount points underneath, so mount the image before any restore runs. The
first wrkslots command does that as a side effect, but a boot-time restore should not rely on
ordering luck: install a unit that runs the mount first (the mount command follows the configured
`mount_at` layout):

```ini
[Unit]
Description=Mount the wrkslots worktrees image
Before=<your-restore-unit>.service

[Service]
Type=oneshot
RemainAfterExit=yes
ExecStart=wrkslots --project-root /path/to/project worktrees-image mount

[Install]
WantedBy=default.target
```

Order your restore unit `After=` this one (or rely on its `Before=`), so a failed mount is a
failed boot step with a journal entry, not a team revived into empty directories.

A service unit's PATH often lacks the sbin directories, so wrkslots looks for each sbin tool it
runs without sudo on PATH first, then in `/usr/sbin`, then in `/sbin` (#2659). These are exactly
`btrfs` (the worktrees image's `inspect-internal` probes: the image status's quota mode and the
qgroup telemetry) and the per-slot image's `mkfs.ext4`, `e2fsck` and `resize2fs`; every other
program runs by the name it is given. A tool found in none of them still fails, and the error names
every place searched; only the qgroup telemetry, which is documented as unavailable on any failure,
reads a missing `btrfs` as unavailable. Privileged commands pass the bare name to `sudo -n`, which
resolves it through its own secure path, so their command lines are unchanged. An unprivileged
`btrfs` read run under removal supervision is journaled with its resolved path, which is also the
command line of the process it starts.

### Reclaiming a bound slot: the reclaim marker

Every command, read-only ones included, re-binds each recorded bind whose target is not mounted in
its own mount namespace. A reclaimer unmounts a slot's binds and then drops the slot's bind record,
and any command that runs between those two steps would bind the slot again and pin the checkout
being removed. To prevent that, every reclaimer holds the slot's reclaim marker,
`<control>/RECLAIM.<slot>.lock` (beside `.worktrees-image.json`), for the whole reclaim. That
includes wrkslots' own unbind and removal, and any tool outside wrkslots that retires a bound
checkout. Bind establishment leaves a slot alone while its marker is held. That covers config-load
healing and `worktrees-image mount` in both editions.

What counts is a held flock, not the file. The reclaimer holds an exclusive `flock` on the open
marker. A reader opens the marker read-only, never creating it, and tries a non-blocking shared
flock:

- if the flock is blocked, the marker is `live` and the slot is skipped: no bind, no privatise,
  and no record write;
- if the reader gets the flock, the marker is `stale`. The reader releases it at once and binds
  as before;
- anything that is not an openable regular file is `unverifiable` and is honoured as live.

The JSON payload is for diagnostics only, and no reader requires it: `kind`
(`wrkslots-bind-reclaim`), `version` (1), `slot`, `pid`, `started_at` (UTC), and free-text
`writer`. `worktrees-image status` lists every marker with its state. The name ends in `.lock`
because every reader skips `*.lock` files in the control directory, so a reader that does not
know the marker ignores it entirely. A `*.journal` name would count as registry state.

A reclaimer outside wrkslots follows the same four steps wrkslots does:

1. Before the first unmount, open the marker with `O_RDWR|O_CREAT|O_CLOEXEC|O_NOFOLLOW` and mode
   0644, and take `flock(LOCK_EX)`. Then check that the path still names the inode you locked
   (compare `fstat` with `lstat`), and reopen if it does not. Write the payload, and keep the
   descriptor open.
2. Unmount the slot's binds, outside any lock.
3. Take `flock(LOCK_EX)` on `<control>/.worktrees-image.json.lock`. Under it, load the record,
   remove the slot, and write the record atomically: a unique temporary name, fsync, rename, and
   fsync of the directory. Then unlink the marker, still holding its flock, and release the
   records lock. Only constant-time work belongs under the records lock.
4. Close the marker descriptor.

To abandon a reclaim and keep the record, unlink the marker while still holding its flock, then
close it. Binds then behave as before. If a reclaimer crashes, the kernel releases its flock. Its
marker file stays but is stale, so the slot is re-bound exactly as an interrupted removal always
was, and the next reclaim of that slot reuses the file. wrkslots never deletes a marker it did not
write. A tool that clears its own stale markers takes `flock(LOCK_EX|LOCK_NB)`, checks that the path
still names the locked inode, and unlinks while holding the flock; a reclaimer that opened the old
file meanwhile fails step 1's inode check and reopens. A live marker has no maximum age, because
liveness is the flock, not a clock. Take the marker before the records lock, never after: a
holder of the records lock tests markers without waiting.

## Running commands and agents inside a slot's box

`wrkslots run SLOT -- COMMAND` runs COMMAND boxed to one slot. The box does not depend on how the
slot is stored: a plain-worktree slot and an image-backed slot get the same limits and the same
view, and an Eden slot gets that view under `userns` with its own extra rules below. Only the
location of the slot's private state differs (`state.img` for an image slot,
`<control>/slot-state/<type>/<slot>/` for a plain slot). Nothing is written to host configuration.

**What the box is for.** It is an accident boundary for cooperative but sloppy agents: it keeps
an agent's writes (stray checkouts, build output, junk files, edits to the wrong tree) inside its
slot and the paths it was given, and out of the real home directory and the host `/tmp`. It is not
a security boundary, and not containment against a hostile or racing agent running as the same
user. What each mode leaves open is listed under "Limits of the box" below.

- **Limits.** The calling process joins a transient systemd user scope inside the slot's own slice,
  `wrkslots-<slot>.slice` below `wrkslots.slice`, and then execs COMMAND. Memory, CPU, task, and IO
  limits (`--memory-max`, `--memory-high`, `--cpu-quota`, `--tasks-max`, or
  `configuration.sandbox.limits`) apply to the slice, so every command run against the slot shares
  one budget. When the caller is already inside a slice (a harness's own sandbox slice, for
  example), the slot's slices are created inside it: wrkslots never moves a process out of an
  enclosing slice.
- **Process identity.** The calling process joins its scope through the user manager's D-Bus
  API and every step after that execs, so COMMAND keeps the caller's PID and stays a child of
  the caller. A terminal multiplexer that only starts agents in a pane whose own shell is at its
  prompt keeps working (except with `root` isolation; see below). That placement can fail or
  time out, though, and the default then falls back to `systemd-run --scope`, whose monitor
  never execs COMMAND, so the PID changes. `--require-in-place` refuses by name instead. The
  check runs at spawn rather than trusting an earlier proof that D-Bus was up, which matters to
  a caller that pinned the PID it spawned, such as a headless agent wrapper restarting a harness
  days after it proved the slot. `WRKSLOTS_DENY_LOG` goes the same way, since strace in front
  of COMMAND would be the process the caller pinned: the variable is dropped from
  COMMAND's environment however it arrived, with a note when it was enabled, so run without the flag to trace
  denied writes. The promise covers the scope placement and that wrapper: `root` still execs
  `sudo` in front of COMMAND.
- **Isolation** (`--isolation`, `configuration.sandbox.isolation`):

  | Mode | Limits | File-system view | Needs |
  |---|---|---|---|
  | `userns` (default) | yes | built in an unprivileged user and mount namespace | unprivileged user namespaces |
  | `root` | yes | the same view, built by a short-lived `sudo -n` launcher in a plain mount namespace, then privileges dropped | passwordless `sudo` |
  | `cgroup` | yes | none: the host file system as is | nothing more |

  The view is sealed before COMMAND runs: the helper sets `no_new_privs`, so a setuid step
  (`sudo`, a harness launcher's seteuid) fails inside the box exactly as it does under `userns`.
  `root` exists for tools that refuse user namespaces or need host-visible processes, not for
  setuid. The launcher enters the slot's scope first (so the cgroup is inherited), checks that
  `sudo -n` will not prompt, and feeds the helper its spec on stdin (no spec file exists, so
  there is nothing for a racing process to swap). The helper takes your identity from sudo
  (`SUDO_UID`, `SUDO_GID`) cross-checked against the sudo parent process, and refuses a spec
  that disagrees. It switches to your uid, gid, and supplementary groups at once, keeping only
  `CAP_SYS_ADMIN` while it builds the view (so a FUSE mount you own stays reachable), then drops
  that capability too, seals, and execs COMMAND. One consequence: sudo stays in front of COMMAND
  and relays a private terminal to it. A terminal multiplexer therefore sees only `sudo` as the
  pane's foreground process. It can neither start an agent in such a pane nor detect one, so an
  agent launcher runs the boxed harness itself (`shell-command SLOT -- HARNESS ...`) and tracks
  it without the multiplexer's agent start.

### The view

With `userns` or `root` isolation, COMMAND sees the view below. An Eden slot is the exception in
that sentence: its view exists under `userns` alone, and a direct `run` under `root` refuses it
rather than building anything, because the root helper accepts none of the Eden view's keys. Use
`cgroup` when Sapling needs its store, since limits alone leave the host file system as it is, or
`userns` for the confined view.

1. **A fresh `/tmp`**: an empty tmpfs (mode 1777, `tmp_size`, default `16G`) for this launch only,
   discarded when COMMAND exits. `TMPDIR` is `/tmp`.
2. **`$HOME` as a per-slot layer.** A persistent, private, writable directory from the slot's state
   is mounted over `$HOME`. With `home: ro` (default), every top-level entry of the real `$HOME`
   appears in it as a **read-only** bind mount of the real entry, with its submounts. Nothing is
   copied, and `~/.config`, `~/.local/bin`, and the rest stay readable. Symbolic links are recreated
   as links. Other mount paths that expose the same directory (for example the file system that
   `$HOME` is bind-mounted from) are made read-only too, even with `protect_system: false`, so the
   view offers no writable path into the real `$HOME` except `home_shared` (see "Limits of the box"
   for what a determined process can still reach). New top-level files land in the layer. A harness that
   rewrites its state file with a temporary file and a rename therefore works, and each slot keeps
   its own copy.
   - `home_private_files` (default `.claude.json`): top-level files seeded **once** into the layer as
     a private, writable copy, instead of being bound read-only.
   - `home_private` (default `.cache`, `.buck`): per-slot, persistent, writable directories. A
     top-level entry is simply part of the layer; a nested one is bound from the layer over the
     real path.
   - `home_shared` (default `.claude`, `.codex`, `.muse`, `.gemini/antigravity-cli`,
     `.config/muse`, `.config/opencode`, `.local/share/opencode`, `.local/state/herdr`,
     `.local/share/muse`, `.cargo/registry`, `.cargo/git`): bound **read-write** from the
     real `$HOME`, so an agent keeps its login, settings, and transcripts, and cargo can
     fill its package caches (`~/.cargo/bin` and
     `~/.cargo/config.toml` stay read-only on purpose; a project that pins a toolchain version
     may also need the toolchain manager's home directory here so it can install that version;
     the literate configuration names it). agy gets only its
     `.gemini/antigravity-cli` store (login, settings, conversations, presence locks), never
     the whole `~/.gemini`. Missing paths are skipped and never created in the real `$HOME`, so
     where `~/.gemini` exists without that store, sign in to agy outside the box first (the
     parent stays read-only). Only the named paths are writable; the rest of `~/.config`,
     `~/.local`, and `~/.gemini` stays read-only. **These directories hold harness
     settings and hook files that run later outside any box**, so an agent that edits them affects its unboxed runs.
     A project that already spells out `home_shared` keeps that list, so a newly
     defaulted harness store is added there by hand.
   - `home: hidden` binds only the `home_expose` paths (default `bin`, `.local/bin`) read-only
     into the layer, plus the shared and private paths, and covers the aliases with empty tmpfs.
3. **The wrkslots control directory stays read-only**, whatever `protect_system` says: the
   registry, journals, and every other slot (including other slots' image mounts) can be read but
   not written. Other slots' private `$HOME` layers (`<control>/slot-state`) and the image
   directory (`<control>/slot-images`) are masked. The owner verbs that write the registry
   (`adopt`, `heartbeat`, `write-handoff`, `finish`, `release`, `transfer-owner`) relay to the
   host instead, as "Owner verbs inside a slot box: the host relay" below describes; other
   registry commands that write still run outside the box, for example from the coordinator.
4. **Writable binds**: the slot, its checkouts (the Git common directories they commit into, or an
   Eden checkout at its mount outside the slot), the project's blessed `outputs`, and `read_write`
   paths.
   `outputs` (default `ai_docs`, `experiments`) are relative to the project root, the primary
   checkout that holds `.wrkslots.yml`, and are skipped when missing. `read_write` entries are
   absolute paths; a leading `~` and `$USER` or `$HOME` are expanded, so a project can name a
   per-user credential staging directory as `/var/.../$USER/...`.
5. **Masks** (`home_hidden`, default `.ssh`, `.gnupg`, `.aws`, `.azure`, `.kube`,
   `.docker/config.json`, `.netrc`, `.git-credentials`, `.pgpass`, `.arcrc`,
   `.config/gh/hosts.yml`, `.config/gcloud`): a directory shows as an empty read-only directory
   owned by you, and a file reads as empty (`/dev/null`). This applies under `$HOME` and its
   aliases.
6. **Everything else read-only** with `protect_system` (default), except `/proc`, `/sys`, `/dev`,
   and `/run/user` (the user bus there is what `systemd-run --user --scope`, `busctl`, and terminal
   multiplexers need). Each mount keeps its own `nosuid`/`nodev`/`noexec`/atime flags. A mount that
   cannot be made read-only while you could write to it refuses the run.

An **Eden slot under `userns`** gets three extra rules. The shared host daemon configuration
directories under `$HOME` (the directories through which every host checkout is listed), every
other slot's
`.eden-state`, and the checkout's host backing store are masked, so the lane sees only its own
checkout and its own `.eden-state`; the backing store's mask leaves a bare shared-directory
skeleton (an empty `.hg/store` and an empty `requires` on a per-launch tmpfs) so the lane's own
`sl root` still works, while no host store file can be read; Sapling commands that read the store
— status, diffs, commits — therefore don't work in this view yet (#1567), which is what `cgroup`
is for. The namespace is also re-rooted on a
tmpfs owned by the boxed user (the old root is cloned entry by entry and detached before COMMAND
starts) and any still root-owned ancestors of the checkout and its backing are covered the same
way: Sapling walks those ancestors checking that each is owned by the user or by root, a check a
host root-owned directory always fails inside a user namespace, which is what made `eden info`
exit 77 before this view existed. With `--checkout-alias PATH` (`run` and `shell-command`), the
slot's own Eden checkout is bound a second time at `PATH`, writable, for tools that expect the
checkout at a fixed location; `PATH` must be an existing empty directory on the host (created
once by the host owner) or a path below the box's fresh `/tmp`, where the view creates the
mount point in its own tmpfs at any depth, and a missing host
directory is refused naming the `sudo mkdir` that creates it. Validation is the view's own in
both editions, and
it judges where the path really leads: a directory one of the masks above would cover refuses,
because masks land last and would quietly take the bind away, and so does a symlinked parent that
leads into `/tmp`, the slot or the checkout. That matters more now that a launcher may make the
alias a lane's working directory rather than an extra path beside it.

`shell-command` runs that validation before it prints, and its JSON
names `cwd` for every slot plus `checkout` and `checkout_alias` for an Eden one, with `run --cwd`
in the printed line (#3195 agentctl-eden-slot-launch), so a launcher never guesses the mount from
the slot directory. The type comes from the record too (#3132 slot-type-launch): slot names are
unique across types, so `shell-command` and `run` take the record's own type when you omit
`--slot-type`, refuse a type the record doesn't hold, and carry the held type in the JSON
(`slot_type`, which a coordinator box doesn't have) and in the printed `run` line. A launcher
therefore judges what it may bind from evidence rather than from a mismatch it never asked for,
and agentctl uses that evidence to refuse a validate lane by name, since a lane bound to one
couldn't finish its lifecycle. The image verbs keep their agent default, because they address
storage by type and name instead of asking a record. Both editions answer `shell-command` the
same way, and the other edition's loader judges
an Eden backing by the Eden rule rather than the Git sibling one, so one Eden slot can't refuse
another slot's launch. A direct `run` shares the one-Eden-checkout guard, since the view keeps
one mount and a second would silently lose a checkout, and a direct `run` under `root` refuses
an Eden slot outright, as above. Root stays printable from `shell-command` alone, because
agentctl's other edition may still coerce a non-relay harness's write-sandbox root launch to
`userns` after this call; the Python edition doesn't implement `write_sandbox` at all, so it
refuses a profile declaring that key instead, and each edition then refuses everything that
remains root itself, before it creates a record or a pane. The Eden daemon keeps running
outside the slot's caps either way (#1423).

`env` adds variables to COMMAND's environment (a leading `~` in a value is your `$HOME`). The
network is not changed. Commands that need a path this view hides should list it in `read_write`
(writable) or rely on the read-only view. A project located under `/tmp` loses everything except
its bound paths behind the fresh `/tmp`.

`wrkslots run SLOT --print -- COMMAND` shows the scope, slice limits, environment additions, and
the helper command (for `root`, the view spec) without running anything.

`wrkslots run SLOT --place-only [--format json]` is for a caller that creates and owns its own
transient scope instead of letting `run` create one. Run it before creating that scope, from the
caller's own cgroup. It reads the caller's slice once, derives the all-slots and slot slices from
that single reading, applies the limits to exactly those two names, and prints the enclosing,
all-slots and slot slice names (`enclosing` is `null` when the caller is in no slice). It joins no
scope and runs nothing. Reading the slice again from inside the new scope would instead nest a
second `…-wrkslots-<slot>-wrkslots…` tree. `--deadline-monotonic-ns NS` bounds every
`systemd-escape` and `systemctl` call by an absolute `CLOCK_MONOTONIC` time; a call still running
at the deadline is killed and the command is refused.

From inside that scope, `wrkslots run SLOT --in-scope UNIT --expect-slices JSON --isolation root
-- COMMAND` enters the slot's box in place. `JSON` is the object `--place-only --format json`
printed. The command first checks that the three names are this slot's and that this process's
cgroup below the user manager is exactly the slot slice's path followed by `UNIT`; it never reads
the slice again. It then runs the ordinary `root` steps (the `sudo -n` probe, the private layer, the
child environment, the 0600 spec, the root helper) and execs. It creates or joins no scope and
applies no limits. `--closed-set` makes the per-run `--home-shared`, `--home-private`, `--output`
and `--read-write` options replace the configured lists (absent means none) and leaves the slot,
its Git directories and the view's other extra roots read-only, so the writable set is exactly what
the options name plus the private layer and `/tmp`; it refuses `--no-protect-system`. A closed set
with `--home-private .cargo` gives COMMAND a private, writable `~/.cargo` in the slot's state
instead of the real one. Adding `--print` verifies the placement the same way, writes nothing into
the slot's state, and prints one JSON object with the view, its complete writable set (`writable`)
and the helper argv. The report alone enforces nothing: pass its `writable` object to the real
entry as `--expect-writable JSON`, and the entry compares its own complete writable set with it,
before writing any private state and again from the view it is about to build, and refuses on any
difference instead of entering the box.

`--git-config-policy isolated` (with `--in-scope` only) hides the default Git configuration
locations from COMMAND: `$HOME/.gitconfig` and `$HOME/.config/git` under `$HOME` and every other
mount path that exposes it, and `/etc/gitconfig`. The list is fixed; the option takes no path. An
existing file reads as an empty read-only `/dev/null` and an existing directory as an empty
read-only directory, for COMMAND's whole lifetime. A missing location is refused: a mount needs an
existing mount point, and wrkslots never creates one at a Git configuration location on the host,
so nothing could keep out a file created there while COMMAND runs. A symbolic link at a location,
or a parent directory reached through one, is refused rather than followed, and so is any failure.
After the view is
built and before COMMAND starts, the helper checks every location again and refuses unless each
shows exactly that outcome. The slot's Git lookup that runs before the view also changes: it runs
`/usr/bin/git` (refused unless root owns it and only root can write it) with a fixed environment
instead of `git` from `PATH` with yours. The policy covers the default locations only; a
`GIT_CONFIG_*` or `XDG_CONFIG_HOME` variable in COMMAND's own environment, and each repository's
own configuration, are not changed. `--print` reports the masks as one `masks` object (the complete
ordered list, the policy and its locations), separately from `writable`; pass it to the real entry
as `--expect-masks JSON`, which is compared whole, at the same two points as `--expect-writable`.

### Limits of the box

The box stops accidents, not a process that sets out to leave it:

- **The user bus.** `/run/user` stays writable, so a boxed process can ask the user's systemd
  manager to start a *service* (`systemd-run --user` without `--scope`, or `systemctl --user
  start`), which runs outside the box and outside the slot's slice. `systemd-run --user --scope`
  keeps the command inside.
- **`root` isolation** runs COMMAND with your uid and no user namespace, sealed with
  `no_new_privs` before it starts: setuid programs gain nothing inside, so `sudo` and any
  launcher seteuid step fail, exactly as under `userns`. What `root` removes is the user
  namespace, not the seal — that is for tools that refuse user namespaces or need host-visible
  processes. It shares the host's PID namespace: a process in the box can reach the real file
  system through `/proc/<pid>/root` of any of your processes outside it, and can ptrace them.
  A PID namespace would close that, but harness launchers that talk to your systemd manager fail
  inside one (the bus cannot identify a peer in another PID namespace). Read this plainly: the
  box is an accident boundary for cooperative but sloppy agents — it keeps junk out of your real
  home directory and the host `/tmp` — not a security boundary; a hostile or racing process
  running as you can still find ways to leave it.
- **`userns` isolation** runs COMMAND in a user namespace, where setuid programs gain nothing and
  host processes cannot be ptraced or entered through `/proc/<pid>/root`.
- **`home_shared` and `read_write` paths are writable by design**, and harness settings and hooks
  kept there run later outside the box.
- **Git directories are writable** so commits work, which includes the shared common directory of
  a linked worktree: a boxed process can write `.git/hooks/*` (and `config`), which Git runs later
  in other checkouts of the same repository, outside the box.
- **`cgroup` isolation** applies limits only.
- **Sibling slots stay readable.** The control directory is bound read-only,
  not hidden: the registry, the event log, and every other slot's checkout
  below it can be read from inside a box. What the view masks is each other
  slot's private state (`slot-images`, `slot-state`, `box-state`, which hold
  private home layers) and the `home_hidden` credential paths. The box stops
  a boxed agent from writing its neighbours, not from reading them.
- **Memory has no ceiling of its own unless one is configured.** The slot's slice
  carries `TasksMax` (default 8192, dropped when the configured value is null) and a
  `CPUQuota` only when `limits.cpu_quota` or a matching `limits.slot_cpu_quotas` prefix sets
  one. `MemoryMax` and `MemoryHigh` are written only when `limits.memory_max` and
  `limits.memory_high` are set, and both default to unset, so a slot's slice without them
  leaves its own `memory.max` and `memory.high` at `max`: one runaway agent can use memory
  until it reaches the nearest ceiling above it. That is the host's memory unless
  `limits.all_slots_memory_max` caps the parent `wrkslots.slice` (a ceiling the slots share
  together, not one each), or the enclosing slice the slot's slices are created in carries
  its own. Set `memory_max` (swap is then disabled for the slice) and usually `memory_high`
  where one agent must not take the shared budget. Read what a running slice really carries
  from the unit name the manager reports, not one built by hand: the slot name is escaped
  (a dash becomes `\x2d`), a slot that is not an `agent` slot gets a `<type>:` label, and a
  caller already inside a slice puts its own name in front. Find the unit with `systemctl
  --user list-units '*wrkslots*.slice'`, then `systemctl --user show <unit> -p MemoryMax -p
  MemoryHigh -p CPUQuotaPerSecUSec -p TasksMax`.
- **A coordinator box can write the registry and every slot, by design** (see "Boxing a
  (sub)coordinator"). It is the one box in which the "registry is read-only" rule does not hold.
  It cannot box a command into a slot itself (`wrkslots run` refuses there, because the
  coordinator box hides every slot's private state); slot agents it launches through agentctl
  start in their own terminal panes, outside the coordinator box.
- **The box's own identity is an environment variable.** A process that deliberately sets
  `WRKSLOTS_BOX`, or forges a mount table, can change how image commands and the slot-in-use
  census treat it; that is outside what the box guards against. Real use of a slot (a working
  directory or an open file inside it) is still found either way.

### Owner verbs inside a slot box: the host relay

The control directory is read-only inside a slot box, so the owner verbs
cannot write their events there directly. Six verbs relay to the host
instead: `adopt`, `heartbeat`, `write-handoff`, `finish`, `release`, and
`transfer-owner`. Inside a slot box each of them runs on the host through
the user manager, with the same arguments, output, and exit status as a
direct run. The host proves the caller from the relay pipe itself: a live
holder process descended from the slot's recorded owner inside the slot's
own cgroup slice, rechecked under the control locks. A relay for another
slot, a forged or dead owner, a wrong generation, or a coordinator claim
(`--reopen`, `--coordinator-pid`, `--coordinator-authorized`, spelled any
way the argument parser accepts) refuses. Every relay is logged with slot,
argv, and verdict in `<control>/relay-log/<machine>.jsonl` (rotated at
1 MiB). When the user manager is unreachable the verb refuses and names the
remediation: run it from the coordinator or restore the user manager. Other
verbs keep their direct behavior, and a coordinator box never relays.

**Finish from inside the box.** `finish` is the one relayed verb that
judges a checkout, and it needed the relay for two reasons that fed each
other: inside the box it cannot take the configuration lock (the control
directory is read-only, so it refused with `Read-only file system`), and
from outside it demands the recorded owner in the caller's process
ancestry, which cannot hold because the owner is the process inside the
box. The relay keeps both halves of the proof (a live owner, and a holder
descended from it inside the slot's slice) and moves the write to the host.
Nothing weakens for a slot outside a box: there `finish` runs directly and
still demands the owner in the invoking ancestry, the generation, a clean
tree, per-commit accounting, the recorded remote identity and the recorded
paths, and the host writes the same event and handoff record a direct run
writes. The host runs Git against the slot's own checkout, whose
repository-local configuration the boxed agent can write (see "Limits of
the box": the shared Git directory is writable); relaying finish doesn't
widen that, because removing the slot from the coordinator reads the same
checkout the same way.

**Slots created offline.** A slot created with `create --offline-reason`
declared its remote unreachable and recorded the reason in the
`slot-created` event's evidence. That declaration now carries past create:
`finish`, `recover-unbound-owner`, the `slot-blockers` listing, and the
re-check removal runs after a finish make no remote probe for such a slot (no
`ls-remote`, no fetch), where they used to turn the declared condition into a
`checkout-unsafe` refusal that nothing the agent did could clear. The declaration is read from the
registry's verified event log, which a slot box can't write, matched to this
slot's lifetime by its creation time. A registry without an event log, an
unreadable log, or a slot created online reads as online, and an online slot
keeps today's authoritative checks: finish fetches the remote and refuses
when it can't.

What stands in for the remote listing is deliberately weaker, and is named
rather than hidden. A commit counts as landed when the checkout's recorded
landed ref contains it (or an equivalent patch), as open when a remote-tracking
ref the checkout already holds contains it, and as unaccounted otherwise.
Those refs are the checkout's own record of what its remote acknowledged, so
the agent can write them: a forged ref can only mislead finish about the
agent's own work, never reach anything it couldn't already reach, but it is
not the proof a fresh listing is. An unreachable remote is never read as
containment. Finish still refuses an offline slot when:

- a commit is neither landed nor contained in a recorded remote-tracking ref
  (the refusal names the commits and the remedy: publish and refresh those
  refs where the network is reachable, for example `git push` and `git fetch`
  in the checkout through the team's network route, or rerun with
  `--discard-unaccounted`, which keeps the commits in a verified local bundle
  and records their SHAs);
- the remote's configured URL no longer matches the digest recorded at
  create;
- the tree is dirty, a Git operation is unfinished, or the generation, agent
  or owner proof is wrong, exactly as for an online slot.

The handoff of an offline slot carries one added limitation line, so whoever
reads it later sees that no remote probe was made and why: the line says
`finish made no remote probe` for a finish and `recovery made no remote probe`
for the handoff `recover-unbound-owner` records.

The relaxation covers only those judgements. Removal still salvages the
checkout's commits, and that step still asks the remote: the Python edition
tries, and when the remote doesn't answer it keeps a verified local archive of
the checkout's commits and prints `WARNING: remote salvage did not complete for
checkout <name>; using verified local archive` instead of refusing. The other
edition doesn't salvage a checkout that isn't fully published at all, and
refuses it with "salvage stays with the Python edition for now"; remove such a
slot with the Python edition.

### Configuring the box

`init` writes the full `sandbox` section, every default spelled out, into a new project's
configuration; `init --sandbox-isolation userns|root|cgroup` chooses its `isolation` at the same
time. An existing project keeps what it has; `wrkslots sandbox write-defaults` adds every
missing key (and missing `limits` key) without changing present keys or anything else.
`wrkslots sandbox show-config` prints the effective settings as JSON. Unknown keys are refused.

```yaml
sandbox:
  isolation: userns
  home: ro
  home_shared: [.claude, .codex, .muse, .gemini/antigravity-cli, .config/muse,
                .config/opencode, .local/share/opencode, .local/state/herdr,
                .local/share/muse, .cargo/registry, .cargo/git]
  home_private: [.cache, .buck]
  home_private_files: [.claude.json]
  home_hidden: [.ssh, .gnupg, .aws, .azure, .kube, .docker/config.json, .netrc, .git-credentials,
                .pgpass, .arcrc, .config/gh/hosts.yml, .config/gcloud]
  home_expose: [bin, .local/bin]
  outputs: [ai_docs, experiments]
  read_write: []
  env: {}
  tmp_size: 16G
  protect_system: true
  coordinator_writable: worktrees
  limits: {memory_max: null, memory_high: null, cpu_quota: null, tasks_max: 8192,
           io_weight: null, all_slots_memory_max: null, all_slots_cpu_quota: null}
```

This is the shape only: in the file, each list is written one item per line with a comment above
every key, because the reader does not accept a flow collection spanning lines.

Per-run options override it: `--isolation`, `--home`, `--tmp-size`, `--env NAME=VALUE`,
`--no-protect-system`, and the limit options replace values; `--home-shared`, `--home-private`,
`--home-hidden`, `--home-expose`, `--output`, and `--read-write` add to the configured lists.

### Starting an agent in a slot

`wrkslots shell-command SLOT [--isolation MODE] [--require-in-place] [--read-write PATH]
[--format json] [-- COMMAND...]` prints one exec-only command line that replaces an interactive
shell with `wrkslots run SLOT -- $SHELL -i` (or, with a COMMAND, with that program boxed; the
pane then closes when it exits). It uses the real interpreter's absolute path, because a wrapper
that forks would change the PID, and it adds nothing to the shell's environment.
`--require-in-place` and each `--read-write` path are passed through to `run` only when asked
for, so a caller that asks for nothing new gets the line it always got.

With `--format json` it also prints the slot directory, the record's slot type, the effective
isolation, the landing directory (`cwd`), plus the checkout and alias for an Eden slot, and
`argv`: the
same command as words, without the shell's leading `exec`, since that's a builtin rather than a
program. A launcher that spawns a process itself should spawn `argv` rather than parsing the
line or rebuilding `run`'s words, because rebuilding loses the interpreter the line was careful
to name. The command stays last, behind the one `--`, so the launcher can append its own launch
arguments after it at every spawn. An agent launcher runs it in a fresh terminal pane,
waits until the pane's own shell PID is again the foreground shell inside a wrkslots slice,
registers that landing directory as the agent's working directory, and then starts the harness.
Agentctl binds lanes to agent slots only, so a validate slot refuses there by name; run a command
in its checkout with `wrkslots run` instead. The
agent and everything it runs stay in the slot's box. Under `root` isolation the launcher instead
runs the COMMAND form with the harness, because the multiplexer cannot start an agent behind sudo.

### Boxing a (sub)coordinator

A coordinator agent creates slots and launches its own subagents into them. It needs the registry
and the slots writable, which no slot's box allows, but it should not be able to write anywhere
else in `$HOME`. `wrkslots box` gives it that box, for any wrkslots project:

```sh
wrkslots box --isolation root --cwd worktrees -- claude      # from the project root
wrkslots shell-command --box --cwd worktrees --format json  # the same, for launchers
agentctl start lead --harness claude --cwd PROJECT/worktrees --project-box --box-isolation root
```

The view is the one `run` builds, with the same flags and defaults, but with no slot and a
different writable set, chosen by `--writable` (default `configuration.sandbox.coordinator_writable`,
else `worktrees`):

| Scope | Writable besides home_shared, outputs, read_write, and /tmp |
|---|---|
| `worktrees` | the managed worktrees directory: every slot, the registry and journals, slot images and state, validate slots; plus the Git directories slots commit into (the project root's repository with its `modules/` and `worktrees/`, every repository directly below the project root, and every repository an active slot uses) |
| `project` | the whole project root, plus Git directories outside it |

In both scopes the agentctl registry in the working directory (`.agentctl`, agentctl's default)
is writable, so the coordinator can launch agents; it is created if missing. A project that keeps
validation logs or other coordinator output outside the worktrees directory either chooses
`project` or lists those paths in `read_write`. Everything else under `$HOME`, including sibling
projects, stays read-only, and the `home_hidden` credentials stay masked.

`$HOME` is the box's own persistent private layer, `<control>/box-state/NAME/home` (`--name`,
default `coordinator`; agentctl uses the agent name), built exactly like a slot's; other boxes'
and slots' private layers are masked. `/tmp` is fresh per launch. Limits apply to the box's own
slice, `wrkslots-box-NAME.slice` below the all-slots slice.

**Image slots and mount propagation.** A coordinator that creates an image slot needs its mount to
be real on the host: workers launched into the slot must see it, and so must the coordinator. Two
rules make that work:

1. A coordinator box receives host mount events (slave propagation) under the worktrees
   directory, so an image slot mounted on the host after the box started appears inside it.
   Everywhere else its mounts are private: a mount made elsewhere on the host is not visible in
   the box. Nothing mounted inside any box ever reaches the host.
2. When `wrkslots create`, `remove`, `image mount|unmount|convert|grow|trim`, or any other command
   mounts or unmounts a slot image from inside a coordinator box, the mount runs in the host's
   mount namespace, as a transient service of your systemd user manager (`systemd-run --user
   --wait --pipe`), which starts the same root image helper through `sudo -n`. The helper checks
   every path again there. The result is verified in the host's mount table, read through the
   same user manager, because the box's own table can keep copies of a slot mount the host has
   already removed. Such a copy would keep the loop device bound (or the FUSE server running), so
   after unmounting, wrkslots replaces the empty mount-point directory with a fresh one on the
   host; the kernel then detaches every copy of the old mount, in every namespace. Removing or
   renaming a slot's mount-point directory happens on the host too. Unmounting is idempotent, so a sequence interrupted halfway is
   finished by running the command again. This works from `userns` boxes too, where sudo itself
   cannot run. If the user manager is unreachable from the box, image commands fail with a
   message saying so; create image slots outside the box in that case.

A slot's box keeps all its mounts private, as before: it needs no mount made after it started,
and it refuses to mount, unmount, convert, or remove slot images (a mount made on the host would
be invisible to it). Run those from outside the box or from a coordinator box.

**Subagents start outside the box.** A worker the coordinator launches through a terminal
multiplexer (`agentctl start --slot`) runs in a pane whose shell the multiplexer's server spawns,
outside the coordinator's box and slice. The worker then boxes itself into its own slot. The
coordinator's box needs only the multiplexer's socket, which is under `/run/user` or in the
shared harness state.

**Harness trust prompts.** A harness that asks whether to trust a folder (Claude, Codex) asks
once per box: Claude keeps the answer in the box's private copy of `~/.claude.json`, Codex in the
shared `~/.codex`. agentctl stops at the prompt for a human to answer.

### Builds with a shared action cache

A build tool whose outputs are materialized on demand keeps only the final outputs in the slot.
For example, Buck2 with `materializations = deferred` and remote execution or a remote action
cache: intermediates stay in the cache, outside every slot, and a second slot building the same
targets gets cache hits without downloading intermediates. The daemon's own state (`~/.buck`) is
one of the private `home_private` directories. Without a remote cache, every intermediate
output is written inside the slot's image.

### The machine-wide guard

`wrkslots limits apply --memory-fraction 0.8 --cpu-fraction 0.9` applies runtime (reboot-cleared)
ceilings to the user's whole `user-UID.slice` through `sudo -n systemctl set-property --runtime`,
so every process the user runs shares one outer bound, including agents that a harness moves
into a slice of its own. `wrkslots limits show` prints the current values; `clear` removes them.

## Registry locks and waiting

Every command that reads or changes the registry takes the project's registry lock: readers
(`status`, `doctor`, `audit`, `unpushed`) share it, and a mutation (`create`, `adopt`, `remove`,
`heartbeat`, ...) takes it alone. `--wait-lock SECONDS` says how long a command waits for it
before refusing as busy. By default a mutation waits 30 seconds, a top-level reader waits
300 seconds, and a heartbeat waits the shorter of 10 seconds and a third of its slot's
time-to-live; an explicit `--wait-lock 0` fails immediately. A refusal names the lock, how long
the command waited, and whether shared readers, an exclusive holder, or another waiting writer
held it, and says to retry.

A mutation that is waiting for the lock announces itself, and a reader that arrives after it
waits behind it instead of joining the readers already inside, so a steady stream of
overlapping readers cannot hold a mutation off: it waits at most for the readers that were
already reading. The announcement is a lock on `ACTIVE.global.intent.lock` in the control
directory, held only while the mutation waits, and for at most 240 seconds in the drain phase:
past that the mutation drops the announcement and refuses by name, so one wedged reader cannot
block every new reader for a long deadline. The file may stay behind and means nothing on
its own; a mutation that dies drops its lock with its process. A reader never barges past a
waiting mutation on a timer. The one exception is a proven re-entrant child: while a process
holds the shared lock, subprocesses wrkslots spawns for it carry a one-generation token, and a
direct child presenting it with unchanged parentage reads alongside its parent. A release that
does not know the announcement file reads and writes as it always did, so mixed releases on one
registry never wait for each other indefinitely, though an older reader can still delay a newer
writer until it upgrades.

Mutations check the configuration under its locks, release those locks, and only then queue for
the registry lock; under the registry lock they re-check the configuration file's hash before
writing, so a configuration changed while a command queued refuses by name with nothing written
instead of feeding the write. No mutation holds `config.lock` while it queues.

Mutations keep their hold short too. `adopt` and `create` validate the whole registry -- every
shard, the archive, the event history and every slot's storage -- before they take the lock.
Under the lock they only confirm that no registry file changed since that validation began (one
`lstat` per file: the shards, journals, holds, handoff records and every event file), re-check
the one slot they change, and write. They advance the state that validation derived and append
after the event it verified last, so under the lock they read no event history: only that last
event and the events they write themselves. If another mutation committed in between, they
release the lock and validate again; after five such rounds they refuse as busy ("registry is
busy") and change nothing, as when the lock itself stays busy. `--wait-lock` bounds the waiting
of all rounds together. While the journal of an interrupted or running mutation is outstanding
they validate under the lock as before, because recovering or classifying that journal needs
it. `create` still plans its checkouts (including the remote fetch), adds the worktrees and
runs the post-provision hooks under the lock.

Readers keep their share of the lock short. `status`, `doctor`, `audit` and `unpushed` verify the
append-only event history once before they take the lock, which is most of the reading on a
registry with tens of thousands of events; under the lock they then only confirm that each
event file they verified is unchanged, and verify whatever arrived meanwhile.

`status` and `doctor` hold the lock only to read the registry. They release it while they ask
the liveness command, inspect Git worktrees and disks, and read processes, then take it again
briefly to confirm that the registry is exactly what they read: every control file's contents
and each machine's event count and last event. If it changed, they read it again and repeat
the measurement, asking again only about rows that changed; the measurement never runs under
the lock, and after two repeats the latest snapshot's measurement is published as-is. A report
therefore always shows the registry at one instant, as when the whole command held the lock.
`unpushed` likewise snapshots the registry under a short lock and runs its Git probes and
remote fetches outside it.

Every read-only scan is wall-bounded: `--scan-timeout SECONDS` caps one `status`,
`doctor`, `audit` or `unpushed` run (default 180; audit's default is 600, above what a
legitimate large audit spends judging rows). A scan that passes the bound prints the
results it has as partial (a `PARTIAL:` line, or `"partial": true` in JSON) and exits 2
instead of running on, so a slow registry degrades the report, never the lock.
`--scan-memory-limit GIB` (default 4, 0 disables) likewise caps the scan process's
address space; a scan that reaches it reports partial results the same way instead
of growing until the host kills it. A read-only scan's parsed-event retention is
capped too (256 MiB of event files, and no whole verified chain over 5,000 events),
so a long event log costs it re-reads on later loads, never unbounded memory.
Mutations keep the parse-once behaviour (each event file read once per command):
capping them made every load a cold re-read under the exclusive registry lock.

`audit` already snapshots the registry under a short lock and measures outside it. It judges
up to `--jobs` registered rows at once (default: the smaller of 4 and the CPUs it may run on).
Judging a row is mostly Git subprocesses, so a few in parallel cut wall time; verdicts, reasons
and row order are the same as one at a time, and CPU time is not reduced. The default stays low
because audits share hosts with validation runs whose Git subprocesses are already the load;
`--jobs 1` judges rows one at a time.

## Recovery and compatibility views

Every mutation appends a numbered, hash-linked JSON event before refreshing the readable ACTIVE,
ARCHIVED, hold, or journal view. Readers derive state from the event history whenever it exists, so
a stale compatibility view cannot override later evidence. A complete event left at an atomic-write
temporary path can be promoted by `recover --discard-partial`; handoff publication temps use
no-replace promotion and require independent durable authority. Owner-written temps must match an
outstanding full-envelope write intent, while checkout-file projections must match a prior
provenance-bearing nonqueued read. An orphan temp or a temp beside a conflicting durable sidecar is
preserved and refused. Malformed or ambiguous files refuse.

Create and removal journals contain the exact paths, Git identities, completed steps, salvage
receipts, and remaining work. If the mutable journal view is missing, `recover` reconstructs the
pending operation from the append-only history. Recovery rechecks every destructive precondition;
it does not trust the earlier participant's conclusion.

A validation-batch seal can stand beside an unrelated removal, because a removal deletes its
fenced tree without the registry locks and the batch may take its seal in that window. Recovery
classifies the ordinary finish by proof rather than by counting journals: its slot, fence and
checkouts or Eden mount must miss every sealed slot and mount, its record must match the active
row or its archive exactly, and no interrupted create may touch either side with any path it
owns, derived redirections and symlink aliases included. The sealed validation finish recovers
first and retires its seal, and a second `recover` finishes the unrelated removal on its own
evidence, including when that removal died after writing its archive and before removing its
active row. A private finish gets no such pass; it must still pair with its exact sealed target.

**Upgrading past #1121 (finish journals name their remover).** Readers check a journal's fields
exactly, and a wrkslots older than this change does not know the `finish` journal's `owner` field.
Do not run two wrkslots versions on one registry across this upgrade. While a newer version has a
removal's `finish` journal outstanding, an older version's `audit`, `recover` and
`classify-create-journals` refuse with `finish journal has invalid fields: unknown owner`. That
lasts until the removal completes, or, after a crash, until a newer `recover` finishes it: an older
`recover` cannot. `status` and `doctor` are unaffected, and mutations refuse as they always do while
a journal is outstanding. A completed removal leaves nothing an older version refuses.

**Upgrading past 0.9.0 (#1124, the journal extension slot).** From 0.9.0, every journal may carry
a top-level `x` object whose contents older readers ignore. This is the last journal-format flag
day: a wrkslots before 0.9.0 does not know `x` and refuses any journal that carries one, on every
command that reads it, so upgrade every client that shares a registry to 0.9.0 before any writer
starts emitting `x`. A hand-restored quarantined journal carrying `x` fails the same way on an older
host. From 0.9.0 on, a new journal field that older readers may safely ignore goes inside `x` and
needs no upgrade of those readers. The rule for anything under `x`: **a field under `x` may only
carry information an older reader can safely ignore; anything safety-relevant must also raise
`x.min_wrkslots_version` to the release that introduced it, so older readers refuse loudly, naming
both versions, instead of misclassifying.** The extension is capped at 16384 bytes, is never
stripped on rewrite (provenance compares the journal file with its event-embedded copy exactly),
and unknown top-level fields outside `x` still refuse, so a stray or misspelt field is never
silently ignored.

**Upgrading to 0.10.0 (#1201, grouped fences).** A `remove-agent-batch` group's slots journal in
scoped `FINISH.<machine>.<slot>.journal` files that carry `x.group`, `x.sealed` and
`x.min_wrkslots_version: 0.10.0`. Every older reader refuses such a journal and touches nothing: a
0.9.0 reader by the version, an older one by the unknown `x`, and the other edition (which never
resumes a finish journal) by name. Only a 0.10.0 or later `wrkslots recover --slot SLOT` finishes
one. A batch that completes leaves no such journal behind.

## Quarantine a stranded create journal

Classification reads every outstanding journal, so one stranded create journal that
`recover` itself refuses (for example, its slot name was already archived, or its
bytes no longer match their append-only progress evidence) refuses unrelated work
across the host. `quarantine-journal` sets exactly that journal aside without
deleting anything it describes. It is never automatic: the default is a dry run,
and acting requires `--coordinator-authorized`, a `--reason`, and `--yes` echoing
the exact journal path and sha256 the dry run printed.

```sh
# see what would be set aside, and why recover refuses it
wrkslots quarantine-journal SLOT --coordinator-authorized \
  --coordinator-pid "$COORDINATOR_PID" --reason "why it cannot be recovered"
# then set it aside, echoing the dry run's path and digest
wrkslots quarantine-journal SLOT --coordinator-authorized \
  --coordinator-pid "$COORDINATOR_PID" --reason "..." --yes \
  --journal <path from the dry run> --journal-sha256 <digest from the dry run>
```

Eligibility is fail-closed: both recorded owners proven dead, journal age at least
max(24h, its heartbeat time-to-live), stable bytes across two reads, no overlap
with another live slot, and a named classification refusal that recover shares.
A journal recover would resolve refuses here and points at `recover` instead.
Acting appends an `operation-quarantined` tombstone event — original and
quarantine paths, journal sha256, the recover refusal, the coordinator, the
reason, and every partial artifact (worktree paths, branches, image file,
registry claims) with whether each exists — and then moves the journal into
`<control>/quarantine/` in the same journaled step, so a crash cannot strand a
missing file. `doctor` and `audit` list quarantined journals with age and slot;
retention is report-only in v1 (nothing prunes them).

Clean the named artifacts afterwards with supported commands (`remove`,
`reap-stray-worktrees`, Git itself) once their contents are salvaged or known
worthless; quarantine never deletes them.

To hand-restore a quarantined journal (there is no restore command in v1):

1. Find the quarantined file and its recorded digest: run `wrkslots doctor` and
   note the `quarantined-journal` finding's path, then read the
   `operation-quarantined` event for that slot in the machine's `EVENTS.*`
   directory; its payload carries `original_path`, `quarantine_path`, and
   `journal_sha256`. Do not edit anything under `EVENTS.*`.
2. Verify the quarantined file still matches the tombstone:
   `sha256sum <quarantine_path>` must print `journal_sha256`.
3. Move the file back to exactly `original_path` (same directory, same filename):
   `mv <quarantine_path> <original_path>`. Change nothing else.
4. Classification now reports the journal exactly as before quarantine:
   `wrkslots classify-create-journals <slot> --slot-type <type> --agent <agent>`
   refuses again naming the journal, and `wrkslots recover` can be retried.

## Set aside an unreplayable tail event

Every command replays the whole append-only event log, so one event the
loader rejects refuses every later command, recovery included. Writers judge
each event with the replay's own checks before appending it (#1373), so this
should not happen; `recover-tail-event` is the sanctioned way out when an
older or unlanded writer already appended one. It acts only on the local log's
tail, and only when the replay rejects the log with that event and accepts it
without it. The default is a dry run; acting requires
`--coordinator-authorized`, a `--reason`, and `--yes` echoing the sequence and
file sha256 the dry run printed.

```sh
# see which event is rejected, and why
wrkslots recover-tail-event --reason "why this event must be set aside"
# then set it aside, echoing the dry run's sequence and digest
wrkslots recover-tail-event --reason "..." --yes --sequence <N> \
  --event-sha256 <digest from the dry run> \
  --coordinator-authorized --coordinator-pid "$COORDINATOR_PID"
```

It refuses while a journal is outstanding (the event may belong to it) or a
partial update is present, when the tail replays cleanly, and when the log is
still unreadable without its tail (the rejected event is not the tail). Under
the mutation locks it writes a receipt (the loader's refusal, the prior
snapshot digests, the coordinator and the reason), rewrites `ACTIVE.<machine>.json`
and `ARCHIVED.<machine>.json` from the shorter log, and then moves the event
file to `<control>/quarantine/events/<machine>/<sequence>-<sha16>.json`. Nothing
is deleted, and an interrupted run is finished by running it again. Storage the
event described is not touched; `doctor` reports any it left unregistered.

To restore the event (only while no event has been appended since): move the
file back to the path in the receipt's `event_path` with wrkslots' locks held.
The registry is then unreadable again until the event's cause is fixed.

## Test scenarios

The source package includes deterministic and stress tests for concurrent creation, owner and
time-to-live disagreement, unavailable liveness, dirty and unpublished salvage, ignored-file
exclusion, validate deletion without salvage, unread handoffs, process use, path fencing, interrupted
operations, hash-chain corruption, missing compatibility views, and later-participant recovery.

The default test run uses a PID namespace for tests that only need isolated process evidence and
runs five host-visible process tests separately. The validation shards have no fallback when a namespace isn't available, so they'll go red rather than quietly testing something else; `make test` still runs and prints what its fallback costs.

**No test reaches real sudo (#2685).** The Python test suites (the wrkslots suite and the
repository's shared suite) mark their run with `WRKSLOTS_TEST_NO_SUDO=1`, and the `wrkslotsd`
binaries those tests start inherit the marker. In a marked run every place wrkslots would run `sudo` (the privileged
census and validation exclusion, image mounts, unit-proof teardown, slice limits, the sandbox's
root helper, in both editions) refuses before it runs anything, with
`privileged-exec-refused: <site> would run sudo (...)`. `wrkslotsd`'s own unit-test code counts as
marked (its integration-test binaries do not); a unit test that needs real sudo is ignored by name. The only opt-in
is `WRKSLOTS_ALLOW_ROOT_TESTS=1`, where the owner allows root tests. Each refusal is recorded in
the session's canary file (`WRKSLOTS_TEST_SUDO_CANARY_LOG`), and a Python test session in which
any test reached a sudo site fails, naming each test. The wrkslots suite (not the shared suite)
also sets the kernel's no-new-privileges flag for its own process tree, so no setuid program gains
privilege there; a test that needs a setuid helper fails there rather than running privileged.
Every session's summary names the guard's state, even under `-q`. Production never sets the
marker. For now, inside an admitted gate run (its `runs/<id>.json` exists; a leaked
`GATE_ADMISSION_RUN_ID` does not count) the marker and the flag stay off, and a marker inherited
from the shell that started the gate is removed, so the production sudo sites a gate's host steps
reach still run until the owner chooses how gates handle root tests. Slice 2 narrowed that in one
place: the validation-exclusion fixture proves namespace root from strictly parsed
`/proc/self/uid_map` and `/proc/self/gid_map` with no row mapping host uid 0 or host gid 0
(a proof of this process's own view of its maps, exact for the shards' one-level namespace
and not for a deeper one), its sudo branch needs the opt-in and
otherwise skips by name outside a gate and fails inside an admitted one, and the namespace
shards exec `unshare` directly instead of falling back to an ordinary user.

### Host-context removal handoff

A dispatcher outside the coordinator's ancestry passes
`WRKSLOTS_REMOVE_RUNNER_PID`, `WRKSLOTS_REMOVE_COORDINATOR_START_TICKS`,
and `WRKSLOTS_REMOVE_PROOF_FD`. The proof descriptor is the read end of
an anonymous pipe whose write end a live descendant of the coordinator
holds. For one `remove --validate-complete` whose recorded owner
still lives, it also passes `WRKSLOTS_REMOVE_OWNER_START_TICKS` and
`WRKSLOTS_REMOVE_OWNER_PROOF_FD`, with a live writer descended from
that owner. Partial evidence, a changed generation, or a writer
outside the named descent refuses before mutation. Owner proof
without the coordinator trio refuses by name, and batch, retire, and
recover don't accept it. Host-context removal stays Python-only.
