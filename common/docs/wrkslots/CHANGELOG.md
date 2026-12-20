# wrkslots changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.21.0] - 2026-12-20

### Added

- Finish and removal enforce a declared slot's outputs in both editions
  (#3344 output-removal-gate), so `outputs check` isn't the only thing
  standing between an uncollected slot and deletion any more. The
  coordinator collects first and finish rehashes that receipt rather
  than collecting itself, because finish is owner-authenticated while
  the store plugin holds the credential, and it records the verified
  result as `collected_outputs` in the handoff. Uncollected, changed,
  vanished, grown, or missing-receipt state refuses by kind and detail
  even under `--archive-ignored`. Collection replaces the ignored tar
  only for exact path, size, and hash triples, so an undeclared sibling
  in the same collapsed ignored directory keeps refusing, archiving, or
  discarding, and an untracked rather than ignored output still reads
  as dirt. Removal reads the declaration and receipt itself before
  salvage and again before the fence (Rust: under the locks, before its
  first event), the salvage receipt journals the triples for the fenced
  recheck, and `slot-blockers`, `retire-pending`, the removal batch
  probe, `ttl-teardown`, and recycle admission all honour the same
  gate, with one refusal body and each edition's older exit code and
  prefix. A slot with no declaration keeps the existing rules, because
  stranding every slot that never opted in wasn't this slice; `check`
  still calls it not ready, and validate slots aren't gated. The
  handoff field is schema level 4, so a project pinned at
  `writer_ceiling: 3` refuses a declared finish, and a removal whose
  receipt would carry triples, instead of gaining a level-4 record
  quietly, while an older reader refuses to act on a slot carrying it.
  The store plugin still comes from an explicit collect argument rather
  than host configuration, which is what remains of the issue, a
  declared output inside an initialized submodule isn't partitioned
  out of that submodule's ignored set, and Eden's own dirty rules can
  still refuse a collected checkout output.
- `wrkslots warm request|report` keeps a finished slot past handoff on
  an explicit timer (#3343 warm-slot-timer, first slice). A request
  needs a duration and a reason with no default for either, a week is a
  bound rather than a measured policy, and the slot must already be a
  cache entry: a finish handoff, declared outputs collected and
  current, no hold, a matching retirement-queued handoff read, and no
  blocker beyond live processes. The generation-bound record lives
  under `control/warm/`, one blocked reason in the retirement
  derivation covers the queue, `retire-pending`, and the finisher,
  Rust's retirement queue reads the same record in the same words,
  holds keep precedence, and `ttl-teardown` refuses a warm slot by name
  while `ttl-report` shows `blocked: warm`. Past the deadline the block
  simply lifts and ordinary remove does the work with every guard
  intact, so no new deletion code exists. `warm report` rechecks
  everything and classifies each record warm, expired-ready,
  expired-blocked, invalidated, unreadable, or stale, expired first
  and least-recently-used leading, with the disk signals that exist and
  no invented threshold; renewal appends history and no read renews.
  Nothing deletes a slot unattended, which needs #3334
  spawn-trampoline, nothing evicts under disk pressure or matches a
  warm slot to a new lane, warmth doesn't gate a direct remove, and
  `--coordinator-authorized` is still self-asserted. No real store,
  slot, or teardown has been touched: the evidence is disposable
  registries with a fixture plugin, including a real finish, a
  changed-output refusal, recollection, real removal in both editions,
  a Python-finished slot removed through Rust, and an expired warm
  slot retiring in a sweep that didn't attempt a warm one. 0.20.0
  stays another lane's, which is why this release takes 0.21.0.

## [0.19.0] - 2026-12-19

### Added

- `wrkslots outputs declare|collect|check` gives a slot's results a way
  out that isn't its working directory (#3341 slot-output-collection,
  under #3340 ephemeral-agent-slots). A lane declares one regular file per
  output under a checkout or the build cache, or says `--none` when its
  commits are the only result, and declarations only grow.
  Collection stages every output into host custody and stores it through
  farmd's host-store plugin protocol, so one operator plugin serves farm
  jobs and slots alike and the plugin sees content rather than the slot.
  The generation-bound receipt lives outside the slot, and `check`
  rehashes the outputs against it beside every blocker remove would
  raise, which makes teardown readiness one question with one answer.
  Remove doesn't enforce outputs yet, since that's #3344 in both
  editions, and the check says so. Python edition; the soak leaves the
  command there, as it does `slot-blockers` and `ttl-teardown`.

## [0.18.0] - 2026-12-18

### Changed

- The Eden host cap counts the measured host (#3240
  eden-census-mount-table). The census reads the kernel mount table
  beside the slot daemons wrkslots manages, so a checkout cloned by
  hand outside wrkslots holds `eden_host_cap` exactly as a slot does,
  while the daemons add the NFS slots and configured-but-unmounted
  checkouts a table can't show. Bind copies of one checkout count
  once, stacked mounts stay apart, and binding a hand-made outer
  checkout into an image root doesn't exempt it. No unmanaged
  instance is invoked and none of its files are read, just as #2313
  wrkslots-eden-census-skips-owner-default-instance required; the
  fixed reserve that stood in for it is gone, which also bounds what
  the census can see, since an unmounted hand-made checkout and a
  hand-made NFS one both stay invisible. The census fails closed
  when the host table can't be read or from inside a slot's box, and
  its fresh read leaves no cache for the checks that run after a
  clone. Breaking: the `eden` status object drops
  `default_instance_reserve`, and a cap sized around that reserve now
  judges the checkouts a host really carries, so some hosts will want
  `eden_host_cap` set to what they actually mean.

## [0.17.3] - 2026-12-18

### Fixed

- An ordinary remove finishes when a proxy refuses the network, as long as every checkout's exact salvage commit is in a verified local bundle under the default archive root beside the registry. The outage has to repeat without redirects, deletion re-verifies the bundle against the current checkout, and a changed checkout, authentication, host-identity and inventory failures still refuse; an explicit root still archives a push that refuses for any reason, and retire-pending and the batch routes take the same offline path (#3323 wrkslots-offline-removal; Python edition, since submodule salvage stays there).

## [0.17.2] - 2026-12-17

### Fixed

- Removing a slot with a shared submodule doesn't break Git in the sibling slots any more. The fence repair now repoints the linked worktree's own `gitdir` link instead of writing `core.worktree` into the primary's shared module config, and it clears a value an earlier fence left there where the main checkout's own value is already held beside it (#3179 wrkslots-core-worktree-removal; Python edition, since the Rust edition never repairs nested repositories).

## [0.17.1] - 2026-12-16

### Changed

- `--version` reads its exact commit from the hash-bound stamp beside the binary, or from a commit a deliberate build named, instead of from a build script that watched HEAD. An unrelated commit doesn't recompile this tool any more (#3199 head-provenance-stamping).
## [0.17.0] - 2026-12-16

### Added

- `wrkslots recycle` hands a finished agent slot to a new agent and task
  (#3137 agentctl-replace-new-task). Dirty, untracked or unpushed work
  refuses and is never deleted. Gitignored cruft goes to a verified
  archive, configured caches and provisioned symlinks stay exactly where
  they are, and each checkout takes a fresh branch at its recorded landed
  ref before the hooks run again. The row returns unbound at the next
  generation, a journal makes every interruption recoverable, and
  `--dry-run` prints the same manifest the real run would, clean list
  included, and `--preflight` judges everything except owner death and
  slot use while the lane is still running. Recycle does no network of
  its own, in recovery either: the caller fetches first, admission
  classifies against the local remote-tracking refs as they stand, a
  submodule whose base commit isn't local refuses at admission rather
  than after the clean -- an unpopulated one sharing would fill
  included -- and the manifest names the exact base commit with when
  its ref last moved and how old that move is, while finish keeps its
  fetch. Admission reconciles its clean list with the archive
  inventory, execute holds the tree to that list, and a checkout that
  already switched answers to the switch or to the snapshot its last
  finished or failed hook journaled, through final verification and a
  durable ACTIVE row alike, while contents inside an unpopulated
  gitlink refuse at every stage. The final submodule update journals
  itself per checkout, so a crash inside it resumes, and a tracked
  change a hook left recovers once the operator restores it; a large
  directory in a snapshot still carries a count, byte and mtime
  fingerprint rather than a hashed manifest. Work that appears after admission therefore refuses instead of
  going away unarchived or becoming provisioning output; the
  `--allow-shell-*` flags name the one recorded pane shell whose working
  directory the host-wide census doesn't count. Both editions implement
  it, with a differential that compares output, state, journals,
  events and archive bytes, though image-backed slots stay with Python.
  Status names whose recycle a standing journal is, because a slot at
  its starting generation doesn't: every `interrupted_journals`
  report carries `recycle_target`, holding a validated recycle's
  machine, previous agent, generation and task, new agent, task and
  purpose, and each checkout's old branch and head beside its new
  branch, base ref and exact base commit, while every other journal
  reports null there and an unreadable one keeps its null slot and
  kind. A journal whose file never landed reports from its
  append-only copy in both editions, a symlinked one reads
  unreadable, and `status --slot` keeps recycle's no-network
  boundary, lazy Git fetching included.

## [0.16.0] - 2026-12-16

### Added

- `shell-command` names where a slot pane lands (#3195
  agentctl-eden-slot-launch, first slice). Its JSON gains `cwd` for
  every slot and `checkout` with `checkout_alias` for an Eden one,
  and the printed line carries `run --cwd`, so a launcher doesn't
  guess the mount from the slot directory. Alias validation moves
  forward into `shell-command` in both editions, reusing the view's
  own rules rather than a second copy of them, so a bad alias refuses
  before a tab exists rather than inside the pane. It judges where
  the path really leads, too: a directory a mask would cover refuses,
  because masks land last and would take the bind away, and so does a
  symlinked parent leading into `/tmp`, the slot or the checkout. A
  direct `run` shares the guard that an Eden slot holds one checkout
  alone, since the view keeps one mount and a second would silently
  lose a checkout, and `shell-command` now refuses a slot-type
  mismatch as `run` always did. A direct `run` under root still
  refuses an Eden slot outright, since the root helper accepts none
  of the Eden view's keys. Root stays printable from `shell-command`
  alone: the Rust agentctl may coerce a non-relay harness's
  write-sandbox root launch to userns after this call — Python doesn't
  implement `write_sandbox` and refuses a profile declaring it — and
  each edition refuses the rest itself. Userns therefore still can't
  do Sapling store work, the daemon stays outside the caps, and no
  live Eden lane has run through the new launch yet.

### Fixed

- A direct Python `run` under cgroup no longer ignores
  `--checkout-alias` (#3195 agentctl-eden-slot-launch). Cgroup builds
  no view and no spec, so the validation that lived in the spec never
  ran, and the command ran with no alias at all; a preflight now
  judges an alias in every isolation, before any state or slice
  exists, so cgroup refuses one by name. Rust's view also binds an
  Eden mount that sits outside the slot at its recorded path, as
  Python's always did, rather than assuming the slot bind covered
  it. A missing alias below the box's fresh `/tmp` works at any depth in both editions, too, where only a
  name directly below it used to.

## [0.15.3] - 2026-12-16

### Fixed

- One Eden slot no longer poisons the Rust registry loader
  (#3195 agentctl-eden-slot-launch). The snapshot loader, the
  `shell-command` walk, and the event-log import all judged an Eden
  host backing by the Git sibling rule, although that backing lives
  outside the project by design and Python's loader never applies
  the rule to it. All three dispatch on `vcs` now, so a Git slot
  beside an Eden slot launches again and a registry holding one can
  gain an event log.
## [0.15.2] - 2026-12-16

### Fixed

- A validate owner that only moved between cgroups can still remove
  its slot (#3141 wrkslots-validate-owner-cgroup). Owner authority
  for present and absent validate rows, and for recovery of an
  interrupted removal, now compares the process generation that
  liveness already uses instead of the whole recorded identity.
  Ancestry or pipe proof, the census, salvage, and the slot
  generation check don't change, and agent slots keep exact
  equality. The guide also gives the exact direct command, live
  coordinator pid included.
## [0.15.1] - 2026-12-16

### Fixed

- A fenced cache-custody retry proves what it deletes (#3114
  distributed-dag-partitioning). The retry proves the destination again,
  then proves the fence is a remainder of it — every remaining file and
  symlink matches in kind, mode, time, and contents or target, and no
  extra path appears anywhere — so a fence that gained or changed
  contents after its proof refuses with the fence, journal, and
  destination intact. Directory modes and times aren't compared, because
  deletion itself moves them, and a half-deleted fence stays finishable.

## [0.15.0] - 2026-12-16

### Added

- A journaled cache custody core in `wrkslots.cache_custody` (#3114
  distributed-dag-partitioning), not yet wired to reclaim or to a live
  Kache store. Every retry re-hashes the current slot against its
  journal before it touches the destination, so a stale journal over a
  recreated or changed slot refuses with the new contents intact. The
  transfer holds slot, journal and store locks, writes the journal
  atomically with fsync, repairs a destination that doesn't match its
  content address into a named quarantine, names the farmd binary by
  absolute path rather than finding it on PATH, and deletes only a
  fenced tree it hashed again after the rename.

## [0.14.1] - 2026-12-15

### Fixed

- Host-context removal can prove a live validate owner beside its
  coordinator (#3110 wrkslots-remove-owner-handoff), including an
  absent row. A dispatcher passes the owner generation and a proof
  pipe whose live writer descends from the recorded owner; wrkslots
  rechecks it under the removal locks, for one
  `remove --validate-complete` only. A pid claim alone still
  refuses, and host-context removal stays Python-only.

## [0.14.0] - 2026-12-15

### Changed

- Offline creates run no post-provision hooks in either edition
  (#3108 wrkslots-submodule-subset, partial). The journal records an empty
  hook list, so recovery can't quietly restore them, and create says on
  stderr how many configured hooks it's skipping, because the slot isn't
  fully provisioned. This doesn't make Python offline creates network-free:
  a pinned submodule commit the shared module repository lacks is still
  fetched, and the create refuses when that fetch fails. It also records no submodule
  subset, so the issue stays open.

## [0.13.1] - 2026-12-15

### Fixed

- `recover --abort-create` cleans a flat create stopped at its empty
  worktrees-image storage (#3082 abort-empty-mount). A journal
  recording `created: []` beside an empty btrfs bind or direct
  subvolume no longer meets a Git probe for a checkout that never
  existed. The storage must be this project's image at this slot's
  own empty subvolume, with no registration and no moved branch;
  anything else refuses by name with the journal preserved. Create
  recovery stays Python-only; the Rust edition still refuses
  resuming a journal.

## [0.13.0] - 2026-12-15

### Added

- An untracked `.wrkslots.local.yml` holds per-host configuration
  instead of uncommitted hunks (#3081 wrkslots-host-override). It
  deep-merges over the tracked shared defaults in both editions,
  for the host keys `eden_host_cap`, `eden_mount_root`, `machine`,
  `sandbox.limits.slot_cpu_quotas`, and `worktrees_image.machines`
  only; a shared or unknown key refuses by dotted name. Untracked
  is enforced: a present override the Git index tracks or stages,
  or that is not a regular file, refuses, as does a Git that cannot
  answer; no owner or mode is checked, because it is trusted as the
  tracked file beside it. The tracked file must name
  `min_wrkslots_version: 0.13.0` or later, the version that first
  reads it, so an older reader refuses instead of ignoring the
  override. Status
  and doctor name the file and its keys, the coherence hash covers
  both files, writers never bake an override value into the tracked
  file, and an absent override is the historical behaviour exactly.
  The migration command in #3081 wrkslots-host-override remains.

## [0.12.6] - 2026-12-14

### Fixed

- A half-retired Eden slot can finish (#3076 eden-validate-remove).
  Removal journals `removing` before `eden remove`, cleans only the
  slot's proven derived redirections after its daemon stops, and
  verifies the state after the sequence instead of a snapshot from
  before it. An unproven outside redirection or slot entry refuses
  while the checkout stands, a refusal after Eden takes it keeps
  the journal, and a validate checkout already absent and unlisted
  finishes on an ordinary retry with no journal. An agent checkout
  in that state needs the journaled intent. Eden removal stays
  Python-only; Rust still refuses it by name.

## [0.12.5] - 2026-12-14

### Fixed

- Eden removal no longer plain-unmounts the slot's own live mount
  before `eden remove`, where it met EBUSY (#3076
  eden-validate-remove). Managed peer copies still unmount deepest
  first, a sibling or outside copy still refuses with nothing
  unmounted, and Eden's own sequence unmounts the mount and stops
  its daemon. Eden removal stays with the Python edition; Rust still
  refuses it by name.

## [0.12.4] - 2026-12-14

### Added

- Python and Rust versions print their build commit (#3064 semver-enforcement).

## [0.12.3] - 2026-12-14

### Fixed

- A current Eden validate slot no longer refuses removal for its own
  `edenfs@` daemon or its own shared external mount (#3076
  eden-validate-remove). Only the exact slot daemon is exempt from
  validation-run liveness in both editions, and only the exact derived
  slot mount joins the peer-unmount roots; another daemon, run or
  peer still refuses.

## [0.12.2] - 2026-12-14

### Fixed

- With no user bus and no daemon state file, the kache doctor check no
  longer names a daemon in the configured unit's own cgroup a
  `kache-second-daemon` (#3067 kache-store-identity); its identity stays
  unverifiable, and a control group systemctl did name stays authoritative.

## [0.12.1] - 2026-12-14

### Fixed

- The kache doctor check claims only what its evidence proves
  (#3067 kache-store-identity): it rides the doctor scan deadline and
  reports PARTIAL when bounded, only an in-unit `kache-engine daemon run`
  counts as the daemon, a default store is a retirement candidate only on
  a complete scan, and a stale state-file pid reads as
  `kache-daemon-state-drift` rather than a store mismatch.

## [0.12.0] - 2026-12-14

### Added

- The Python full `doctor` proves kache store identity when kache is
  opted in (#3067 kache-store-identity, first slice): a `kache:` section
  (store, unit, pid, fd+env/fd/env/mismatch/unverifiable identity, host-visible
  daemon and bare-wrapper counts) plus `kache-daemon-store-mismatch`,
  `kache-daemon-unverifiable`, `kache-daemon-state-drift`,
  `kache-second-daemon`, `kache-default-store` (only on complete evidence;
  `kache-default-store-unverifiable` otherwise), and grouped
  `kache-wrapper-without-store` findings, from `/proc` and store
  state only -- kache is never invoked, and nothing is deleted or restarted.
  Off pays no scan; `--quick` names the check as skipped in both editions.
  Budget/registered/GC, the build-path refusal, the Rust doctor half, and
  orphan retirement remain on the issue.

## [0.11.3] - 2026-12-14

### Fixed

- Caller Git proxy reaches create and unpushed probes (#1609
  isolated-probe-insteadof); a removal never takes a fenced slot's journal
  (#1598 remove-readonly-trees).

## [0.11.2] - 2026-12-14

### Fixed

- Local Eden bookmarks are not review evidence; trailer drafts stay in salvage.

## [0.11.1] - 2026-12-14

### Fixed

- Recovery refuses a submodule its completed recursive hook initialized
  but that stands empty (#1599 image-fuse-otrunc). Both create-recovery
  branches judge the journal's plainly recognised recursive
  all-submodules intent after the clean walk, honouring registered,
  active and `update=none` exclusions, and refuse an unpopulated
  submodule by name with the journal preserved; no hook, subset,
  non-recursive, compound and unrecognised hooks keep the old behaviour.

## [0.11.0] - 2026-12-13

### Changed

- Baseline when per-tool changelogs were adopted; earlier history is in the
  root weekly CHANGELOG.md and git log.
- wrkslotsd manifest aligned from 0.1.0 to the tool's 0.11.0.
