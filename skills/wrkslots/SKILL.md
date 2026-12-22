---
name: wrkslots
description: Manage isolated Git worktree slots with one-agent ownership, machine-sharded state, leak and unpushed-work diagnostics, holds, safe cache reclamation, owner-alive handoff, post-exit removal, and crash recovery. Use before provisioning, importing, protecting, inspecting, reclaiming, finishing, recovering, or removing a managed worktree slot.
---

# Wrkslots

Invoke wrkslots through the tracked dispatcher entry — `agent-utils/bin/wrkslots` (the checkout's
`common/bin/wrkslots`) — never `python3 -m wrkslots`. On hosts where `python3` is the fbpython
launcher, the launcher forks the real interpreter and waits with SIGTERM caught, so `timeout` or
systemd signaling the started process never reaches the work and a finished or hung run can look
immortal (#1964). The dispatcher execs the host's real interpreter directly, so signals reach it.
Wrap long reads the same way, with a kill-after backstop: `timeout --kill-after=15 300
bin/wrkslots status`.

Treat the configured control and slot directories as tool-owned. Use `worktrees/wrkslots`; never
edit `ACTIVE.*`, `ARCHIVED.*`, holds, or recovery journals, and never substitute raw `git worktree`
or directory removal for a lifecycle command. `create` is the normal allocation path because Git
provisioning and registration are one operation. `register` and `import-existing` are exceptional
recovery and migration paths.

## Initialize

Initialize from the project root with the registered liveness command. Its exit status is part of
the removal boundary: rc 0 means verified dead, rc 1 means alive, and rc 2 means unverifiable. A
probe or occupancy scan failure is never evidence that a slot is clear. The one exact rc 2 line with
`reason=no-agentctl-record` means the registry has never recorded the agent; only that answer lets a
coordinator attest the agent stopped (see removal below).

For a single repository whose slot directory must itself be the checkout root, use flat layout:

```sh
wrkslots init . \
  --worktrees-dir worktrees/slots --layout flat \
  --liveness-command worktrees/agent_liveness_probe.py \
  --max-active-slots 12 \
  --cache-glob target --cache-glob node_modules \
  --post-provision-hook 'scripts/bootstrap-slot' \
  --post-provision-hook 'tools/validate.py --help' \
  --disk-advisory-gib 250 --disk-provisioning-floor-gib 200 \
  --disk-emergency-gib 100
```

Flat layout permits exactly one repository and produces this shape:

```text
worktrees/
  wrkslots
  agent_liveness_probe.py
  ACTIVE.<machine>.json
  ARCHIVED.<machine>.json
  slots/
    slot01/                 # checkout root
```

Control files remain beside `slots/`, never inside it. Flat layout permits exactly one repository
per slot. The default nested layout remains `<worktrees-dir>/<slot>/<repo-name>/` and supports
multiple repositories. `.wrkslots.yml` is literate YAML (a strict subset; older projects may hold
JSON, which is read the same way; `wrkslots config convert --to yaml` converts). The
corresponding policy keys are `cache_globs`, `repo_cache_globs`, `post_provision_hooks`,
`disk_advisory_bytes`, `disk_provisioning_floor_bytes`, and `disk_emergency_bytes`; configure all
three disk thresholds or none. A global `--cache-glob PATH` applies to every checkout. For a
heterogeneous nested slot, repeat `--repo-cache-glob NAME=PATH-GLOB`; those patterns are additive
only for the matching `--repo NAME=...` checkout.

Per-host values belong in an untracked `.wrkslots.local.yml` beside the tracked file, never in
uncommitted hunks of it (#3081 wrkslots-host-override). It deep-merges `eden_host_cap`,
`eden_mount_root`, `machine`, `sandbox.limits.slot_cpu_quotas`, and `worktrees_image.machines`
only, refuses every other key by name and a tracked, staged or non-regular override outright, and
needs `min_wrkslots_version: 0.13.0` or later in the tracked file. Status and doctor name the
override and its keys.

A configuration written by an older build that lacks required fields makes commands refuse.
`init --repair` adds compatible fields and prints every change, but must not be used to reinterpret
populated nested storage as flat storage. It also upgrades the exact empty schema-1 active and
archive files and the repository command symlink written before packaging. It refuses populated,
malformed, or other unsupported state rather than reporting an empty or partial slot list.

## Create and recover provisioning

Create one fresh slot for one agent. Repeat `--repo` and `--branch` for multiple repositories. The
configured `origin` remote is used by default; use `--remote NAME=REMOTE` to select another
already-configured remote. Use `--remote-url NAME=URL` when the caller must verify the selected
remote's exact fetch URL; otherwise wrkslots records its configured URL. Wrkslots requires the
recorded remote identity to remain unchanged. Record the coordinator process generation even when
the owner will adopt later.

```sh
worktrees/wrkslots create slot01 \
  --agent codex-1 --task task-123 --purpose "fix parser" \
  --coordinator-pid "$COORDINATOR_PID" --owner-pid "$OWNER_PID" \
  --repo product=. --remote product=origin \
  --remote-url product=https://github.com/example/product \
  --branch product=codex/fix-parser
```

The selected source worktree may contain the configured managed root, as in `--repo product=.`
above. That exact source root is not a target collision; any other Git-registered ancestor, the
requested slot root itself, or a descendant is refused.

When a slot needs a per-worktree Git identity, use the configured `identity` instead of running
`git config --worktree user.name ...` by hand in a linked worktree or a submodule worktree.
Enabling `extensions.worktreeConfig` is safe only while the repository's common configuration
holds no `core.worktree`; check `git config --file <git-common-dir>/config --get core.worktree`
first. A slot create never writes the switch into a shared repository's common configuration:
the repository owner enables it once in the main checkout, and an identity create whose shared
repository has it off refuses with that remedy. wrkslots also refuses to enable the switch while such a value remains, the shared-submodule
preparation moves the value into the main worktree's `config.worktree`, and `wrkslots doctor`
reports the enabled-but-unmoved state as `worktree-config-core-worktree-in-common`. A
repository that is itself a submodule (common directory under a superproject's
`.git/modules/`) never gets the switch from identity at all, even when no `core.worktree`
is present yet: Git (re)writes that value there on submodule connect/update, so the
checkout's identity is skipped and logged instead of refused.

Provisioning always starts with an empty per-checkout build cache; it never copies a donor cache.
The first dependency build may therefore take many minutes instead of roughly one or two minutes,
and per-slot cache storage is not shared by reflinks.

Post-provision hooks run in order inside the fresh checkout before the active row is published. Use
them for real setup and verification commands; verify an entry point by running it, such as
`tool --help`, rather than by checking that a directory exists. A failed hook is a provisioning
failure, not a warning: report its captured output. The incomplete slot and create journal are
retained for inspection, no active row is silently advertised as ready, and later mutations refuse
until `recover` resumes the journal. Hooks must tolerate retry after a partial run.
Fix the referenced script or environment without changing the configured hook list while a create
journal exists; recovery verifies that the journal and configuration still name the same hooks.
If the journal says a hook was `running` when the process stopped, inspect its effects first and use
`recover --retry-running-hook` only when repeating that command is safe.
If the provisional slot should instead be discarded, use `recover --abort-create` only after
inspection. It is destructive, but first proves every provisional checkout still has its recorded
branch and HEAD and has no non-cache source changes; any disagreement preserves all worktrees.

## Inspect, audit, and diagnose

Use `status --all-machines` for ordinary read-only inspection. It returns the full readable roster,
reports outstanding journals, and emits every observable row/directory/Git-registration
disagreement as a typed inconsistency with an overall inconsistent summary. Git registration
inspection is limited to source repositories named by readable rows; configuration is not a
repository inventory. Those findings do not make a row healthy and never authorize a mutation. A
malformed standalone journal is one of those typed inconsistencies, so status still returns the
readable roster; lifecycle mutations continue to refuse until the journal is repaired or recovered.
Corrupt event/schema/hash state, duplicate cross-shard ownership, and an ambiguous stored
repository identity remain global refusals. Heartbeat age and TTL expiry are diagnosis only and
never authorize removal.

Use `doctor` for the diagnosis-oriented view of all registry/storage disagreements. Like `status`,
it authorizes nothing and exits 0 when readable inconsistencies are found; unlike `status`, it is
organized as findings rather than as the active roster.

For image-backed slots, `image-not-mounted` means the slot's image is not mounted at its location:
run `wrkslots image mount` and fix what it reports; never repair Git registrations through the
empty mount point. `image-attached-twice` means two loop devices hold one image (two independent
file systems); do not mount, unmount, grow or copy it, and retire the slot only with
`remove --coordinator-authorized --discard-stale-image-copy` (an interrupted removal of it: `recover
--coordinator-authorized --discard-stale-image-copy`, which rechecks every holder and records the
decision; a removal that recorded the flag itself resumes with plain `recover`, only for the devices
it recorded). The discard refuses while any process works in the stale copy (found by device,
wherever it reaches it), a holder is under another root, or the copy is mounted anywhere but on the
slot's own mount-point entry. If the removal's fence cannot release the copy, the image is left
unmounted in phase `discarding-stale-copy` and is never mounted again automatically: stop what
holds the device, then `image mount --coordinator-authorized` mounts it from the file only.
`image-identity-unverifiable` means a
loop mount sits at a slot's location that wrkslots cannot identify; it refuses to unmount, move or
remove it. A mount copied into another process's private mount namespace is the slot's own storage,
not use; a process working inside it still blocks removal.

Use `audit [--format human|json]` for the lifecycle verdict view. It reports each slot as
`DELETABLE`, `BLOCKED` with the collected reasons, or `HELD`, reports cache sizes, and raises the
count-level leak signal when worktree count exceeds running-agent count. Treat a scan failure as occupied, never
clear: a false occupied result delays reclamation, while a false clear result can destroy live work.
Audit deliberately uses the currently stored remote-tracking refs and reports that it did not fetch;
`finish` and `remove` repeat the authoritative checks after fetching.

Use `unpushed [--format human|json]` when remote durability is in doubt. An uncontained local HEAD
has two opposite readings: work may truly need a push, or the same-named remote branch may have moved
after a rebase and the local tip may be stale. Do not decide from a matching commit subject and do
not force-push. If a same-named remote ref exists, use the exact path-limited
`git diff <local-head> <remote-ref> -- <touched-files>` command printed by wrkslots to distinguish
the cases. Unlike `audit`, this command fetches the configured remote before reporting.

## Holds and cache reclamation

Use `hold SLOT --reason "..."` and `unhold SLOT`; never create or remove hold metadata by hand. A
hold is a hard human protection: both source removal and cache reclamation skip the slot, including
bulk operations confirmed with `--yes`. Tool-owned hold metadata is not source dirtiness.

`clean-caches` removes only configured regenerable directories such as `target/` or
`node_modules/`. It is intentionally independent of source-removal safety: dirty state, unpushed
commits, and a live owner do not make a build cache irreplaceable. With no selector it reports only.
A registered slot is excluded from an inferred bulk sweep unless it is named with repeated `--only`
or the sweep is explicitly confirmed with `--yes`; transient process sampling does not override
recorded ownership. Unregistered leaked slots are also reported and may be reclaimed explicitly by
name or by `--yes`; source removal still requires inspection or import into the normal lifecycle.
Cache cleanup refuses a policy that overlaps tracked source, crosses a submodule or mount boundary,
or whose checkout identity changes while cleanup is in progress.
Cache presence and allocated bytes are measured dynamically rather than stored as a registry flag,
so clean-start slots are not counted as reclaimable until a cache actually exists.
Its JSON `action` is `REPORT`, `REMOVED`, `HELD`, or `BLOCKED`; `cache_error` explains a blocked
inspection. An unregistered checkout has no trusted repository-name mapping, so repository-specific
cache policy is never guessed from its directory name; import it before applying such a policy.
When global globs are also configured, explicitly selected or confirmed unregistered slots can
reclaim only those global paths and report that repository-specific paths were omitted. With only
repository-specific policy, import is required first.

```sh
worktrees/wrkslots clean-caches --only slot01
worktrees/wrkslots clean-caches --yes --format json
```

The configured disk ladder is advisory below its warning threshold, refuses `create` below the
provisioning floor unless `--override-disk-floor` is supplied, and becomes an emergency below its
lowest threshold. Follow the refusal's `audit` and `clean-caches` commands first; at the emergency
floor stop builds, preserve or publish work, and reclaim space immediately. The override never
bypasses the emergency floor.

## Replace a checkpoint handoff with the final one (interim coordinator recipe)

`write-handoff` publishes an immutable, generation-bound sidecar; there is no checkpoint/final
distinction, so a lane that wrote a checkpoint handoff (for example before a reboot) cannot write
its final one at the same generation — a different-bytes write refuses with "already has an
immutable handoff sidecar with different contents or source provenance". Until #1975
restore-boot-recovery adds the owner-authenticated `write-handoff --supersede-own-checkpoint`,
the coordinator clears it with the existing verbs, in this order:

```sh
# 1. Read the checkpoint (this enqueues the slot for handoff retirement — see the window below).
worktrees/wrkslots read-handoff slot01 --coordinator-pid "$COORDINATOR_PID" \
  --expected-generation N
# 2. Supersede that read: rebind the row to the lane now using the slot and advance the
#    generation, which voids the retirement entry and orphans the checkpoint sidecar in place.
#    A process in the lane's tree must be using the slot (cwd, descriptor, mapping or mount).
worktrees/wrkslots supersede-handoff slot01 --agent "$AGENT" --owner-pid "$OWNER_PID" \
  --expected-generation N --coordinator-pid "$COORDINATOR_PID" --coordinator-authorized \
  --reason "checkpoint written pre-reboot; lane continues and will write its final handoff"
# 3. The lane writes its final handoff at generation N+1 with the ordinary owner path.
worktrees/wrkslots write-handoff slot01 --agent "$AGENT" --owner-pid "$OWNER_PID" \
  --expected-generation $((N+1)) --from-file "$HANDOFF_FILE"
```

Window: between steps 1 and 2 the slot sits in the retirement queue — a concurrent removal pass
could judge it by the checkpoint. Run steps 1 and 2 back-to-back in one coordinator turn, hold
the slot if anything interleaves, and confirm nothing started removal. The checkpoint file is
left on disk as audit evidence, never edited or deleted. After a reboot the lane first takes
the row by the ordinary path (`transfer-owner` keeps the agent and generation, which is exactly
why the sidecar name collides); steps 1–3 then run against the current generation. A schema-1
sidecar or a legacy `HANDOFF.md` that disagrees with the final text still refuses at step 3 —
reconcile by hand; this recipe waives neither.

## Finish and remove source

While the owner is alive, `finish` proves clean Git state outside configured cache paths, trusted
remote identity, containing remote refs, landed ancestry, and path identity. Cache globs are trusted
destructive policy: configure only regenerable directories and never a source path. It records
validation, limitations, exact commits, and the coordinator continuation while retaining the row
and all physical storage.

```sh
worktrees/wrkslots finish slot01 \
  --agent codex-1 --owner-pid "$OWNER_PID" --expected-generation 1 \
  --validation "make test: pass"
```

Only the recorded coordinator may run `remove`. Removal requires the recorded handoff, registered
liveness rc 0, a dead owner process generation, and independent absence checks for cwd, executable,
file descriptors, memory maps, mount references, and the recorded cgroup. rc 1, rc 2, a live or
indeterminate owner, or any unreadable proof preserves every row and path. Holds also refuse removal.

The single exception to rc 0 is an agent the liveness command has never recorded (an in-process
subagent, a placeholder hold name): when its rc 2 line says `reason=no-agentctl-record`, the exact
recorded owner generation is proven dead, and the heartbeat has expired, the coordinator that knows
the agent stopped may say so for that one slot. It is recorded in the event log before salvage;
every other check still runs, batches never accept it, and drift is not archived on it:

```sh
worktrees/wrkslots remove slot01 --coordinator-pid "$$" --expected-generation 1 \
  --coordinator-authorized --attest-agent-stopped hold-slot01 \
  --attest-note "placeholder hold name; no process ever ran under it"
```

A registered agent the command cannot verify (for example an active record that was never stopped)
still refuses; stop it through its own registry first.

Use `adopt` only to bind an unbound live owner from that owner's real process ancestry. It never
replaces a bound historical owner. If an older owner never bound and is independently verified
absent, the recorded coordinator uses `recover-unbound-owner`; this preserves `owner: null`, records
the recovery note and validation evidence, and prepares the same post-exit removal path.

Use `recover --coordinator-pid PID` whenever a create or removal journal exists. Preserve every path
after a refusal and report the exact message.

For a registered agent row whose directory is already absent, use
`recover-absent-agent-row` with the fresh audit's exact machine-selected slot, generation, and
`record_sha256`. It publishes and reads back every recorded checkout commit before removing an exact
stale Git registration, then archives before changing ACTIVE. For a real unregistered agent
worktree, use `recover-ownerless-agent-worktree` with its exact path, repository, HEAD, branch,
remote, and remote URL digest. This path deliberately records no owner, task, or handoff. If
HANDOFF.md exists, read it and supply its exact `--handoff-sha256`; the command rechecks and
preserves it, while an unread or changed handoff refuses. When the applying process has no egress
to the remote (per-agent egress filtering answers its `ls-remote` with 403), pass
`--remote-proof FILE` with `--apply`: a schema-2 `wrkslots-remote-proof` JSON
{remote_url, captured_at, ls_remote, ls_remote_sha256} produced by `wrkslots capture-remote-proof`
under 10 minutes earlier for the exact URL the digest binds, e.g. through herdr-run:
`herdr-run run --cwd <dir> "wrkslots capture-remote-proof --url <url> --output <file>"` (the capture
lists under the tool's clean environment, so no `insteadOf` rewrite can redirect it, and local or
file URLs refuse). The tool checks containment
against the worktree's own objects, records the proof's digest in the journal, and refuses a
stale, wrong-URL, or non-containing proof with the worktree preserved. The exact non-worktree
`worktrees/slots/ignored` rust-script cache uses
`recover-ownerless-agent-cache`; it is relocated intact and is not a general directory exemption.

## Declared outputs before teardown

Finish accounts for a slot's commits, and `wrkslots outputs` does the same job for its other
results (#3341 slot-output-collection). Declare the files a lane owes, with `--none` when its
commits are the only result, because a slot that never declared anything isn't ready to tear down.
A coordinator then collects them through the operator's host-store plugin, which holds the store
credential, so the agent itself never needs one:

```sh
worktrees/wrkslots outputs declare slot01 --output repo=out/report.json
worktrees/wrkslots outputs collect slot01 --store-plugin /opt/store/plugin
worktrees/wrkslots outputs check slot01 --json
```

Collect before `finish`, never as part of it. Finish won't run the plugin, since it's
owner-authenticated and the plugin holds the credential; it rehashes the receipt instead and
records `collected_outputs` (schema level 4) in the handoff. A declared slot whose outputs are
uncollected, changed, vanished, or no longer covered by its receipt refuses finish by name, and
`--archive-ignored` doesn't get you past that, so recollect and rerun. Collected ignored files
leave the ignored inventory by exact triple, while undeclared ones keep refusing or archiving, and
a collected file that's untracked rather than ignored still reads as dirt.

Removal rechecks the declaration and receipt itself before salvage and again before the fence, in
both editions, and `slot-blockers` carries the same kinds. `retire-pending`, the removal batch,
`ttl-teardown`, and recycle admission honour the gate too (#3344 output-removal-gate). Don't
assume an undeclared slot is gated, though: it keeps the existing rules, and `outputs check` is
what calls it not ready. Treat anything undeclared as internal state rather than a result somebody
meant to keep. The plugin still comes from the collect argument rather than host configuration, a
declared output inside an initialized submodule isn't partitioned out of that submodule's ignored
set, Eden's dirty rules can still refuse a collected checkout output, and no real store has been
touched yet. Generations don't inherit by filename: a transfer or checkpoint carries the
declaration and receipt across once its new generation is durable, while recycle carries neither,
so declare the recycled lane's own work, or `--none`, before you rely on it. A crash between the
registry write and the records landing doesn't make a slot undeclared, because readers reconstruct
what the durable advance owed it and declare, collect or the next advance finishes the carry.

Keeping a finished slot past handoff takes `wrkslots warm request SLOT --duration-seconds N
--reason TEXT --expected-generation N --coordinator-authorized` (#3343 warm-slot-timer). There's no
default duration and a week is the ceiling. The slot must already be a cache entry -- finish
handoff, declared outputs collected and current, no hold, a matching retirement-queued handoff
read, and no blocker beyond live processes -- so don't ask for warmth as a way to hold unfinished
work; that's what `hold` is for. The sweep skips the slot with its deadline as the reason until the
deadline passes, and then ordinary removal judges it whole. Nothing deletes it unattended, evicts
it under disk pressure, or matches it to a new lane, and a direct `remove` can still evict the cache
on purpose. `warm report` rechecks every record, and re-running `request` is the only renewal. The
lifecycle and the home for agents arriving from another machine are designed in
`ai_docs/plans/2026-12-19-ephemeral-agent-slots.md` (#3340 ephemeral-agent-slots).

## Migrate an existing worktree manager

Cut over only from a quiescent, green repository with all intended work landed. Keep prior active
and archive files read-only rather than rewriting history; importing old archive history is optional.
Initialize one machine shard at a time, explicitly selecting the machine with global `--machine`
(or `WRKSLOTS_MACHINE`) and the integration ref with `--default-landed-ref`; these authority fields
cannot later be changed through repair. Then update all callers on that machine atomically. A stale
wrapper should fail loudly and print the replacement command rather than silently forwarding an
obsolete workflow.

Ideally migrate with no live trees. For a straggler already at its final managed path, run
`import-existing` first as a dry run, then repeat with `--apply --verified-live`, a real live
`--owner-pid`, and the recorded `--coordinator-pid`. It imports current ownership, not historical
archive rows. Multiple stragglers may be imported one at a time; migration import tolerates the
other still-unregistered slot directories while continuing to verify the selected checkout.

Wrkslots intentionally does not clone donor build caches, infer source corruption from cross-tree
drift heuristics, or attach and re-home an existing local branch during `create`. `create` continues
to require a fresh branch; use `import-existing` only for a checkout already provisioned at its final
path.

## Move a project's worktrees onto one btrfs image (opt-in)

`worktrees_image` in `.wrkslots.yml` puts every slot in one sparse btrfs
image mounted beside the control directory (`.slots-image`); each slot is
bind-mounted at its original real path and the registry stays outside it.
Kernel mount only (`sudo -n mount -o loop`): btrfs has no unprivileged
FUSE fallback, so a host without passwordless sudo cannot enable it.
Absent key means today's behaviour. Design and trial numbers:
`ai_docs/transient/2026-11-05-wtimg-worktrees-image/DESIGN.md`.

Hard constraints (learned from a rolled-back live cutover, 2026-11-05):
never rename a parent of live slots; never expose a live slot through a
symlink (agent delivery binds to the real cwd, so symlinked slots become
unreachable); migrate only stopped slots, or in place via a bind mount at
the unchanged path; whoever migrates a slot is never inside its tree.

Procedure (refined from the throwaway trial and the first live migration):

1. Write the rollback plan first. Per slot it is one step: unmount the
   bind; the original directory is still beneath it.
2. Add the config, then create and mount:
   `worktrees_image: {path: worktrees.img, size_bytes: <bytes>, fs: btrfs, mount: kernel, slot_quota_bytes: <bytes>}`,
   `wrkslots worktrees-image create`, `wrkslots worktrees-image mount`.
   Creation marks the zero-byte backing file `+C` before truncating;
   the reverse order silently loses NOCOW on a btrfs host. Set
   `slot_representation: worktree` so new slots are subvolumes, not
   ext4 images nested in btrfs.
3. Migrate one **stopped** slot at a time: `wrkslots migrate <slot>`
   copies it into an image subvolume (special files such as FIFOs in
   build caches are skipped — they are runtime residue, not content),
   verifies the listing, and bind-mounts it at the unchanged path.
   The registry never changes and agent cwd never moves. Verify:
   `wrkslots status` CONSISTENT, `findmnt` shows the bind, `git status`
   through the path, and an agentctl delivery probe.
4. New slots are born as subvolume + bind. Config loads re-establish
   the image mount and every recorded bind (the reboot check: unmount
   both, run any wrkslots command, watch them return).
5. Keep each original under its bind for a 7-day soak, then delete it
   as a separate approved step. Live slots are never migrated and no
   ancestor of a live slot is ever renamed.
6. Operate: `worktrees-image status|grow --to-size-bytes N|trim|unmount`.
   Grow refreshes the loop capacity (`losetup -c`) before resizing;
   without it the guest silently keeps its old size. Slot-writing
   commands refuse while the image is not verifiably mounted — never
   work around that by writing into the empty mount point. Alarm on
   host-allocated bytes and host free space; a sparse image must never
   let its host reach zero (keep a fallocate floor in the image).

Run `worktrees/wrkslots --help` for the complete CLI.
