# wrkslots changelog

Keep a Changelog, semantic versioning. Below 1.0: minor for user-visible
features or behaviour changes, patch for fixes; breaking changes are named
as such and bump minor below 1.0, major at or above 1.0. The bump rides in
the change that earns it, with every version copy (manifests, runtime constants, lockfiles and pins).

## [0.32.1] - 2026-12-29

### Fixed

- A live disk pool no longer follows validation into its fixtures
  (#3485 backed-production-admission). The gate keeps the host's pool
  file, because admission has to charge it, while validate now forces
  every step onto an absent path under its own scratch, which covers
  the Rust harnesses and shell steps the pytest conftests never
  reached. A nested exclusive gate gets the caller's exact setting
  back for its own admission and re-scrubs the dagrun it admits, so a
  returning gate-exclusive step won't meet the live pool either. The
  relay needed the other half, since a user service inherits almost
  nothing from the shim and the host therefore saw the real home: the
  Rust shim forwards `$DISK_POOLS_CONFIG` into that service only
  beside `WRKSLOTSD_FIXTURE_WRITER=1`, the test-only door it already
  had, and only the exact `1` the writers accept opens it now. A pool
  path on its own still forwards nothing, so a boxed lane can't point
  the host at an absent file and walk around
  `disk-pool-rust-refused`, and a fixture nobody isolated keeps
  meeting that refusal honestly. The guide and the gate's help also
  name the two `gate_classes` keys the gate actually looks up,
  `shared` and `exclusive` in bytes for one gate, since heavy and
  light belong to the memory floor and a pool file that puts them
  there prices no gate at all.

## [0.32.0] - 2026-12-29

### Added

- Audit prices Eden redirection output in both editions, and it only
  reports what it finds (#3487 antlir-output-routing, the census
  slice). The payload gains `redirection_output` beside a top-level
  `redirection_output_gap`, covering every recorded redirection except
  `buck-out`, so a build tool's layer directory stays a configured
  instance rather than a name in the tool. A slot box censuses
  nothing, and neither does an audit whose needed host mount table
  can't be read, because partial rows would imply searches that never
  ran; mounts otherwise come from that table, judged by parent ids so
  hidden mounts don't price anything. Ownership comes from a slot
  record, its redirection record, and the roots removal proves, while
  `derived_state` says separately whether the link or bind is still
  live, so a dead bind doesn't erase proven bytes. Inferred rows are
  visible mounts under a known checkout that no record claims, and
  unattributed rows claim only what the census searches -- mounts
  below a checkout place under the Eden mount root and targets inside
  unregistered slot directories -- since that isn't the whole residue
  picture, and the guide names what stays uninventoried. Only provable
  rows carry bytes, and nothing in one adds up to a chargeable total
  or a deletion return: ordinary files count by allocated blocks, the
  walk stops at each btrfs subvolume root rather than refusing it, and
  subvolumes carry their own qgroup referenced and exclusive bytes
  with no summed total beside them, because leaf exclusive bytes miss
  extents shared inside the target. Quota mode and inconsistency ride
  with the pool, overlap and list completeness are fields, and
  identity, `measured_at`, and stale-row revalidation keep a row tied
  to the snapshot audit took. An unreadable tree, a missing qgroup
  read, or a spent share is a named gap with null numbers, never a
  zero. The census budgets 100000 entries and 30 seconds in all,
  privileged reads and their cleanup included, divided in fair
  per-slot shares with caps on records, scans, and command output,
  and each pool's
  qgroup table is read once; Python clips the wall to `--scan-timeout`
  and publishes a metrics phase. Verdicts and exit codes don't change,
  targets under a known checkout refuse before any walk, and cleaning
  waits for set-aware accounting and a dry run against a real
  registry.

## [0.31.0] - 2026-12-29

### Added

- Disk pools (#3485 backed-production-admission): a host pool file
  (`~/.local/etc/host-limits/disk-pools.toml`) can make slot create
  admit against summed reservations, and `wrkslots disk-pools`
  reports and reconciles the ledger with no project needed. An absent
  file means admission isn't enabled, required numbers have no
  defaults, and a malformed file refuses by name. One pool owns one
  ledger under one flock, so a second registry meets the same sum.
  Backed pools sell only against allocated bytes and qgroup evidence;
  ledger-only pools say so wherever they're named, still check the live
  free-space floor, and carry a drain date whose expiry is a named gap. Sidecars move to v2 with the pool,
  an exact-key owner record, a lease, a purpose, the backing class
  judged at admission, and the pool file's digest, and an older reader
  refuses v2 by schema. Create charges just before its journal under
  the journal's operation id, the journal names the reservation back
  on every rewrite, commit needs proof, removal through a finish
  journal releases an exact row once the slot is proven gone, and a killed creator's bytes stay counted while its
  retry resumes the row or reconcile frees an abandoned one. Refusals show the
  arithmetic, the largest   admissible request, the holders, and the remedy.
  `--override-disk-floor` bypasses only a ledger-only pool's live free
  floor and records itself; it never reaches past a summed budget or
  proven backing. Existing slots enter as grandfathered rows at
  measured bytes plus headroom and only shrink, holder-clean build
  output carries no protection and reconcile frees it at any time, and
  cleanup stays
  ungated by free space. No lane lifecycle exists for a
  reservation image yet, so a backed slot pool refuses create by name,
  and register, import, recycle growth, a missing cache root, and
  ceiling raises still stand open. The other edition refuses
  `disk-pools` by name, and a standing pool file refuses its writers
  host-wide while readers keep working.

## [0.30.3] - 2026-12-29

### Fixed

- The drafts-bundle reader reads changegroup version 03, because the first
  live proof of 0.30.2 refused safely on exactly that: the suitable slot's
  bundle and all 25 retained bundles beside it were version 03 under bzip2,
  with their trees in a treegroup and no storage flags, while every fixture
  Sapling wrote on a gate host came out version 02 whatever the configuration
  said (#3500 eden-salvage-narrow-verification). Nothing was removed. The
  version adds two flag bytes to each revision header and an empty chunk
  between the manifests and the files, and the reader now takes both in every
  section while keeping each refusal it already made: a revision whose flags
  say its text is censored, an ellipsis or a pointer to content stored
  elsewhere refuses with its flags rather than hashing a pointer and calling
  the file proved, directory manifests inside the changegroup and the
  treemanifest parameter refuse by name, and an unknown version refuses
  exactly as 03 used to. The fixtures keep the retained joints without
  copying another repository's work in — Sapling writes the bundles, only the
  version's framing moves, and Sapling unbundles the result and reads a file
  out of it — beside a flat manifest at 03, which is the one section the
  retained bundles all had empty. No patched salvage has run against a real
  slot yet, so the issue stays open for that proof.

## [0.30.2] - 2026-12-29

### Fixed

- Eden salvage verification no longer moves the public ancestry to prove a
  handful of drafts (#3500 eden-salvage-narrow-verification). Fifteen real
  removals had each spent their whole pool seeding a scratch with a public
  base tens of millions of revisions deep, while their drafts bundles took
  seconds. The reader now reconstructs every commit, file and tree revision
  in the drafts bundle and hashes each one to its node, then checks what the
  drafts name: changed-path trees and files, every merge root, and each entry
  the carried parents let it compare, because a bundle with no file groups
  and a merge with no root both unbundle cleanly without that. A mode change
  against a public base is placed from the draft's patch or a scoped diff,
  since the bytes can't tell it from a missing file group, and the receipt
  names the two limits that stay -- subtrees below a merge root whose parent
  stands with the bases, and a mode-only file's node beside its content and
  mode. The archive proves itself without the checkout, and the receipt
  names the bases a restore needs. Patches import without a working copy in
  a lazy clone of the backing's remote upstream where one stands, with the
  bundle unbundled into it and auto-pull off, because a local clone of a
  lazy mount copies gigabytes
  and aborts and a full checkout hits Sapling's tree limit. A backing with no
  remote keeps the local clone, and archives with nothing to import don't pay
  for a scratch at all. A base a selective clone doesn't hold is pulled by
  name, and a scoped files read is judged on its stderr beside its code, so a
  fetch that never landed can't verify a removal, while a bracketed filename
  doesn't fail one. Timed-out data calls name their kind, the counts, the
  sizes and the host load. The pools don't move and there's still no flag.
  Eden removal stays with the Python edition; the version moves both.

## [0.30.1] - 2026-12-29

### Fixed

- `recover --abort-create` finishes a failed create whose planned
  branch a later slot made (#3503 abort-held-branch). The create died
  at `git worktree add` with `created: []` and empty image storage,
  the retry under a second name committed the candidate on that
  branch, and the abort refused with "created branch ... moved"
  while the journal blocked ordinary changes to every other slot.
  When another ACTIVE row names the same repository and branch and
  Git reads that branch in that row's registered worktree, the abort
  keeps the branch, names the holding slot, and removes only the
  proven empty storage and journal, so the holder's tip and
  uncommitted work don't move and other slots move again. A detached
  or absent checkout doesn't count, a moved branch nobody holds
  still refuses, and the use census still runs whole. Create
  recovery stays Python-owned; Rust refuses the same journal
  untouched, and a differential pins that.
## [0.30.0] - 2026-12-28

### Added

- `recover-absent-agent-row` finishes a row whose checkouts are gone
  and whose slot stands only as its own empty worktrees-image
  subvolume (#3499 empty-dead-subvolume-recovery). Nothing reached
  that shape before: this command counted the subvolume as physical
  storage, `recover --abort-create` needs a create journal an
  ACTIVE row hasn't got, and rmdir answers busy on the bind. The
  plan names the storage step first and writes nothing. With
  `--apply`, recovery proves this project's image by its loop
  backing, this slot's subvolume, no foreign or stacked mount, and
  emptiness through the checked descriptor, then re-runs the whole
  census, re-proves the subvolume empty, and removes it through the
  ordinary slot removal before any rescue ref or registration
  step, so a flat Git checkout's registration can go too. The
  journal names the planned subvolume, so a crash in either window
  after the unmount (the record dropped, or the subvolume deleted
  with the directory still standing) resumes under the same census
  instead of stranding an empty plain directory no mount proof can
  judge, and content in that leftover still refuses intact. Audit
  reports the shape as `RECOVERABLE` with this command as its
  reason. Content beneath a bind
  re-establishes the bind and deletes nothing. A gone Eden
  checkout is judged in its backing store, which must still know
  the recorded head; recovery pushes nothing for it and touches no
  backing. The journal carries the planned step under a version
  floor, the archive says recovery removed the subvolume, and Rust
  reads the journal while routing the removal to Python by name.

## [0.29.0] - 2026-12-28

### Added

- `finish` relays out of a slot box (#3493 finish-relay), joining
  `adopt`, `heartbeat`, `write-handoff`, `release` and `transfer-owner`
  on the host relay. A boxed owner used to be unable to retire its own
  slot: inside the box `finish` refused on the read-only configuration
  lock (`[Errno 30] Read-only file system`), and from outside it
  refused because the recorded owner, the one process guaranteed to be
  inside the box, is never in the caller's ancestry. The host now runs
  the ordinary finish after proving the caller from the relay pipe
  (a live holder descended from the recorded owner, inside the slot's
  own slice, with every pid taken from the pipe rather than from the
  shim), so the owner-alive proof, the generation check, the clean-tree,
  per-commit accounting, remote-identity and path checks, the event and
  the handoff record are the ones a direct run produces. A relay for
  another slot, a forged or dead owner, a wrong generation or a
  coordinator claim refuses, and outside a box nothing relays and the
  ancestry proof is as strict as before. The host refuses a coordinator
  claim on `finish` or `transfer-owner` in every spelling the argument
  parser accepts (`--flag=value` and unique prefixes included), where
  `transfer-owner` used to compare whole words only. Both editions
  change together.

### Changed

- A slot created with `create --offline-reason` now carries that
  declaration into `finish`, `recover-unbound-owner`, `slot-blockers`
  and removal's re-check, which make no remote probe for it (#3493
  finish-relay). Both editions take it: the Rust recovery writer reads
  the same declaration, and the recovery handoff carries its own
  limitation line (`recovery made no remote probe`). Before, an
  offline slot's remote answered the refresh with a refusal
  (`checkout-unsafe: ... CONNECT tunnel failed, response 403`) that
  nothing the agent did could clear. The declaration is read from the
  registry's verified event log, matched to the slot's creation time,
  and a registry without an event log or a slot created online keeps
  today's authoritative fetch. What stands in for the remote listing
  is the checkout's own recorded remote-tracking refs, read as
  `unpushed` reads them without a refresh, and the remote identity
  digest recorded at create; a 403 is never read as containment. A
  commit those refs don't contain stays unaccounted and finish refuses
  it, naming the remedy (publish and refresh the refs where the network
  is reachable, or `--discard-unaccounted` for a verified local
  bundle). The offline slot's handoff carries one added limitation
  line saying no remote probe was made. Removal's salvage of the
  checkout is not part of this: it still asks the remote, and the
  Python edition falls back to a verified local archive with a
  warning. No persisted format changed.

### Documentation

- The guide's "Limits of the box" states two measured limits: sibling
  slots stay readable, because the control directory binds read-only
  rather than hidden, and the slot's slice carries `TasksMax` (default
  8192) and a `CPUQuota` only where configured, so the slot's own
  `memory.max` and `memory.high` stay unset unless `limits.memory_max`
  and `limits.memory_high` are set (the shared `wrkslots.slice` may
  still cap them through `limits.all_slots_memory_max`). The guide
  also says how to find a slice's real unit name, which is escaped and
  can carry the caller's slice as a prefix. The relay section covers `finish` and
  offline slots, and the view section no longer says `finish` runs
  outside the box.

## [0.28.5] - 2026-12-28

### Fixed

- A census on a loaded host no longer refuses an ordinary exit it
  never waited for (#3495 census-exit-wait-budget). The two seconds
  a pass may spend rechecking processes in `do_exit` are a budget of
  waiting now, in both editions, where a deadline taken from the
  first exiting process let the scan itself spend them: a snapshot
  of a large `/proc` takes far longer than that, so a process met
  late got a 0 ms wait and refused the removal. The bound hasn't
  moved, since a pass still waits at most two seconds in all and a
  process stuck in `do_exit` still refuses by name. The handoff
  test that builds a tmpfs in a mount namespace is also declared in
  the namespace inventory, as the allowance it is, since it skips
  when the probe fails.

## [0.28.4] - 2026-12-28

### Fixed

- A loaded host can retire a finished Eden mount without the batch
  (#3494 eden-mount-removal-defects). Sapling's removal calls are
  priced by class now: probes and revsets keep 120 seconds, while a
  data call -- the bundle and its seed, an export, the working-copy
  diff, one parent file, and the unbundle, clone, pull, goto and
  import that prove them -- takes whatever its pools have left,
  since ten real bundles refused at the old cap having spent about
  133 of their 900 pre-destructive seconds. The pools don't move, so
  a locked proof can't borrow the unlocked allowance and there's
  still no flag. Salvage also reads `sl files -v -0` past Sapling's
  own hook announcements, which `-v` being the global verbose flag
  puts on stdout around the records; exactly those whole lines go,
  and only where Sapling puts them, so a path holding a newline
  stays whole. Ordinary `remove --no-lock-budget` takes the batch
  census's daemon rule at last, exempting the slot's own Eden daemon
  and its `.eden-state` records instead of refusing every live Eden
  slot on its daemon log, while a checkout descriptor beside that
  log still refuses and names itself.

## [0.28.3] - 2026-12-28

### Fixed

- Eden salvage no longer refuses a slot for having committed
  anything (#3372 eden-salvage-working-copy-parent). Wrkslots now
  reads `working_copy_parent` from `eden info` and judges Sapling's
  `.` against it, where `checked_out_revision` can stay at the base
  the daemon checked out. The clean proof and creation record that
  same working copy, so a committed slot doesn't archive the base it
  already left and a validate checkout that commits after its
  journal write doesn't look unmoved. A daemon that doesn't report
  the parent falls back to the checked-out revision, while one that
  reports it as anything but a node refuses in both editions.
  A rewritten draft reads `bundle-only` as well, because its extras
  aren't in any patch and the bundle carries the exact commit. What a
  slot owns didn't change: the ledger capture still reads the current
  stack, so a tip above a mid-stack working copy that no capture saw
  takes custody and stays in the backing.

## [0.28.2] - 2026-12-28

### Fixed

- `write-handoff` accepts a handoff in a boxed agent's private home
  layer, where it refused the file as indeterminate Git provenance
  (#3491 handoff-filesystem-boundary).
  The ancestor `.git` walk crossed every filesystem boundary while
  Git's own discovery stops at one, so inside a userns box it tried
  to lstat `/home/.git` across an autofs boundary and took the EPERM
  as unknown provenance, and on the host the relay's re-judgement of
  the same layer file found the Git harness marker across the state
  image boundary and refused a marker Git had rightly never seen.
  Both editions now stop the walk when a directory's device differs
  from the source parent's, before inspecting that directory's
  `.git`. A marker on the same device keeps the old behaviour whole,
  stale-marker refusal included, and a source genuinely inside a
  worktree still refuses, since a checkout's `.git` stands on the
  checkout's own device. The user guide also stops claiming that
  writing registry commands run outside the box, which its own host
  relay section had contradicted since the relay landed.

## [0.28.1] - 2026-12-28

### Fixed

- Recovery no longer deadlocks when a validation-batch seal was
  admitted during an unrelated removal's unlocked deletion
  (#3489 sealed-validation-disjoint-finish). The seal
  classification proves an ordinary finish disjoint from every
  sealed slot, checkout and Eden mount instead of requiring it to
  pair with the batch, while a private finish must still pair with
  its exact target. Interrupted creates meet the same proof with
  every path they own, so a checkout or mount standing on a fence,
  a derived Eden redirection or a symlink alias still refuses.
  Finish recovery, seal recovery and registration lookup now read
  global state through one shared finish-aware reader: each
  readable finish journal tolerates only its own exact
  active-and-archived midpoint, which keeps a removal killed after
  its archive from stranding the sealed finish, and keeps the
  permissive registration lookup from dropping a second
  repository's locks. The after-state check takes that reader for
  every finish, not only a sealed one, so a grouped agent batch
  member recovered beside a sibling's midpoint doesn't fail once
  its irreversible work is done. Unrelated slot-local actions beside a dead
  disjoint finish still refuse; recovery clears the state first.
  The other edition's journal classifier still treats any
  outstanding finish as potentially paired when it judges whether
  a seal is orphaned, so it can report such a seal as blocking;
  that reader gap stays named in #3489 rather than riding along
  without its own differential case.

## [0.28.0] - 2026-12-28

### Fixed

- `clean-caches` reaches an Eden slot's buck-out, where it reported
  the slot BLOCKED and would have left the bytes anyway (#2973
  buck-out-cache-root). Configured cache globs and the default
  checkout target are judged with Git, but cache selection never
  dispatched on the checkout's VCS, so Git ran in a Sapling backing
  and refused. An Eden checkout now contributes no in-checkout
  caches and nothing inside its mount is walked, in audit in both
  editions and in finish and import journals as well. A recycle
  journal can't carry Eden at all, because its validator refuses
  any non-Git checkout during provenance validation, while an
  outstanding `create-eden` journal still refuses cache cleanup
  and audit globally, before any slot filtering, as it did before
  this fix. Its cargo and
  buck-out roots live outside the mount. The derived root's removal
  empties `buck-out` beside deleting `cargo`, instead of reporting
  buck-out bytes in a REMOVED row and deleting cargo alone. Planning
  and deletion share the bound traversal, so links at any depth are
  leaves however they resolve, a mount crossing or unreadable
  directory reports in a dry run, and the buck-out directory itself
  stays for the redirection that names it. Nested `.git` metadata
  in a derived root is build output, as slot removal already held. The routed
  stores under `trees/` (#3472 target-output-enforcement) stay
  reported as `routed_target_bytes` and aren't cleared, because a
  live checkout points into them.

## [0.27.0] - 2026-12-26

### Added

- `python3 -m wrkslots.targetroute` routes a checkout's Cargo build output to the central build
  cache by symlink, repairs it on use, and refuses a misplaced target by name (#3472
  target-output-enforcement, disk master plan O10: zero target folders under worktrees, symlinks
  plus environment). #2946 shipped only the environment half, for `agentctl start --slot` boxes; the
  environment cannot reach `rs/bin/cargo-runner` (which unsets `CARGO_TARGET_DIR`), the validation
  steps that pass `--target-dir rs/target/...`, the pinned issue reader that builds `ext/minibeads`
  in place, a nested worktree (not a slot) or a lane started without a box, and a disk census found
  tens of gigabytes of real targets in exactly those. A tree root is derived, not stored:
  `<slot cache root>/trees/<leaf>-<hash8>/`, below the root #2946 already derives, with each route's
  store at `routes/<route>` so no two routes share one, so `remove` of a slot (both editions) deletes
  every tree root with it. `ensure` is idempotent under one lock per tree: it creates the link,
  repairs a dangling one, replaces an empty directory or one holding only Cargo's cache tag, refuses a
  link to anywhere else and a non-empty real directory by name (migrating one only on `--migrate`
  with no process or Cargo lock holding it, a verified copy and a named `--floor-bytes`, resuming from a
  crash and never reporting success with the old bytes left), and refuses to route when the cache base
  shares a mount or a device with the checkout or the home directory, which is what an unmounted
  scratch image looks like. `check` names every real Cargo output directory by its cache tag, wherever
  it sits to depth 12, and every migration leftover; `remove` deletes one tree root and the links its
  marker lists and nothing else, proving identity and holders under the tree lock; `retire` unlinks a
  checkout's routes for a `pre_remove_hooks` entry. `py/wrkslots/shims/cargo` is the PATH shim that
  runs the guard before Cargo (`cargo clean` and `git clean -fdx` remove the link, and the next build
  would otherwise recreate a real directory): it parses Cargo's argv properly, asks `cargo metadata`
  for the effective target directory, and refuses a target inside the checkout off the route;
  `py/wrkslots/hooks/target-route/post-checkout` links a worktree made by plain `git worktree add`.
  `WRKSLOTS_TARGET_ROUTE=off` is the rollback switch for the guard and the hook. The guard also covers
  `cargo install --path`, `--config=build.target-dir=...` after the subcommand and the Cargo calls a
  build script or test binary makes; an alias whose expansion carries `--target-dir`, a `--config
  <file>.toml` that sets the target directory and a script that runs the exported `CARGO` are declared
  limits, and `check` finds what slips through. A migration's "verified copy" is a content hash of every
  file plus links, links to directories and exec bits, and the source is set aside only if it did not
  change on either side of the read; an unreadable directory stops it. A leftover migration directory
  beside a store that is not proved makes `ensure` refuse (`orphan`) before it does anything else, and
  is deleted only beside a proved store; a marker that cannot be read, is not strict JSON in UTF-8 or
  lists no routes is refused (`bad-marker`) rather than claimed. An empty or tag-only target directory
  is replaced by an atomic swap that carries a build wrapper's in-flight tag file into the store, with
  no clock deciding the outcome.
  The Rust edition has no command in this release; both editions derive the same slot root and delete
  it, tree roots included, with the slot.

### Changed

- A routed checkout's lifecycle needs no configuration in either edition (#3472). `finish`, `audit`,
  `recycle` and `remove` treat an exact routed link (a symlink at a routed path whose target is the
  store derived for that checkout and route, in a tree root whose marker, when present, names that
  checkout) as a kept cache link: it is not ignored or untracked work, provisioning never records it (so
  a slot routed while it was created, or recycled with its links kept, still finishes after a `cargo
  clean`), `recycle` keeps it through its clean (the populated `ext/minibeads/target` submodule route
  included), and `remove` drops it with its checkout even when its store is gone or the rollback switch
  is set; flat and nested slot layouts alike. `finish` also refuses a foreign symlink at a path the host
  lists in `cache_globs` (found on the filesystem, so an ignored parent directory does not hide it, and
  unless provisioning recorded that symlink and it is unchanged), which it used to pass because the
  status excluded the glob before anyone judged what sat there. `clean-caches` skips it where a host
  lists the routed path in `cache_globs` and reports the bytes behind routed links as
  `routed_target_bytes`; it still clears only `<root>/cargo`, so the stores go with the slot. Every
  other symlink keeps its refusal.

## [0.26.4] - 2026-12-25

### Fixed

- `share-submodules` can convert a private clone that carries
  annotated tags, because the whole command works from one set now
  (#3446 wrkslots-share-transfer-sets). The inventory counted HEAD
  and every ref's object, tag objects included, but it judged
  reachability with `rev-list --all`, which lists commits alone. A
  tag the primary already held under the same name therefore read as
  unreachable, and the conversion's readback asked the same question
  again and refused a transfer that had just written every migration
  ref. The transfer refspecs were narrower than the count as well, so
  a private-only remote-tracking ref, stash or custom ref would have
  been counted without ever being carried. HEAD and every ref under
  `refs/`, by name and object, now travel through the command:
  reachability walks objects without their names, ref listings parse
  on Git's line feeds so a Unicode line separator can't mangle a
  name, and the fetch carries each ref whole under
  `refs/wrkslots/share-migration/<slot>/<keep>/refs/`, where the keep
  name flattens the submodule, with HEAD forced beside them. A stale
  keeper a reshaped ref would collide with moves to a fresh
  `residue-<n>/` name rather than going to a prune, in either
  direction. The readback asks the migration refs for each counted
  pair exactly, and one walk shows nothing below them is missing,
  since an up-to-date keeper can still have a tree missing below it;
  it doesn't read blob content, so it isn't an fsck.
  A private repository with linked worktree registrations blocks by
  name, because their HEADs aren't counted, and so does a store inside
  any checkout conversion deletes: one in its own checkout would go at
  that removal, and one in an ancestor or earlier sibling would go
  before its own fetch. The keeper mover deletes with `--no-deref`,
  and a symbolic ref at a counted destination moves aside too, since
  a link to a branch nobody promised to keep isn't a keeper. Every store is recounted immediately before any deletion, so a
  ref that appeared by then keeps the store that speaks for it, though
  a later change isn't protected. Sound residue beyond the counted set
  doesn't refuse the repair, although a moved HEAD overwrites `head`
  and a broken keeper can still make Git refuse; reflogs, pseudo-refs and dangling objects stay
  outside the set. The command is Python-primary, so no second
  edition carries the fix, although every version copy moves together.

## [0.26.3] - 2026-12-23

### Fixed

- Doctor and `share-submodules` no longer call a slot healthy when
  Git can't open its submodule (#3386 dead-private-module). A
  `.git` file naming a deleted `.git/modules/<name>`, or a malformed
  gitfile, isn't linked-shaped, so the pointer judge correctly
  returned no problem for it and the populated gate then dropped it:
  the inventory listed nothing, both doctor walks stayed quiet, and
  `--apply` reported a successful repair of nothing while plain Git
  in the top checkout exited 128. A separate judge now answers for a
  `.git` entry the pointer judge declines, without Git discovery and
  without a Git process, because discovery walks past an empty
  `.git` directory to the slot itself and opens a sound symlink as
  whatever repository the link names. The judges, the checkout
  locator and the fence repairs share one strict pointer parse,
  and the admin's `commondir` and `gitdir` links go through the
  same core, because a stripping copy in any of them is the same
  hole one file further in: a trailing space in `commondir` left a
  pinned shared submodule reading as shared while Git exited 128,
  a NUL in either link crashed the inventory, and the nested
  repair's stripping gitfile read resolved the neighbour of a
  module directory ending with a space, so a fence repair either
  refused a sound submodule or wrote its checkout into that
  neighbour's `core.worktree` and reported success. Discovery
  splits what Git prints on LF alone for the matching reason,
  since `splitlines` also splits on the vertical tab and form feed
  Git accepts in a submodule's name, and the `.gitmodules` and
  worktree-config `-z --list` listings are read as bytes through one
  shared parser, because a text read
  turned a CR in a submodule's name or path into an LF and the
  declaration vanished before any walk could judge it. An empty or
  valueless `core.worktree` is a pin the fence repair refuses too,
  since Git exits 128 in either shape. A tab or no space after
  `gitdir:`, an embedded NUL and a trailing space naming a
  different directory don't slip past as sound now, while CRLF,
  blank lines after the line, no final newline and a path that
  itself starts or ends with a space still parse. The parse isn't
  Git's exactly, since Git truncates at a NUL and this one blocks
  the link by name. The
  inventory and the apply name it, as do the sharing pass, recycle
  admission, identity, the source preparation state, the
  private-history scan and the setup-hook installers; doctor's
  worktree-config check names a broken slot checkout while its
  shared walk stands aside, although a dead source earns the
  preparation row beside the worktree-config finding, because that
  walk dedups the source across slots and the slot side is
  sometimes the only way to reach it. A malformed top checkout
  refuses before any submodule pin stands, and a dead leaf still
  leaves its component's pin standing. The
  populated gate keeps its meaning for removal, with one monotone
  widening: it takes the strict parse or the legacy stripping
  read, so an empty, missing or deinited directory shares normally
  and a fenced copy's dead git directory stays no authored work to
  inspect, while a module directory whose name ends with a space,
  which Git creates itself, reads as the private clone it is
  instead of vanishing. A sound checkout sharing can't name stays
  private on purpose: where the resolved checkout path or the module
  repository's path carries a carriage return, a line feed or a
  non-UTF-8 byte, Git would write that path into the linked
  worktree's pointers and the strict parse wouldn't read them back,
  so create declines it before fetching, preparing or adding
  anything and the hook's stock clone serves it, the inventory blocks
  it with no reclaimable bytes, the apply refuses in its preflight
  rather than deleting the checkout first, and doctor doesn't call it
  shareable. A plain sibling still shares, and a pin refusal after a
  worktree is added now takes that worktree back out instead of
  leaving a registration no retry can repair. Nothing deletes the broken
  checkout's files or clones over them. Submodule sharing remains
  Python-only, as it was, and a structurally sound git directory
  whose `HEAD` is garbage still reaches discovery, where the
  inventory blocks it generically.

## [0.26.2] - 2026-12-23

### Fixed

- A clean shared-submodule slot stays clean when the primary
  reconnects (#3384 shared-submodule-worktree-pin). Preparation moved `core.worktree` out of the module
  repository's common config, but Git writes it back on every
  submodule update in the primary, and a linked worktree without a
  value of its own then resolved that relative shared value from its
  admin directory and reported the module git dir itself. Every
  linked worktree either edition adds now pins its own location when
  a shared value could hurt it, before hooks run; create recovery
  pins an existing top checkout before hooks, fence repairs repoint
  the pin, and recycle pins a vulnerable clean slot.
  `share-submodules --apply` repairs a slot that's already phantom,
  nested submodules and a common value naming a deleted path
  included, because finish and recycle see that slot as dirty.
  The pointers outrank Git discovery, so a copied checkout whose
  admin names a sibling blocks by name instead of reading as
  repaired, the sound pins stand before conversion preflight, and
  every pin's return is checked. Preparation treats the regained
  common value as unowned rather than refusing the second create.
  Doctor validates the main and linked pins before the shared value
  arrives, without flagging a healthy prepared repository or
  inventing a main worktree for a bare mirror, although a main
  checkout flipped to `core.bare=true` still gets judged and a
  pruned submodule admin blocks by name rather than reading as
  unpopulated. Submodule sharing itself remains
  Python-only, as it was.

## [0.26.1] - 2026-12-21

### Fixed

- The readers soak stops corrupting boxed commands (#3328
  headless-slot-box). The dispatcher and the Rust Python-argv
  translator both split at the first literal `--`, command families
  included: the capability scan reads only the head, the project
  globals join the end of the head, and the caller's tail rides
  through verbatim, so `--root` no longer reaches a boxed harness
  while Rust discovers the project from the cwd. Without a separator
  the argv is exactly the one always built.
- `--require-in-place` keeps its pid promise whole by dropping
  `WRKSLOTS_DENY_LOG` from the command's environment, with a note when
  it was enabled, since strace in front of the command would be the
  process the caller pinned. Build-cache roots aren't inherited into a
  box either: the box exports only its own slot's roots, so an exported
  `CARGO_TARGET_DIR` no longer sends a cache-off slot's builds into
  another slot's cache, and `sandbox.env` can still set one
  deliberately.

## [0.26.0] - 2026-12-20

### Added

- `shell-command --format json` renders the boxed `argv` beside the
  line in both editions, and `run --require-in-place` refuses rather
  than changing the process ID (#3328 headless-slot-box). The words
  are built once and the line is quoted from them, so they can't
  drift: `argv` drops only the shell's leading `exec`, keeps the real
  interpreter a forking wrapper would have hidden, and leaves the
  command last behind the one `--`, which lets a caller that spawns
  the process itself append its launch arguments at every spawn
  instead of parsing a shell line or rebuilding `run`'s words.
  `shell-command` also takes `--require-in-place` and a repeatable
  `--read-write`, passed through only when asked for, so a caller that
  asks for nothing new gets the line it always got, byte for byte. The
  placement check runs at spawn, since a user manager that stops
  answering days after an earlier proof found D-Bus up is exactly the
  case a headless wrapper meets when it restarts a harness; the
  default still falls back to `systemd-run --scope`, `--place-only`
  and `--in-scope` refuse the flag by name, and root isolation still
  execs sudo in front of the command. `run` and `box` stay with the
  Python edition at dispatch, so the Rust edition renders the same
  Python entry it always did, with its unwired scope plans carrying
  the same refusal.

## [0.25.1] - 2026-12-20

### Fixed

- Both editions honour their declared toolchain floors again
  (#2895 hosted-recovery-gate). The Rust create writer compares
  the worktree root git reports as a path, the way the Python
  edition already judged it, instead of comparing a `String`
  with a `PathBuf` — an impl newer than the declared Rust 1.85
  MSRV, so the hosted MSRV check couldn't compile the crate at
  all. On Python 3.10 the TOML reader now loads where a floor or
  buck-settings file is actually read, and the package declares
  the `tomli` dependency those paths need there; `--help`,
  `--version` and the guides therefore start in an environment
  without it, a present memory-floor file still fails closed,
  and reading buck settings without it names the install that
  repairs the environment.

## [0.25.0] - 2026-12-20

### Added

- `shell-command` and `run` take the slot type from the record
  (#3132 slot-type-launch). Slot names are unique across types, so
  an omitted `--slot-type` doesn't leave a guess behind, while the
  old agent default refused every validate slot a launcher asked
  about — and agentctl never named the option at all. A type the
  record doesn't hold still refuses in either direction, the JSON
  reply gains `slot_type` and the printed `run` line carries the
  held type, so a launcher judges what it may bind from evidence.
  A coordinator box carries no type and refuses the option, and
  the image verbs keep their agent default because they address
  storage by type and name rather than asking a record. Both
  editions answer `shell-command` identically, which the
  differential proves for agent and validate slots, Git and Eden,
  an alias included; `run` stays Python in both editions, since
  the printed line names the Python entry and the Rust CLI refuses
  `run` by name.

## [0.24.1] - 2026-12-20

### Fixed

- Create journals are readable again in both editions, and an interrupted `create --attach-branch` can actually finish. **Persisted format:** a planned checkout that attaches a pre-existing local branch now records `attach_existing: true`, and a journal carrying one also carries `x.min_wrkslots_version: 0.24.1`, in the journal file and its event-log copies alike. Ordinary create journals gain neither the field nor the floor, so older readers keep reading them exactly as before, while an attach journal refuses an older reader by version instead of being misclassified. Readers still demand exact keys, with that one known boolean optional.
- Journals the broken 0.24.0 writers left aren't stranded. Python wrote `attach_existing` on every planned checkout before any reader understood it, ordinary creates included, so an explicit false reads as an ordinary checkout and a recorded attach resumes. Rust recorded no attach state, wrote `task_scope: null` for an unscoped create, and journaled a failed hook's stderr beside its return code; the null now reads as none recorded, that stderr reads as the detail it is, and writers produce neither, while a stateless attach journal refuses resume fail-closed rather than guessing that resetting the branch is safe. Abort deletes only a branch it can prove the create made, from a reflog holding exactly that creation at the recorded start and no same-name remote-tracking branch, so an up-to-date stateless attach, one the worktree add already reset, and a merged branch contained only in the landed ref all keep their branch. Either the preflight or the deletion decision keeps a branch, so a prune during removal can't erase protection, and the abort names every branch it kept.
- Classification treats a recorded attach branch as the journal's own state in both editions. Resume proves the branch still isn't checked out elsewhere and still carries no unpushed commits before resetting it to the recorded start, and `--abort-create` never deletes a pre-existing pushed branch, whether the crash came before or after the worktree add.

## [0.24.0] - 2026-12-20

### Added

- `create --attach-branch` (both editions): allows `create` to attach an existing local branch when it is not checked out in another worktree and its tip is already contained in a ref on the configured remote (attaching at explicit `--start`, else `refs/remotes/<remote>/<branch>`, else the local branch tip). Refuses if the local branch has unpushed commits or is checked out elsewhere, and creates the branch normally when it does not yet exist locally.

## [0.23.0] - 2026-12-20

### Added

- `pre_remove_hooks` configuration key (both editions): shell commands or `{command, slot_types}` entries run in order in every checkout before `remove` takes the global locks or salvages/deletes anything, with `WRKSLOTS_*` slot/checkout environment variables and ambient Git location variables cleared. A non-zero exit (or failed start) refuses the removal with the hook's output while leaving the slot untouched. Explicit single-slot `remove` accepts `--skip-pre-remove-hooks` (with `--coordinator-authorized`) to bypass configured hooks when needed.

## [0.22.0] - 2026-12-20

### Added

- `clean-caches` now accepts repeatable `--exclude SLOT` to keep named slots untouched during `--yes` or report-only sweeps, reporting them as `EXCLUDED` with `exclude_reason` (and `"excluded"` in JSON output). `--exclude` cannot be combined with `--only` and refuses unknown slot names before deleting anything.

## [0.21.14] - 2026-12-20

### Fixed

- A custody-only Eden archive with its custody emptied or
  deleted no longer verifies (#3187
  wrkslots-eden-remove-aggregate-timeout; Python edition, since
  the Rust edition refuses Eden removal). Custody was the only
  thing that archive preserved, and reading its absence as an
  older archive was wrong in the same way the parent bytes once
  were: an older archive always had files, drafts or a moved
  revision, so a receipt with none of those and no custody, at
  its recorded head, isn't a shape any version wrote.
  Verification now fails that hollow archive by name and the
  manifest rebuild refuses it. The digest lookup gives it the
  same no-proof answer a malformed list gets, because finding
  it would skip the salvage that repairs it and refuse under
  the locks instead, so mounted reuse rewrites both shapes from
  the current census while a gone or not-mounted checkout
  refuses. The fix goes no further than the invariant, and
  deliberately so: custody still isn't compared against a fresh
  census, since sibling activity mustn't invalidate a standing
  proof. The custody sentences around it now carry their real
  width too. A list edited while a proof stands in memory fails
  the re-check by name, where a well-formed list edited between
  attempts is the snapshot reuse adopts; the census covers the
  unrecorded candidates rather than whatever a failed capture
  missed, with rewrite relatives of recorded drafts staying
  accounted; and the ledger is the only thing that feeds the
  bundle and the exports, though a bundle carries intermediate
  draft ancestors down to the public bases, so a custody draft
  can ride in one as an ancestor. The real removal's 859 drafts
  aren't called foreign any more either, since the split between
  ledger nodes and adopted orphans isn't recoverable from that
  archive. The stack still hasn't regated, landed or touched a
  real daemon.

## [0.21.13] - 2026-12-20

### Fixed

- Dead-owner Eden salvage archives the ledger and takes custody
  of the rest, so a clean checkout in a busy shared store can be
  removed at all (#3187 wrkslots-eden-remove-aggregate-timeout;
  Python edition, since the Rust edition refuses Eden removal).
  The census used to union in every draft no slot's ledger
  recorded, which is how a real review slot at its recorded head,
  with seven ignored files, enumerated 859 drafts in 290
  disconnected components, exported 701 of them and then spent
  Sapling's whole 120-second cap writing an 885 MB partial patch
  for a landing-scoreboard merge older than the slot. Siblings
  mark exact nodes on purpose, so amended versions, hidden
  predecessors, a removed slot's leftovers and anything committed
  directly in the backing all arrive unrecorded, and no pool
  number fixes a census that wide. Only the ledger capture now
  feeds draft classification, the bundle and the exports, which
  restores finish accounting's attribution rule to salvage. The
  unrecorded candidates go into the receipt's `unjudged_custody`
  list, named against the backing repository, because
  `eden remove` never destroyed them: removal takes the mount,
  the daemon and the slot's state, while the backing is shared
  storage outside the slot, so the drafts stay readable there and
  the context is what's worth keeping. A stack abandoned between
  captures is in that list, and so is a stack a failed capture
  never recorded, since the census covers the unrecorded
  candidates. Rewrite relatives of recorded drafts stay
  accounted rather than listed -- a hidden predecessor is in
  neither custody nor the bundle -- beside a sibling's recorded
  draft, which isn't custody, and a disowned one, which stays
  disowned. Custody alone still takes the gated path and
  archives a receipt and nothing else. A merge this slot owns
  isn't exported either, since `sl export --git` diffs one against
  its first parent and verification only ever re-hashed the
  result; a header record naming the bundle as the carrier keeps
  the receipt's shape and its `bundle-only` proof level for this
  reader and an older one. The read-back clones only where a
  non-merge draft patch or a working-copy patch needs proving, so
  custody-only, untracked-only and merge-only archives don't pay
  for a clone of the backing graph. Custody sits outside the
  manifest digest, so a sibling committing during a removal can't
  invalidate a proof that stands and reuse keeps the archive's
  snapshot. A list edited while that proof stands in memory
  fails the re-check by name, while a well-formed list edited
  between attempts is the snapshot reuse adopts, and an
  orphan appearing after a clean census refuses for the rerun to
  record. Nothing yet refuses to delete or reseed a backing while
  custody receipts name unjudged drafts in it, and the guide says
  so. A genuinely large stack this slot owns can still refuse on
  the pool over its own work. The stack still hasn't regated,
  landed or touched a real daemon.

## [0.21.12] - 2026-12-20

### Fixed

- The guide says what the Eden pools and the removal report
  actually cover (#3187 wrkslots-eden-remove-aggregate-timeout;
  Python edition, since the Rust edition refuses Eden removal,
  and the guide is the tool's own userguide output). The pools
  are the only bound Eden *calls* answer to, while the
  in-process hashing, the archive re-hash and the teardown's
  recursive deletes beside them answer to no time bound at
  all, so a hung daemon can still hang a plain FUSE read on the
  inline routes; 60 seconds is also the item budget before the
  salvage work a slot carries scales it, up to 600. A pure-Eden
  item reports `seconds_before_deletion: null`, because its
  finish never ends the item deadline, and the field holds the
  real wall time only where a finish -- the Git finish, a mixed
  row's included -- ends one at its first deletion. No removal
  behaviour changed. The salvaged regression now spends past
  both item clocks in the archive copy, and the whole clean and
  salvaged regressions each spend past both in the removal
  sequence's cleanup and the teardown as well as the
  enumeration -- a clean checkout archives nothing, so it has
  no copy -- and none of those stretches can drop out silently,
  and the stack still hasn't regated, landed or touched a real
  daemon.

## [0.21.11] - 2026-12-19

### Fixed

- Eden work no longer spends the removal item budget, so a
  clean checkout that fits its pools can't refuse at the
  registered liveness command before that command runs
  (#3187 wrkslots-eden-remove-aggregate-timeout; Python
  edition, since the Rust edition refuses Eden removal). The
  item clock starts before the pre-lock Eden pass and counts
  reaped Sapling children in full, which is how a real reclaim
  reached 775.9 CPU-seconds and 836 wall-seconds against a
  60-second budget while liveness itself answered in half a
  second. Eden stretches now spend neither clock on any route
  that carries an item deadline, in-process FUSE hashing
  included, and the phase names the Eden pass while it runs.
  Nothing else gets the exclusion: admission and liveness,
  censuses, registry work and every Git command keep the item
  budget, mixed rows included, while the locked proof pool and
  the destructive reserve keep refusing exactly as they did.
  The stack still hasn't regated, landed or touched a real
  daemon, so the interim rule stands.

## [0.21.10] - 2026-12-19

### Fixed

- The guide says what a grouped census refusal leaves behind
  (#3187 wrkslots-eden-remove-aggregate-timeout; Python edition,
  since the Rust edition refuses Eden removal, and no production
  code changed here). The stack's first gate came back with six
  red shards out of 131 steps, and every one of the thirteen
  cases was the stack's own, which the solo controls on the base,
  the tip and this tree settled case by case. Eleven of them are
  every case that drives the fake image kernel, whose
  `mount_table` hadn't learned the timeout the verification read
  now always carries, so each command died at config load before
  it could judge anything. One case stubbed `subprocess.run` for
  qgroup telemetry that runs through the bounded session runner
  now, which let a real `sudo` spawn into an empty `PATH`; it
  records both bounded commands with their argv and bound, and
  traps the unbounded fallback. The last case still expected a
  grouped census refusal to keep its journal and fence, and
  that's the behaviour this stack deliberately replaced, because
  the kept journal and the batch seal made the refusal's rerun
  advice false. The Git case now proves what the Eden case
  already did for the deadline shape: no journal, seal or fence
  stands, the slot stays active at its canonical path, and the
  clean rerun removes it. The review's non-blocking residual
  rode along too, so the supervised host-table case pins the
  tighter side of its minimum with a recorded 2.5-second call
  answered from canned mountinfo, rather than only the
  supervisor clipping a generous caller. Nothing has regated or
  landed yet, and no real daemon has been touched.

## [0.21.9] - 2026-12-19

### Fixed

- The guide no longer gives a successful Eden `umount` an
  original problem it hasn't got (#3187
  wrkslots-eden-remove-aggregate-timeout; Python edition,
  since the Rust edition refuses Eden removal, and no code
  changed here). A host-table read that spends what a pool had
  left is just an unreadable table outside supervision, but
  what that leaves standing depends on the `umount` behind it:
  the original problem where one failed, and the verification
  problem (`cannot verify redirection unbind`) where one
  succeeded, with only the next external call meeting the
  spent pool either way. The delta review that caught the
  wording also found the supervised host-table case couldn't
  tell pid 1's table from this process's own, or a supervised
  child from the bounded unsupervised one, since every
  namespace has a root entry and neither child abandoned
  anything. It now pins the payload the parent sends, the call
  child it spawns and the path the child's op actually opens,
  with an unreadable table framed as the `OSError` a direct
  read would raise and pid 1's real root mount id kept beside
  those records. The stack still hasn't gated, landed or
  touched a real daemon.

## [0.21.8] - 2026-12-19

### Fixed

- The Eden unbind judges its `umount` by the host mount table
  now, on both the failure and the success path (#3187
  wrkslots-eden-remove-aggregate-timeout; Python edition,
  since the Rust edition refuses Eden removal). The privileged
  command runs in the host namespace wherever wrkslots sits,
  because a caller outside it gets wrapped in a user-manager
  service there, but the table behind the result was this
  process's own everywhere but a coordinator box. A delta
  review caught what that costs in a peer namespace, which
  needn't hold the mount point at all: a busy host bind read
  as already unbound, so a rollback could delete the storage
  and the only redirection record behind a live bind, and a
  successful umount couldn't show a stacked copy the host
  still held. The ordinary tests forced the host namespace
  and stubbed one table for both views, which is why they
  couldn't see it. Both reads take the host table in the
  clipped, killable shape the coordinator route already had
  -- that route through the user manager unchanged, and
  everywhere else a supervised child inside a scope or a
  bounded process group outside one -- rather than the
  plain host reader, which read `/proc/1` direct with no
  timeout or supervision and raised another module's error. An unreadable host therefore keeps
  the original problem, and a supervised failure or a pool
  spent before the read still propagates as itself. The guide
  also separates that refusal from a read that spends what
  the pool had left, which is an unreadable table outside
  supervision. The stack still hasn't gated, landed or
  touched a real daemon.

## [0.21.7] - 2026-12-19

### Fixed

- A retry can now finish an Eden redirection unbind the first
  attempt started (#3187
  wrkslots-eden-remove-aggregate-timeout; Python edition,
  since the Rust edition refuses Eden removal). Keeping the
  rollback's storage behind a problem was necessary and
  wasn't sufficient, as a delta review's stateful probe
  showed: a mount point outlives its bind and neither caller
  removes it behind a problem, so any attempt that unmounted
  something before returning one left a journal whose every
  retry failed on `not mounted`, with nothing mounted and
  the slot kept for good. An ordinary partial success reaches
  that without any timeout, a table read that fails behind a
  successful `umount` does too, and so does a timed-out helper
  that eventually succeeds. The unbind therefore reads a
  fresh mount table behind an ordinary `umount` failure and
  treats a mount point it proves absent as already unbound,
  while a bind the table still shows or a table that can't be
  read keeps the original problem. A timeout keeps its rule
  of no table read in its own attempt, since the helper may
  still hold the namespace, and the removal route charges
  the read to its pools, with a pool that has nothing left
  before it refusing by name. The table reads on this path
  are fresh now, because the coordinator-box cache isn't forgotten by
  an unmount that runs through the other image module and a
  cached table can't prove anything about now. The stack
  still hasn't gated, landed or touched a real daemon.

## [0.21.6] - 2026-12-19

### Fixed

- A create rollback no longer deletes the redirection record
  its own retry needs (#3187
  wrkslots-eden-remove-aggregate-timeout; Python edition,
  since the Rust edition refuses Eden removal). The rollback
  is the unbind's second caller, and a delta review read it
  rather than stopping at the loop: it collected the unbind's
  problems and carried straight on to the derived symlinks
  and every slot entry, with only the last steps gated on a
  clean run. Before this stack the caller usually
  hung on a timed-out helper's pipes, which was accidentally
  safe for ordering, so the prompt return the reap bought is
  what exposed the deletion. Losing `.eden-state` doesn't
  recover, because `wrkslots-redirections.json` there is the
  only record the unbind reads, and a `cleanup-failed`
  retry would find no forms and could later report a
  rollback clean beside a bind that never went away. An
  ordinary unbind failure lost it the same way, although
  that half predates the stack. Any unbind problem now ends
  the rollback before a deletion, the stop the removal
  cleanup already made, so its journal keeps naming a
  rollback a rerun can actually finish. The bounded runner's
  docstring also scopes its stop claim to the privileged
  commands, since a timed-out mount-table read holds no
  mount lock and the unbind collects it before trying the
  next redirection. The stack still hasn't gated, landed or
  touched a real daemon.

## [0.21.5] - 2026-12-19

### Fixed

- A timed-out privileged redirection `umount` now ends the
  Eden unbind where it stands (#3187
  wrkslots-eden-remove-aggregate-timeout; Python edition,
  since the Rust edition refuses Eden removal). A delta
  review proved the limit with a real transient unit: the
  reap brings the caller back inside its timeout plus grace,
  while the unit keeps running, because a `systemd-run --user`
  service's parent is the user manager rather than a member
  of the client's process group. A root command can likewise
  outlive `sudo`. The loop used to turn that timeout into a
  problem string and carry on to the next redirection, mount
  table reads included, which was mount work behind a helper
  that may still hold the namespace. It stops now, with no
  verification for that redirection and no attempt at the
  next one, and the problem says the helper may still be
  running; supervision already tainted its scope for exactly
  this case, and an ordinary `umount` failure still collects
  every remaining problem. The guide, issue and the 0.21.4
  entry below now claim the caller bound the code gives
  rather than a helper that's always gone, and they name the
  image backend's `sudo` probe and FUSE mount as bounded
  commands outside this reap and outside the Eden removal
  path. Every removal budget also starts with an unread
  journal instead of empty sets, so only a journal the finish
  actually read earns a refusal saying no checkout is
  journaled. The issue's design and acceptance lines follow
  its own notes at last: locked proof calls have the tighter
  pool, while plain inline and recovery reads leave the lock
  hold itself unbounded. The stack still hasn't gated, landed
  or touched a real daemon.

## [0.21.4] - 2026-12-19

### Fixed

- A cold review of the finished Eden stack found three places
  where the bound didn't do what the guide said, and this
  closes them (#3187 wrkslots-eden-remove-aggregate-timeout;
  Python edition, since the Rust edition refuses Eden
  removal). The peer unmounts and the redirection unbind ran
  through `subprocess.run(timeout=...)`, which kills the
  `sudo` or `systemd-run` wrapper and then waits without a
  bound for pipes its helper may still hold, so bounded
  commands through either image module's `_run` now take the
  process-group reap the Eden runners already used, from the
  one implementation both sides share. That bounds the caller
  on every route and reaps the group where the helper is in
  it and the caller can signal it; a transient service under
  the user manager and a root command that outlives `sudo`
  aren't that shape, and the image backend's `sudo` probe and
  FUSE mount keep their own bounded runner outside the Eden
  removal path. Scratch executables whose helper ignores
  SIGTERM prove the reachable group, since the patched-runner
  stubs were what hid the reap. The destructive reserve also
  follows the sequence into the mutation locks. It used to be clipped by
  the locked pool, so an inline or recovery proof with 0.1
  seconds left started `eden remove` with 0.1 seconds; the
  240 seconds are a locked proof pool now, a sequence refuses
  before its journal write when the reserve can't give its
  first call its whole cap, and external locked calls can
  reach the proof and destructive pools together. Finally, a
  budget refusal names what already happened -- the peer
  copies it unmounted and the checkouts the journal names
  removing or removed -- instead of claiming nothing
  destructive followed after a peer unmount or beside a
  removed sibling, and its remedy follows those facts. What
  the pools still don't bound is stated rather than smoothed
  over: an inline or recovery proof hashes working-copy files
  through the FUSE mount and re-hashes its archive in this
  process, so a hung daemon can hang a plain read under the
  locks there. Ordinary removals defer that proof, and
  bounding the remainder needs those reads in a killable
  child, which is its own follow-up. The stack still hasn't
  gated, landed or touched a real daemon.

## [0.21.3] - 2026-12-19

### Changed

- The guide and the `remove` help now describe the Eden
  bounds and deferral the earlier slices shipped (#3187
  wrkslots-eden-remove-aggregate-timeout, slice 5; Python
  edition, since the Rust edition refuses Eden removal).
  The retirement section walks the real ordering -- the
  locked registry judgement with its journal and deletion
  flock, the unlocked fresh proof, then completion -- and
  it's honest about what still runs under the locks and
  which routes stay inline, recovery included. It states
  the three pools and every per-call cap, says what a
  refusal in each journal state wants from the operator,
  and corrects the caller timeout, which needs well above
  twenty minutes per slot for the Eden calls alone rather
  than treating that figure as safety. Every literal pool
  and per-call cap is pinned to its constant in
  `scripts/check_documented_defaults.py`, the first
  wrkslots pins that checker carries, so changing a
  constant without the prose goes red by name. The derived
  twenty minutes isn't itself pinned; it sits in the same
  paragraph as the pinned pools, so changing a pool makes
  the guard name that paragraph and the arithmetic gets
  re-read then. The retirement section also names the
  stricter older-archive rule slice 1 shipped, since an
  operator whose gone checkout refuses on an archive
  without a filenode for every changed tracked path
  shouldn't have to find that in a changelog, and the help
  stops saying trailer-only open drafts get no bundle and
  names the parent archive. Nothing here
  changes behaviour beyond that help text, and the stack
  still hasn't gated, landed or touched a real daemon.

## [0.21.2] - 2026-12-19

### Changed

- Eden enumeration reads parent sizes and kinds 200 paths at a
  time, while content stays a streamed call a path (#3187
  wrkslots-eden-remove-aggregate-timeout, slice 4b; Python
  edition, since the Rust edition refuses Eden removal). A batched
  `sl files` exit code can't carry the refusals, because a
  missing path among good ones returns 0 and a directory expands
  to its children, so the returned path set has to equal the
  requested one exactly before any content is read. Records map
  by path, since Sapling answers sorted, and parents keep entry
  order. Concatenated `cat` has no framing, so splitting it by
  size would risk assigning hashes to the wrong paths invisibly;
  `cat -o` works, but it needs a scratch directory with a
  lifecycle, lands parent bytes on disk during enumeration, and
  turns the streaming size bound into a check after the fact, so
  it isn't in this stack. The honest consequence is that a slot
  with a thousand changed tracked files may still refuse. Its
  parent calls alone measure about 680 seconds of Sapling startup
  on a warm scratch repo, against a 900-second pool that also pays
  for statuses, censuses, a thousand-file diff, bundles and
  verification, and a hot or lazy host spends more on every call.
  Recovery is worse, because it enumerates twice under the locks
  and those parent calls don't fit the 240-second locked pool even
  at startup cost alone. That refusal is the aggregate bound
  working as designed, not a hang, and the numbers here are local
  warm measurements rather than a claim about a real checkout.

## [0.21.1] - 2026-12-19

### Changed

- Eden draft classification asks Sapling about 200 nodes at a time
  instead of spending a process on each one (#3187
  wrkslots-eden-remove-aggregate-timeout, slice 4a; Python
  edition, since the Rust edition refuses Eden removal). The
  `revset()` template function evaluates the literal per-node
  `successors(present(node))` inside one process, so the grouping
  and the ledger's order survive exactly, duplicates of a hidden
  node included. Hidden subjects, descriptions and authors travel
  as JSON, which a forged description can't break out of, and the
  public phase still goes through `public()` for the nodes the
  differential revision didn't land. The failure asymmetry stays
  too: a failed hidden-subject query refuses rather than dropping
  a draft, while the query that only improves a name in a refusal
  may still fail quietly. A hundred visible drafts fall from about 300
  calls to four in each enumeration, and a deferred clean or
  salvaged agent removal enumerates twice, so the saving lands
  twice. The thousand-commit public read deliberately stays
  whole, because narrowing it wouldn't stop Sapling reading those
  commit texts and anchoring it to trailer lines would change the
  result, since a prose mention counts today exactly like a
  trailer. The new wart to know about is that 200 nodes now share
  one 120-second per-call cap instead of owning one each, though
  the aggregate pool already made the old arrangement illusory.

## [0.21.0] - 2026-12-19

### Changed

- An Eden removal's slow proof runs outside the mutation locks
  (#3187 wrkslots-eden-remove-aggregate-timeout, slice 3b; Python
  edition, since the Rust edition refuses Eden removal). Where the
  pre-lock plan covers every checkout and its salvage proofs
  reconcile exactly with the finish's, the locked phase runs no
  Sapling or Eden call, writes the journal, and takes the deletion
  flock before it releases anything. It isn't registry work alone,
  though: the caller's use check still runs unbounded `lsof +D`
  on the non-batch routes, and other repositories' Git worktree
  calls and a 15-second liveness call stay beside it. The
  unlocked finish then re-probes the mount, enumerates in full
  immediately before `eden remove`
  with a salvaged archive read back in full, runs the handoff
  tail a clean agent still owes -- the plain clean check, scoped
  draft accounting with its `last_error` and unjudged refusals,
  discarded unaccounted, head pinning, then a use check that reads
  `/proc` under a bound and never walks the mount -- and makes
  validate's clean check at last, pinned to the journaled head. Redirect and
  `du` probes, the peer unmount, the `removing` journal and
  storage teardown follow in that order, and completion re-takes
  the locks to compare only this slot's record. A clean or
  salvaged agent removal now enumerates twice, neither time under
  the locks. Plain, batch-of-one, retire-pending, agent batch,
  plain validate, validate-complete and grouped validate items
  all defer on that shape. An agent group member runs its tail
  immediately instead of joining a scan that would walk its mount,
  keeping `x.group` in its journal, and private cleanup censuses
  the canonical slot, which also fixes a grouped validate batch
  that deleted an Eden slot and reported it retained. The census
  deadline pauses across Eden's own work, so a slow deletion
  doesn't refuse the next item's census, and a census that really
  does spend the allowance rolls its item back rather than
  stranding it behind its journal and the seal. A refusal
  nothing destructive followed clears the prepared journal under
  re-taken locks, as the inline finish always did, so a rerun works
  and a batch driver doesn't stop; anything after `eden remove`
  keeps the journal and names `wrkslots recover`. A fresh
  not-mounted agent refuses by name before any journal, so a
  checkout remounted and dirtied after the plan can't be deleted
  on a reading that never enumerated it; a multi-checkout agent
  with one salvaged sibling, which the parent accepted on the
  probe alone, now refuses there too. Recovery stays inline and
  bounded by the locked pool, as do a validation proof manifest, a
  fallback salvage proof the plan doesn't hold, a dirty validate
  checkout, and every route without a complete plan. Unit-proof is
  untouched. `_lock_scope_fingerprint` also stops running Git on an
  Eden mount, where it ran lock-free and again under the locks.

## [0.20.1] - 2026-12-19

### Changed

- A clean Eden agent removal stops enumerating the same checkout
  once, though not yet twice (#3187
  wrkslots-eden-remove-aggregate-timeout, slice 3a; Python
  edition, since the Rust edition refuses Eden removal). The
  pre-lock pass threw its clean manifest away, because a clean
  checkout makes no salvage proof, so salvage, reclaim and the
  finish each started again and a clean removal paid four
  enumerations. That pass returns one in-memory plan now, bound
  by digest to the exact record it read and carrying each
  checkout's mount reading, manifest, salvage proof where one
  exists, and head. Salvage reads the plan where the digest
  matches, which takes a clean removal to three enumerations,
  while reclaim and the finish still re-prove by enumeration
  under the locks. Deferring those two is the next slice, so the
  slow proof still runs under the locks and this branch still
  shouldn't land on its own. A plan for another record, a
  checkout it doesn't name, and a needed manifest without a proof
  keep the old path exactly, including the refusal under the
  locks when salvage is needed there; proofs ride in the plan, so
  a changed record can't keep one by checkout name either.
  Durable evidence the plan feeds says the enumeration ran before
  the locks, and a checkout dirtied after that pass now refuses
  at the locked reclaim re-proof, before any journal, rather than
  in salvage itself. That refused attempt no longer owns the
  archive's story, either: where finish never recorded a handoff,
  a rerun that finds something different refreshes the handoff
  reclaim synthesized earlier, proven by the
  `reclaim-evidence-recorded` event rather than by its shape, so
  the archive names the salvage archive and digest this attempt
  made and makes no clean claim it didn't earn. An owner-recorded
  handoff is never touched, and an unchanged rerun writes nothing.
  The helper is shared, so a Git attempt in the Python edition
  refreshes the same way. Nothing about the plan reaches the
  journal,
  recovery re-derives what it needs as before, and validate
  deliberately gets no plan yet, because nothing would consume
  one in this slice and probing early would only move its dirty
  and down-daemon refusals.

## [0.20.0] - 2026-12-18

### Changed

- One slot's Eden removal has an aggregate budget, and the daemon
  calls are bounded at last (#3187
  wrkslots-eden-remove-aggregate-timeout, second slice; Python
  edition, since the Rust edition refuses Eden removal). Per-call
  caps alone couldn't bound a removal, since slow-but-successful
  Sapling calls add up, while `eden list`, `redirect list`, `du`,
  `remove`, `stop` and the daemon unit had no cap at all. Every
  Sapling, Eden, `systemctl`, peer-unmount and host-table call now
  draws on shared pools -- 900 s before the destructive step, a
  300 s reserve untouched until the `removing` journal write, and
  240 s for calls made while the mutation locks are held -- with
  each call clipped to the smallest of its own cap and what its
  pools have left. A spent budget refuses by name with the call,
  the phase, the pool and the time already spent, before the
  journal wherever it can, and a hang inside the removal sequence
  keeps the journal for `recover`. Recovery has one budget per
  journal, and a legacy seal's re-proof draws on its paired
  journal's, so no locked route reaches Eden unbounded. A host
  handoff's retry shares the first attempt's deadline instead of
  spending a clipped allowance twice. Termination covers the
  process group even when only a descendant ignores SIGTERM, and
  the grace counts against the pools. Draft classification no
  longer builds its own runner, which is why no bound could have
  seen it before, and `sl cat` streams under the size Sapling
  already reported. That bounds the cat rather than the file,
  since enumeration still keeps the whole working-copy patch in
  the manifest. The numbers come from the
  existing per-call caps and the shape of the sequence rather than
  from timing a real removal, because the interim rule forbids
  that experiment; the slow proof still runs under the locks until
  the next slice, so that rule stands.

## [0.19.0] - 2026-12-18

### Changed

- Eden salvage no longer enumerates the whole revision (#3187
  wrkslots-eden-remove-aggregate-timeout, first slice; Python
  edition, since the Rust edition refuses Eden removal). A changed
  tracked file used to cost an unscoped `sl manifest --debug` over
  every file at the working-copy revision, which a site hook could
  refuse outright; removal now reads each surviving modified,
  removed or missing path on its own, after cache and provisioned
  exclusions, and archives the parent bytes under `parent/` beside
  the working-copy files. That finally preserves a missing file,
  which `sl diff` doesn't encode and which used to survive only as
  a filenode. Removed and missing binaries round-trip, as do the
  executable bit, symlinks and awkward paths; a modified binary
  still refuses its working-copy patch proof, since Sapling's patch
  only names it. An unreadable parent refuses for a modified path as
  it does for a removed one, and read-back re-hashes every parent
  against records the caller holds outside the receipt wherever it
  has them. The receipt stays schema 1 with the parent records
  outside the manifest digest, so an older reader still reads a new
  archive and recovery still finishes an older filenode archive,
  which now has to carry a filenode for every changed tracked path
  to count as one. A same-digest archive whose parent records are
  wrong reads as no proof, so recovery salvages the mounted
  checkout again rather than refusing on it forever. The aggregate
  bound and the daemon timeouts aren't in this slice: the interim rule against removing real
  Eden slots where Sapling or the daemon can be slow still stands.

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
