# The disposable farm recipe

This directory is the checked-in home for devserver job routing, and it
exists because that routing had none. The recipe lived in scratch, its
image lived in a Podman store on one box, and its folders piled up
wherever a lane left them, so a working route depended on files nobody
had reviewed and cleanup depended on somebody remembering.

The boundary it keeps is simple. `rs/farmd/` is the product, and it moves
at product speed: the CLI, pool and collector, manifest and matching,
profiles as a contract, versioning and releases. This recipe is
deployment, and it doesn't chase that movement. It pins the farmd it
runs in `pins.json` rather than tracking the crate, because every
landing that moves the crate otherwise reprices the route's evidence,
and a route that keeps working precisely because it's pinned shouldn't
become the next victim of a replay chain. When routing needs a product
fix, the fix goes upstream as one small change and the recipe waits for
a release, instead of carrying a local fork. Upgrading a pin is a
decision with its own evidence, and operations allows no mixed-version
claim anyway.

## What's here

| File | What it does |
| --- | --- |
| `pins.json` | The farmd version, commit and wire, the image by exact digest, the toolchain and vendor manifest, plus the leg and worker shapes. Verified against the live route on 2026-12-21. |
| `run_leg.py` | The disposable driver. It mints throwaway identities, serves the pinned farmd on loopback with one ungoverned worker, submits one exact committed bundle, collects the declared outputs, and stops the farm. It refuses a binary that doesn't match the pin before it creates anything. |
| `farm_reaper.py` | Harvest-first reaping for finished whole-tree farm folders, armed by the wrapper's exit trap or run as a sweep. It keeps every receipt and deletes only the tree and its tarball. |
| `stage_template.py` | The generator template. It stamps a farm folder whole (identity, reaper, harvest, runner and controls wrappers around the lane's body scripts), with the proven trap line in both wrappers. |

Two folder shapes share this home, and they aren't the same thing. A leg
folder from `run_leg.py` holds the collected outputs beside the submit
and wait records, with the farm state disposed of once collection
succeeded and kept only when it didn't. A
`farm-<label>-<sha8>` folder from a whole-tree validate run holds a
checkout, its tarball and its receipts, and that's the shape that grows
to several gigabytes and the shape the reaper thins. The standing
worker's own retention is a third thing entirely, inside farmd, and
neither script touches it.

The contract a leg honours is the portable part, and a new target has to
honour it or say plainly which part it drops: operator-seeded argv rather
than bundle argv, one exact committed bundle whose hash, `HEAD` and tree
the worker re-proves, declared outputs, network none by default, and a
receipt that names what actually ran. Leases, tenants and egress belong
to a target adapter rather than to a profile.

## Reaping, and why it isn't inline

Inline cleanup can't work, since the runner's own unit and working
directory still name the folder, and immediate cleanup shouldn't: reruns
and controls reuse the same tree shortly after `DONE`, so deleting at
terminal would break a real workflow. The exit trap itself was never
the problem, and a nine-case dummy proof showed it working end to
end; a trap line inside a copied stage script is exactly what one
lane's "reap nobody" edited away for every lane after it, though.

So generators don't write runners any more; they stamp one:

```bash
python3 scripts/disposable-farm/stage_template.py stamp \
    --folder STAGE --run-folder ~/agent_scratch/farm-x-12345678 \
    --commit <full sha> --body body.sh [--controls expected]
```

The lane's body supplies only the work, with `B`, `A` and `S` exported
by the wrapper, and the template refuses a body that reassigns `B` or
carries its own exit trap or `farm_reaper.py --detach`. A git
`--detach` is work rather than a second owner of the terminal path, so
the base controls a body makes with `git worktree add --detach` stamp
and run as they are. Both wrappers carry the proven line
verbatim, immediately after `B=`, `--root "$(dirname "$B")"` and no
grace override included, and the wrapper refuses to start the body
when the reaper, the harvest or the identity isn't there, since a
missing reaper would fail silently into the trap's `|| true`. It also
owns `DONE`, recording the body's real exit code with the signal
included, so a failure stays terminal.

The detached reaper waits out a grace hour measured from the newest receipt,
and a rerun's fresh markers earn another hour. `--controls expected` stamps
`KEEP-TREE` with `CONTROLS-EXPECTED`, which the controls wrapper removes
when it finishes, so controls may arrive long after the grace hour; their
own trap then arms the reaper again, and the harvest carries their receipts.
That rearm doesn't get to fail quietly. Controls refuse a folder without
`DONE`, since it hasn't finished. The wrapper remembers a hash of what
`DONE` held, because comparing the file against its backup trusted both: a
link to the backup read as unchanged and then dangled, while a rewritten
backup got its code restated as the run's. It restores only from a backup
that still hashes the same, and it rechecks the shipped files before it
exits. Stamping controls into an older folder refreshes the shipped reaper
and template as well, so a new wrapper never promises a terminal path the
folder's old code can't keep. The first waiter may also still be loaded
when controls finish, and it may not be polling at all: fast controls can run to completion
inside its harvest and remove their own keep there, which an active unit
says nothing about. So `--detach` retries while a collected unit clears
and then believes a collision only when the unit's argv is the waiter it
launches itself, `--waiter-loop` included, for this root and this folder. A
waiter armed before the loop existed carries an otherwise identical command,
and refreshing the folder's reaper on disk doesn't change the code that
process already loaded. The loop carries the rest, because the reap
snapshots the receipts before it does any slow work and judges grace again
at that moment. A folder that changed under the reap sends the waiter back
to waiting on a fresh bound, while one that waiting can't fix gets
`REAPER-FAILED` naming the reason, as does one that moves under every
attempt. The waiter it arms only ends its wait early for the markers themselves,
never for their names in blocker text: a process blocker quotes a
command line, and the shell that launches controls guards on
`KEEP-TREE` before it sleeps, so fast controls used to leave their
reaper facing a live process that read exactly like a keep. A bound
that runs out, a mount that's still tearing down, and a host list that
fails once are all polled through or written down the same way. A bare
`KEEP-TREE`, or `FARM_KEEP_TREE=1` on either wrapper, is an operator's and
no wrapper removes it. A tree that doesn't hold the stamped commit gets
`UNIDENTIFIED` and `KEEP-TREE` before the wrapper exits, so the trap turns
away from it. A crash before `DONE` runs no trap, and nobody should pretend
otherwise: the runner writes `STARTED` before the body, so
`stage_template.py classify` writes `CRASHED` once nothing live names a
folder that did start, while a merely staged folder stays staged, and the
sweep remains the backstop. A rerun clears the last run's `DONE` at start
for a related reason, since an in-flight reaper shouldn't judge it by stale
markers.

Before anything goes, the folder's own harvest runs again — an existing
tarball may describe an earlier run, so the script has to rewrite it, and
a harvest older than the receipts with no script to refresh it keeps the
folder. A harvest may rebuild `harvest/` whole before it tars it, as every
real one does, so the reaper leaves that output out of the snapshot it takes
beforehand and puts it back for the preservation check. Anything else a
harvest writes still reads as somebody else having the folder. The reaper
then saves `reap-head.bundle` for every ref and the reflog, a bundle per initialized submodule under
`reap-submodule-bundles/`, and any dirty tracked diff, and it hashes
every kept file into `PRESERVED.sha256`. Farm folders often hold tips
nobody pushed, so the bundle is what makes the receipt reproducible; a
shallow or partial checkout, whose bundle wouldn't clone, stays whole.
`RETENTION.txt` records the scope, the commit, and why it was safe before
the deletion, and a completion line follows it, so a crash in between
still leaves the record.

The refusals fail closed, because a deletion tool doesn't get the benefit
of the doubt. The reaper keeps a folder without `DONE`, one that a
running unit or process still names, one touched by a live mount or
sitting inside an Eden checkout, and one whose tree holds work a bundle
and a diff can't carry, such as untracked files or a submodule that's
dirty, moved, or holding files without a checkout. Every command those
checks rest on has to succeed, since a failed `git status` isn't a clean
tree and a down user bus isn't a quiet host. `DONE`, the tarball, each
checkout's head, status, and diff, and the receipts all have to read
unchanged after the harvest and again before the deletion, which is what
catches a rerun that started and finished while the harvest ran. The
root resolves once, and mount blockers return before anything stats the
folder, so a hung FUSE mount is refused unread instead of hanging the
reaper. A sweep refuses a root it can't judge at all before listing it.

A few blind spots stay, and they're worth knowing rather than papering
over. Ignored files go with the tree, because ignored means disposable:
that's mostly the point for build output, but anything only an ignored
file holds goes too. A process holding an open file in the tree from
another directory also stays invisible, since the process check reads
command lines and working directories rather than scanning every
descriptor on the host. Controls that arrive between the last recheck and
the deletion itself are the third one, because closing that window would
take a lock the controls also hold when they stamp `KEEP-TREE`. The grace
hour and `KEEP-TREE` are the answer for a tree somebody is still sitting in.

```bash
python3 scripts/disposable-farm/farm_reaper.py                    # dry run, whole root
python3 scripts/disposable-farm/farm_reaper.py --apply            # sweep
python3 scripts/disposable-farm/farm_reaper.py --apply --only farm-x-12345678
```

A named folder that gets kept exits 2, because the caller asked about
that folder. A sweep exits 0 and reports what it kept, since live runs
in a sweep are routine.

## What isn't here yet

The image build and the runners baked into it still live with the
operator's store, and this directory doesn't pretend otherwise. The
image is pinned here by digest and the vendor tree by manifest hash, so
what a leg ran is fully named, but rebuilding that image from this
checkout alone isn't possible yet; the build context carries a toolchain
copy and a vendored crate tree, and it deserves its own change with its
own proof. The bespoke work in a whole-tree run also still lives in a
per-run body script, since validate plans and focused controls differ
every time; what the template took over is the terminal path around
that work, which is the part copy-forward generators kept losing. A
body that still assigns `B=` or writes its own trap gets refused at
stamp time with the reason, so migrating a generator is deleting those
lines rather than remembering new ones. Folders stamped before the
template, and folders that crashed before `DONE`, still belong to
`classify` and the sweep.
