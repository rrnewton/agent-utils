# #2998 deterministic-resource-provisioning: slice 0 probe results

Date: 2026-12-12. Governing plan:
`ai_docs/plans/2026-12-12-deterministic-resource-provisioning.md`.
All live probes ran on the probe host (kernel 7.1.3, systemd 262, cgroup
v2), unprivileged, against disposable units, scratch config roots, or
read-only sources. No real lane, config, or cache was touched, and no
sudo was used. Probe scripts were disposable and are not in this tree;
the commands and observed values below are the record.

Headlines, with the limits attached: the encoded stage fence refuses
fresh old gate, wrkslots (both editions), and scratch readers, but it
does not stop already-loaded gate waiters, a pre-blackout gate,
environment or `HOME` overrides, or an external cache daemon. Every core
memory mechanism probed worked, with one design correction: a run cap
equal to the work-slice cap OOMs at the work slice, not the run scope.
The sampler lands denominator-carrying JSONL on live sources, but a
two-sample trial is a shape check, not a size measurement. Slice 0 is
not finished: what remains is named at the end.

## Stage fence, per surface

Method: the current tree plus two old readers extracted with
`git archive` — `e7207edb4` (2026-11-12) and `dab2a70c6` (2026-11-08,
just before `ignorable_keys` existed) — each fed scratch configs carrying
`resource_ledger` as `memory` and as `memory+disk[pool-a,pool-b]`, plus
clean controls. Gate cases ran the real CLI against scratch admission
and blackout paths (`gate.py [--ignore-blackout|--rerun] -- true`);
wrkslots cases ran the shared Python loader and the Rust
`wrkslotsd validate-config` (current and `e7207edb4`) against scratch
roots. Caveat: wrkslots was tested at the shared loader and
`validate-config`, not at every mutating subcommand.

### Gate blackout file: refuses fresh, any stage, without naming the key

All three readers, both stage values, and a valid blackout window
alongside the key:

```text
BlackoutConfigError: gate blackout config <gate.toml>: only [[blackout]] tables are allowed
CLI fresh/--ignore-blackout/--rerun/nested-parent-env: same message, rc=2
```

`load_blackout_windows` (`scripts/gate.py:1012`) rejects any top-level
key except `blackout`, and `run_admitted` loads it first, before nested
or hold logic, so neither the blackout override nor a nested parent is
a bypass. The value is irrelevant to old code, so stage encoding is
free. The correction: the error names neither the key nor a remedy, so
an operator meeting it learns only that the file is malformed. The plan
table that claimed "refuses, naming the key" is amended in the same
commit as this report; only wrkslots and scratch name it.

The gate's per-key sibling files are not fences (current reader, valid
key plus `resource_ledger="memory"`): the slots file caps at one and
runs, phase-priority ignores and runs, interleave and rerun-promote
default and run. Only blackout, defer, and memory-floor fail closed,
and defer mid-wait keeps last-good with the error demoted to a warning.
Older readers lack several siblings entirely (`dab2a70c6` has no
phase/interleave/rerun/defer; `e7207edb4` no rerun/defer), so no
sibling is a universal fence.

### Wrkslots: refuses naming the key, both editions, old and current

```text
Py current/e7207edb4/dab2a70c6 + Rust current/e7207edb4, clean: loaded/rc=0
resource_ledger: memory | 'memory+disk[pool-a,pool-b]' | unquoted same:
  StateError/wrkslotsd rc=1: configuration has invalid fields: unknown resource_ledger
  in <.../.wrkslots.yml>. Migrate it with `wrkslots init --repair` (...)
ignorable_keys:[resource_ledger]: WARNING: ... ignores configuration
  key resource_ledger ... and ignorable_keys lists it   -> loaded/rc=0  (Py+Rust)
dab2a70c6 ignorable case: unknown ignorable_keys, resource_ledger (refuses)
```

Unquoted `memory+disk[pool-a,pool-b]` parses in the YAML subset as
exactly that string, though quoting is safer. The load-bearing hole is
`ignorable_keys`: listing the fence key there turns refusal into a
warning in both editions, and every other new key's documentation
encourages exactly that habit. The fence writer must assert
`resource_ledger` is not in `ignorable_keys`, and new config writers
must preserve the key; `init --repair` refuses unknown unlisted fields
by code (`py/wrkslots/cli.py`). No config-path environment override
exists; `--root` selects another project, not this one unfenced.

### Scratch and cache

The #2940 scratch-ttl-reservations config is the strongest fence here:
strict validation naming the key (`ScratchError: config has unknown
fields: resource_ledger`, `py/agent_scratch/core.py:218`), a fixed
root-owned `/etc` path with no environment or `HOME` override, loaded
by fresh client and helper alike. Costs: the tool is recent (absent in
both old readers, so no old-reader result exists for it), writing the
key is a root operation, and the new client and the root helper must
both deploy before the key.

No standalone cache service exists in this tree. Build-cache and
shared-cache keys are wrkslots config, while an external cache daemon's
own config is passed by environment and never parsed here. A dedicated
cache pool fence therefore remains unproven and must stay shadow;
running slots also write caches directly without re-reading wrkslots
config. Agentctl claims no config fence of its own in the plan and was
not probed as one.

### Fence holes

1. **Pre-blackout gate.** A gate from before the blackout feature
   (before 2026-11-06) has zero `blackout|gate.toml` hits: the fence is
   invisible to it, not merely ignored. A stage-change procedure must
   inventory checkout ages or exclude such gates explicitly.
2. **Loaded waiters.** The blackout file is loaded once; a hold-waiter
   (which has no ticket file), a deferred process, and a queued process
   (windows reused, never reloaded) all proceed when released. The
   plan's process scan and drain are load-bearing, not ceremony. A
   fresh nested process from running work refuses; already-running
   work is untouched.
3. **Defer complement is partial.** Defer loads after the hold, so a
   defer key would catch hold-waiters, but queued and deferred reload
   keeps last-good on a malformed file (probed above).
4. **Memory-floor complement, with a price.** The floor is checked at
   start (even nested), after hold and defer, and at each queue poll
   for non-nested work, where a persistent error refuses; it would
   catch most waiters and names the key. But it is a shared two-reader
   contract file, absent before 2026-11-21, a missing sibling reader
   admits, and an environment variable overrides it. Do not use it as
   a fence without renegotiating that contract.
5. **Overrides.** `GATE_BLACKOUT_CONFIG` pointed at an empty file
   returns no windows (probed), and `--blackout-config` likewise.
   Every gate default is under `~/` via `expanduser`, so `HOME` pointed
   at an empty directory bypasses blackout, defer, and floor at once.
   Both belong in the excluded same-uid acts, and new code should
   resolve the real home. `GATE_ADMISSION_DIR` moves tickets but not
   the blackout load.

## Memory probes

Method: disposable user units under a fresh prefix, allocators touching
every page in 8MiB chunks, bounded at 384–512MiB attempted against
96–256MiB caps. The probe issued only:

```text
systemctl --user start <prefix>.slice / <prefix>-lane.slice / <prefix>-lane-work.slice ...
systemctl --user --runtime set-property UNIT MemoryMax=N MemorySwapMax=0 CPUWeight=N
systemd-run --user --scope --collect --quiet --unit=... --slice=... -p MemoryMax=N -p MemorySwapMax=0 ...
echo 1 > <own scope>/memory.oom.group    # by the child, then readback
systemctl --user show ... ; cat memory.{max,swap.max,current,peak,stat,events,events.local,oom.group} cpu.{weight,stat}
```

Cleanup was proven afterwards, not assumed: scopes stopped, every slice
stopped and reverted (all rc 0), shared-memory files unlinked, and an
independent re-check found no probe units, runtime drop-ins, cgroups,
or files left.

### Verified

- **Canonical rooting.** The caller sat in an enclosing sandbox slice;
  the named top slice still landed directly under the user service,
  with lane, work, and scopes nested under it. Naming the slice
  explicitly does not nest under the caller's enclosing slice.
- **Runtime limits and readback.** `set-property --runtime
  MemoryMax=134217728 MemorySwapMax=0 CPUWeight=100` read back
  identically from `systemctl show` and from `memory.max`,
  `memory.swap.max`, and `cpu.weight`. A later update omitting
  `MemoryMax` (only `CPUWeight=200`) left `MemoryMax=134217728`:
  omitted keys are not cleared. Slice stop plus start retained all
  three values in both layers (runtime drop-ins). Explicit
  `set-property --runtime MemoryMax=` did clear it (`MemoryMax=infinity`,
  `memory.max=max`, rc 0). Removal must be explicit-empty or `revert`,
  never omission.
- **`oom.group` victim** (128MiB cap, swap 0, 384MiB attempt, sleeper
  sibling ignoring HUP and TERM in its own session). With
  `memory.oom.group=1` (settable by the same-uid child, readback `1`,
  no delegation needed): allocator and sleeper both dead, runner `-9`,
  parent `memory.events` delta `oom=1, oom_kill=2, oom_group_kill=1,
  max=746`. The `oom.group=0` control killed only the allocator
  (`oom_kill=1, oom_group_kill=0`) and the unit sat deactivating until
  the sleeper was SIGKILLed by hand: without the group, scope teardown
  depends on the remainder honouring SIGTERM.
- **Lane child caps.** Lane 256MiB = harness scope 64 + work slice 160
  + 32 margin; run scope 160 (the sole scope taking the whole work
  slice), `oom.group=1`, swap 0 everywhere, all four caps read back
  exactly in `show` and `memory.max`. The harness held 32MiB (current
  39.55MiB). Paused at 104MiB allocated: run 115.54, work 116.43, lane
  157.73MiB. Released to a 512MiB attempt: run main and sleeper both
  dead (`-9`), harness alive and sleeping afterward, lane
  `memory.peak=211087360` (201.31MiB, under 256), work peak exactly
  167772160. Lane and work `memory.events` delta `oom=1, oom_kill=2,
  oom_group_kill=1`; lane `memory.events.local` all zero — the lane
  ceiling was never touched, as constructed.
- **Tmpfs is memory.** 64MiB written to `/dev/shm` in a 128MiB scope:
  `memory.stat shmem=67108864` exactly, current 7,897,088 to
  76,054,528, rc 0. Exceeding (256MiB attempt, 96MiB cap, swap 0): the
  writer was SIGKILLed (`-9`), not refused with `ENOSPC`; the file was
  left at 87.51MiB, events `oom=1, oom_kill=1`. A tmpfs blowup is an
  OOM death, not a clean write error.
- **CPU weights comparable.** Sibling slices `cpu.weight=100` versus
  `300` under the canonical root, one busy scope each pinned to a
  single CPU for 5s: `cpu.stat usage_usec` 1,246,907 versus 3,730,429,
  ratio 2.992, shares 0.251/0.749. Slice-level weight works; the scopes
  themselves had no `cpu.weight` file.
- **Same-uid escape** (own units only). From a 64MiB scope inside the
  lane: writing the process's own pid to an anchor scope's
  `cgroup.procs` succeeded, and a nested `systemd-run --user --scope`
  with no slice landed in `app.slice` with `memory.max=max`. Caps bind
  cooperative launchers only — exactly the plan's stated non-boundary,
  now demonstrated.

### The correction: overhead margin inside the work slice too

In the lane case above, work `memory.events.local` delta was `oom=1,
max=867`: the OOM was at the work slice, not the run scope.
Slice-level kernel charge sits outside the children — work minus run
was 925,696 bytes and lane minus (harness plus work) was 1,847,296
bytes, both exactly the `kernel` line difference in `memory.stat`. So a
run cap equal to the work cap hits the work ceiling first. The kernel
still honoured the descendant `oom.group` here and killed the run
whole, but attribution by `events.local` says "work", not the run, and
concurrent sub-allocations summing to the full work cap could OOM the
work slice before either child cap. The plan is amended in the same
commit: sub-allocations sum to the work cap minus a configured overhead
margin, a sole scope included, not only the lane children to the grant
minus one. The observed overhead (about 0.9 and 1.8MiB, one small
Python process per scope) proves non-zero; it does not size the margin.

### Unprobed

Manager restart, `daemon-reload`, and reboot runtime-limit loss
(explicitly not done; only slice stop and start above); concurrent work
scopes; a harness exceeding its own cap; page-cache reclaim under a
cap; `MemoryHigh`/`Min`/`Low`, `CPUQuota`, and aggregate-slice OOM;
overhead margin at real process counts; weights under multi-core or
parent contention; unlaned placement hooks; scope-level OOM attribution
after `--collect` (parent-slice `memory.events` persisted and are what
is quoted above); `memory.swap.current` (only `swap.max=0` readback).

## Sampler trial

`scripts/resource_sampler.py` is the read-only slice 0 sampler:
caller-named btrfs mounts (qgroups from sysfs, unprivileged), cgroup
slices and scopes, bounded cache walks, and host memory, as timestamped
JSONL with denominators, missing sources named, and its own limits in
every record. No scheduler, no caps, no sudo, no hard-coded host paths.
Default cadence is 60 seconds; `--samples` defaults to a one-shot for a
user timer, and the cadence is recorded even then, so the lower-bound
warning always names its number.

Trial on 2026-12-12, two samples at a 1-second interval (a shape
check, deliberately not the 60-second collection cadence), rc 0, 1.25s
elapsed including the interval:

```text
python3 scripts/resource_sampler.py \
    --btrfs-mount lanes=<a quota-enabled btrfs mount on the probe host> \
    --cgroup-root user=<the probe user's service cgroup> \
    --cache-root trial-tree=scripts --cache-root absent=<a nonexistent path> \
    --interval-seconds 1 --samples 2
```

Each record (schema 1) carried `sampled_at`, `sequence`,
`cadence_seconds`, `host` (`mem_total_bytes`, `mem_available_bytes`),
`btrfs`, `cgroup_roots`, `cgroups`, `disappeared_cgroups`, `caches`,
`missing`, `denominators`, and `limits`. Denominators, both samples
unless noted:

```text
btrfs_mounts_configured=1 found=1 missing=0   qgroups_found=34
cgroup_roots_configured=1 found=1 missing=0   cgroups_found=454
cache_roots_configured=2 found=1 missing=1    missing_named=1
cgroups_disappeared=0 (sample 1), 1 (sample 2)
```

What the shape check shows:

- Qgroups read unprivileged from sysfs: quota enabled, not
  inconsistent, 34 qgroups with referenced and exclusive bytes, limits,
  level, and lane kind; 9 of 34 named a mounted subvolume and the rest
  kept `subvolume: null` rather than a guessed name. A separate trial
  against a mount with no qgroups in sysfs named `btrfs-qgroups` in
  `missing` with its reason and still landed the rest of the sample.
- Cgroups: 597 directories visited under the one root, not truncated,
  454 slices and scopes, every one with a non-null `memory.peak`, 22
  of 454 with a finite `memory.max`. Sample 1 said
  `disappearance_tracking: "no_previous_sample"`; sample 2 said
  `"tracked"` and recorded the one scope that vanished between samples
  under `disappeared_cgroups`, last seen peak kept and final peak
  missing, never a zero.
- The cache stand-in was this tree's `scripts/` directory, not a real
  cache: 63 entries, 61 files, 3 directories, 0 errors, not truncated,
  2,088,960 allocated and 1,951,456 apparent bytes. The deliberately
  absent root was named in `missing` (`cache-root`, "not a directory")
  and counted, and the sample still landed.
- The limits ride in every record: qgroup `referenced` is a current
  counter with no kernel peak, so a sampled maximum at the recorded
  cadence is a lower bound; cgroup `memory.peak` is a real kernel peak
  readable only while the scope exists, so the plan reads it at scope
  stop with the sampler as backup; cache allocated bytes double-count
  shared extents and a truncated walk is a lower bound. Walk bounds
  (5,000 cgroup directories, 100,000 cache entries, depth 64) are in
  the record too.

This trial proves the record shape on live sources and nothing about
sizes. No lane-kind classification was configured, no real cache was
walked, and two samples one second apart measure no peak worth sizing
a profile from.

## What remains in slice 0

- **#2814 wrkslots-image-reservations M0 substrate proofs**, under an
  owner root word, in that issue. Nothing here substitutes for them;
  the disk substrate is unprobed by this report beyond reading qgroup
  counters.
- **Sampler collection proper**: real mounts, cgroup roots, and caches
  named by the host owner, lane-kind rules configured, at the 60-second
  cadence long enough to see real lane lifetimes, plus cgroup peaks
  read at scope stop and observed quota refusals, before any profile
  or pool size is derived.
- **Manager restart**, `daemon-reload`, and reboot behaviour of runtime
  limits; overhead margin sized at real process counts; the rest of the
  memory unprobed list above, concurrent work scopes and unlaned
  placement included.
- **Fence completion**: checkout-age inventory for pre-blackout gates,
  the drain procedure exercised against a loaded hold-waiter, queued,
  and deferred process, wrkslots mutating subcommands beyond the shared
  loader, the `ignorable_keys` assertion in the fence writer, scratch
  client and root helper deployed before any key, and a dedicated cache
  pool staying shadow until its own surface has a fence.
- **Owner inputs** the probes cannot supply: this user's share of a
  shared host, profile and pool sizes once collection exists, unlaned
  reserve, and the start-path ownership decision.
