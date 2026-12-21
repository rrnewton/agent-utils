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
| `farm_reaper.py` | Harvest-first reaping for finished whole-tree farm folders, armed by the runner on exit or run as a sweep. It keeps every receipt and deletes only the tree and its tarball. |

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

The runner ships `farm_reaper.py` into its folder root, beside
`harvest.py`, and arms one detached reaper as it exits:

```bash
trap '[ -e "$B/DONE" ] && python3 "$B/farm_reaper.py" \
    --detach "$(basename "$B")" || true' EXIT
```

Inline cleanup can't work, since the runner's own unit and working
directory still name the folder, and immediate cleanup shouldn't: reruns
and controls reuse the same tree shortly after `DONE`, so deleting at
terminal would break a real workflow. The detached reaper waits out a
grace hour measured from the newest receipt, and a rerun's fresh
markers earn another hour. `KEEP-TREE` in the folder, or
`FARM_KEEP_TREE=1` on the runner, keeps a tree whole.

Before anything goes, the folder's own harvest runs again — an existing
tarball may describe an earlier run, so the script has to rewrite it, and
a harvest older than the receipts with no script to refresh it keeps the
folder. The reaper then saves `reap-head.bundle` for every ref and the
reflog, a bundle per initialized submodule under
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

Two blind spots stay, and they're worth knowing rather than papering
over. Ignored files go with the tree, because ignored means disposable:
that's mostly the point for build output, but anything only an ignored
file holds goes too. A process holding an open file in the tree from
another directory also stays invisible, since the process check reads
command lines and working directories rather than scanning every
descriptor on the host. The grace hour and `KEEP-TREE` are the answer for
a tree somebody is still sitting in.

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
own proof. Per-run stage and runner scripts for whole-tree validate
folders are still generated per run, too. Adopting the exit trap above
in those generators is what turns this reaper from a sweep someone runs
into the default, and it's the next concrete step.
