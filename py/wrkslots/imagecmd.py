"""The ``wrkslots image`` and ``wrkslots run`` commands.

Kept apart from ``cli.py`` so the representation and sandbox surface stays
readable; handlers import ``cli`` lazily to reuse its locks, state readers,
refusals, and process-use checks.
"""

from __future__ import annotations

import argparse
import contextlib
import dataclasses
import datetime
import json
import os
import re
import secrets
import shutil
import sys
import uuid
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, TypeVar

from wrkslots import pooladmission, privexec, reservations, sandbox, slotimage, worktreesimage

if TYPE_CHECKING:
    from wrkslots import cli

GIB = 1024**3

_ParserT = TypeVar("_ParserT", bound=argparse.ArgumentParser)


def register(subparsers: argparse._SubParsersAction[_ParserT], formatter: type[argparse.HelpFormatter]) -> None:
    """Add the image, run, limits, and shell-command subcommands to the parser."""

    image = subparsers.add_parser(
        "image",
        help="inspect and manage disk-image slot storage",
        description=(
            "Manage the image representation. An image-backed slot's directory is the mount "
            "point of one sparse ext4 image under <control>/slot-images/<type>/<slot>/, with a "
            "second small image holding the sandbox's private HOME and /tmp. Representation is "
            "a storage choice only: ownership, heartbeats, salvage, and reclaim are unchanged. "
            "Every wrkslots command remounts image-backed slots that are not mounted (after a "
            "reboot, for example) before doing anything else, except the read-only "
            "`image status`, which only reports the observed mount state."
        ),
        formatter_class=formatter,
    )
    actions = image.add_subparsers(dest="image_command", metavar="ACTION")

    status = actions.add_parser(
        "status",
        help="show each slot image, its mount, and how much host space it costs",
        description=(
            "List image-backed slots with apparent ceiling, host-allocated bytes, used bytes "
            "and inodes inside the image, and mount state. Also prints the representation "
            "new slots will get, and, when a worktrees_image section applies on this host, "
            "the project image's mount state and mount point."
        ),
        formatter_class=formatter,
    )
    status.add_argument(
        "--format",
        choices=("human", "json"),
        default="human",
        help="human prints one block per slot; json prints {new_slot_representation, images} (default: human)",
    )
    status.set_defaults(handler=_cmd_image_status)

    mount = actions.add_parser(
        "mount",
        help="mount every image-backed slot that is not mounted",
        description=(
            "Mount all image-backed slots at their recorded locations (idempotent). A slot "
            "that cannot be mounted does not stop the others: every slot that can be is "
            "mounted, then each failure is listed and the command exits 3. An image that a "
            "copy of an earlier mount in another mount namespace still holds is mounted "
            "through that same loop device, never a second one; an image already attached "
            "twice is refused. A mount point that holds exactly one file, the .git pointer "
            "Git writes for this slot's own worktree registration (a repair that ran while "
            "the image was unmounted leaves it), is cleared only with --coordinator-authorized, "
            "and the removal is recorded in the event log. An image that a stale-copy discard "
            "left unmounted (phase discarding-stale-copy) is never mounted automatically, "
            "because a mount would reuse a loop device that may hold the stale file system; "
            "--coordinator-authorized mounts it again from the image file, once no loop device "
            "holds it."
        ),
        epilog="examples:\n  wrkslots image mount\n  wrkslots image mount --coordinator-authorized",
        formatter_class=formatter,
    )
    mount.add_argument(
        "--coordinator-authorized",
        action="store_true",
        help=(
            "remove a stray .git file from an unmounted slot's mount point when it is exactly "
            "Git's own pointer to that slot's registered worktree (one regular file of at "
            "most 4096 bytes reading 'gitdir: <admin>' for this checkout's administrative "
            "directory, whose gitdir names this mount point), record that in the event log, "
            "then mount the slot. Anything else in a mount point is never removed. Also mount "
            "an image that a stale-copy discard left unmounted, from the image file only and "
            "only once no loop device holds it, returning it to phase ready; check its content "
            "first, since a stale copy released after the host's own mount may have written "
            "its old metadata into it (default: off, such slots are reported and left "
            "unmounted)"
        ),
    )
    mount.set_defaults(handler=_cmd_image_mount)

    unmount = actions.add_parser(
        "unmount",
        help="unmount one slot's images while nothing uses the slot",
        description=(
            "Unmount a slot's images after proving no process uses the slot. The next "
            "wrkslots command mounts them again; use this before copying an image file. "
            "Copies of the mount in other mount namespaces are released too; if one is still "
            "in use and keeps the image's loop device bound, the command says so and exits 3, "
            "because the image file is then still open. A FUSE mount a reader still holds "
            "is detached lazily instead, and if its fuse2fs still serves that reader "
            "afterwards the command says so and exits 3 too: the next command refuses to "
            "remount the image until the reader closes. An image attached to two loop "
            "devices is refused."
        ),
        formatter_class=formatter,
    )
    _slot_arguments(unmount)
    unmount.set_defaults(handler=_cmd_image_unmount)

    detach = actions.add_parser(
        "detach-orphan",
        help="detach a loop mount whose backing image was deleted",
        description=(
            "Unmount and detach one literal loop device whose backing image file was "
            "deleted while mounted (so the normal unmount, which verifies the image by "
            "device and inode, can no longer act). Acts only when the kernel shows the "
            "device's backing file as deleted, that path is exactly --image under this "
            "registry's slot-images/<type>/<slot>/ tree, and the device is mounted "
            "exactly at --mount-point. A busy mount refuses; nothing is lazily "
            "unmounted. Prints the exact device, image path, and mount point acted on."
        ),
        epilog=(
            "example:\n"
            "  wrkslots image detach-orphan --device /dev/loop7 "
            "--image <control>/slot-images/agent/slot07/slot.img "
            "--mount-point <slot location>"
        ),
        formatter_class=formatter,
    )
    detach.add_argument("--device", required=True, help="the literal loop device, e.g. /dev/loop7")
    detach.add_argument("--image", required=True, help="the deleted image's recorded path (slot.img or state.img under slot-images/<type>/<slot>/)")
    detach.add_argument("--mount-point", required=True, help="the mount point the device is mounted at (the slot location, or the image directory's state/ for state.img)")
    detach.set_defaults(handler=_cmd_image_detach_orphan)

    trim = actions.add_parser(
        "trim",
        help="return blocks freed inside a slot image to the host now",
        description=(
            "Run fstrim on a slot's images. Kernel mounts discard freed blocks online; FUSE "
            "mounts return them only on trim or unmount."
        ),
        formatter_class=formatter,
    )
    _slot_arguments(trim)
    trim.set_defaults(handler=_cmd_image_trim)

    grow = actions.add_parser(
        "grow",
        help="raise a slot image's ceiling",
        description=(
            "Enlarge the sparse slot image and its file system. Kernel mounts grow online; "
            "FUSE mounts are briefly unmounted. Growing costs no host space until used."
        ),
        formatter_class=formatter,
    )
    _slot_arguments(grow)
    grow.add_argument("--ceiling-gib", type=int, required=True, metavar="GIB", help="new apparent size in GiB")
    grow.set_defaults(handler=_cmd_image_grow)

    set_default = actions.add_parser(
        "set-default",
        help="choose the representation for slots created from now on",
        description=(
            "Change configuration.slot_representation. Only slots created afterwards are "
            "affected; existing slots keep their representation (convert them explicitly). The "
            "configuration keeps its format (literate YAML is regenerated; JSON stays JSON) and "
            "the previous bytes are saved to .wrkslots.yml.bak."
        ),
        formatter_class=formatter,
    )
    set_default.add_argument("representation", choices=("worktree", "image"))
    set_default.set_defaults(handler=_cmd_image_set_default)

    convert = actions.add_parser(
        "convert",
        help="migrate one idle slot between plain worktrees and an image, in place",
        description=(
            "Copy a slot's content into a new image (or out of its image into plain "
            "directories), prove the copy matches file by file, swap it in at the same path, "
            "and re-verify every checkout's Git identity. Refuses while any process uses the "
            "slot. A validate slot recorded under a validate_root refuses in either "
            "direction, as does a conversion whose slot parent and image tree are on "
            "different filesystems. The slot path, branches, and registry record are unchanged."
        ),
        epilog=(
            "Converting to worktree discards the state image's private HOME directories "
            "(home_private). "
            "--keep-original leaves the pre-conversion copy under the slot's image directory "
            "(or beside it) for inspection instead of deleting it."
        ),
        formatter_class=formatter,
    )
    _slot_arguments(convert)
    convert.add_argument("--to", choices=("image", "worktree"), required=True, dest="target")
    convert.add_argument("--keep-original", action="store_true", help="keep the pre-conversion copy")
    convert.set_defaults(handler=_cmd_image_convert)

    image.set_defaults(handler=_cmd_image_help, image_parser=image)

    wt_image = subparsers.add_parser(
        "worktrees-image",
        help="manage the one btrfs image holding every slot (opt-in worktrees_image)",
        description=(
            "Manage the project worktrees image: one sparse btrfs image holding "
            "every slot, mounted beside the control files with a bind per slot "
            "(mount_at: binds, the default) or at the slots directory itself "
            "(mount_at: worktrees_dir). Configured by the worktrees_image "
            "section; absent means slots live on the host file system. The section's "
            "optional machines list scopes it to named hosts: elsewhere it behaves "
            "exactly as if absent, so it is safe to commit. Kernel mount "
            "only (sudo -n mount -o loop): btrfs has no unprivileged FUSE fallback. "
            "Slot-writing commands refuse unless the image is verifiably mounted, so "
            "slots are never written onto the host underneath the mount point."
        ),
        formatter_class=formatter,
    )
    wt_actions = wt_image.add_subparsers(dest="worktrees_image_command", metavar="ACTION")
    wt_create = wt_actions.add_parser(
        "create",
        help="create the sparse btrfs image file (does not mount it)",
        description=(
            "Create the configured image file. With --path and --size-bytes "
            "together, create that file without reading a worktrees_image "
            "section, so the image can exist before the section is enabled "
            "(enabling first also works: run this before any slot-writing "
            "command, which refuse while the image is unmounted)."
        ),
        formatter_class=formatter,
    )
    wt_create.add_argument(
        "--path", metavar="PATH", default=None,
        help="project-relative backing file to create; needs --size-bytes (default: the configured path)",
    )
    wt_create.add_argument(
        "--size-bytes", type=int, default=None, metavar="BYTES",
        help="apparent size in bytes for --path (default: the configured size_bytes)",
    )
    wt_create.set_defaults(handler=_cmd_wt_image_create)
    wt_mount = wt_actions.add_parser("mount", help="mount the worktrees image at its configured mount point", description="Mount the configured worktrees image file at its configured mount point so slot worktrees inside it become available; the image must already have been created.")
    wt_mount.set_defaults(handler=_cmd_wt_image_mount)
    wt_unmount = wt_actions.add_parser("unmount", help="unmount the worktrees image", description="Unmount the worktrees image from its configured mount point; slot worktrees inside it become unavailable until it is mounted again.")
    wt_unmount.set_defaults(handler=_cmd_wt_image_unmount)
    wt_status = wt_actions.add_parser("status", help="show image file, mount state, and allocated bytes", description="Show the worktrees image file, whether it is mounted and where, and its allocated bytes, as human text or JSON (--format); read-only.")
    wt_status.add_argument("--format", choices=("human", "json"), default="human")
    wt_status.set_defaults(handler=_cmd_wt_image_status)
    wt_collapse = wt_actions.add_parser(
        "collapse-binds",
        help="collapse identical stacked binds left by racing config loads (dry run by default)",
        description=(
            "Report recorded slot targets carrying more than one bind "
            "layer (binds stacked by concurrent config loads before the "
            "locked re-check). The default is a dry run: each doubled "
            "target is printed with what would be done. With --apply, "
            "each slot is handled under the bind-records lock with the "
            "mount table re-read before every unmount; only identical "
            "layers (device, root, source, fstype, options, "
            "propagation) with an unambiguous mount-id order are "
            "collapsed, only the top copy is unmounted, and a busy "
            "layer is skipped and reported. Prints every action and "
            "exits 3 when anything was skipped. Never run from a lane."
        ),
        formatter_class=formatter,
    )
    wt_collapse.add_argument(
        "--apply", action="store_true",
        help="perform the collapse (default: dry run - report only)",
    )
    wt_collapse.set_defaults(handler=_cmd_wt_image_collapse_binds)
    wt_grow = wt_actions.add_parser("grow", help="grow the image online (truncate, loop refresh, resize)", description="Grow the mounted worktrees image online to --to-size-bytes: truncate the image file larger, refresh its loop device, and resize the filesystem in place without unmounting slots.")
    wt_grow.add_argument("--to-size-bytes", type=int, required=True, help="new apparent size in bytes")
    wt_grow.set_defaults(handler=_cmd_wt_image_grow)
    wt_trim = wt_actions.add_parser("trim", help="return freed guest blocks to the host (fstrim)", description="Return blocks freed inside the mounted worktrees image to the host with fstrim, so the sparse image file can shrink its host allocation.")
    wt_trim.set_defaults(handler=_cmd_wt_image_trim)
    wt_seed = wt_actions.add_parser(
        "seed-eden-backing",
        help="seed the configured in-image Eden backing repo from a host backing repo (dry run by default)",
        description=(
            "Lazily clone the remote upstream of the host Eden backing "
            "repository named by --from into the image at "
            "<image mount>/.eden-backing/<configured path> (its own "
            "subvolume, outside every slot, never removed with a slot), so "
            "Eden slots keep their metadata inside the image (#1567, "
            "#1804). With several backings configured, --name selects one. "
            "This is a coordinator operation: run it deliberately, never "
            "from a lane. The default is a dry run: it measures the "
            "source, and prints the exact clone command and report "
            "fields, writing nothing; --yes performs the lazy clone into "
            "a staging directory, sets its remotefilelog cachepath to "
            "the in-image cache, proves the clone stands alone (a "
            "standalone sl log read, no shared-store reference), and "
            "only then renames it into place. A lazy store still fetches "
            "content from that upstream on demand, exactly like the host "
            "backing; the report says so. Deleting a seeded backing is "
            "manual and out of scope: remove every Eden slot first, then "
            "delete its subvolume by hand."
        ),
        epilog=(
            "examples:\n"
            "  wrkslots worktrees-image seed-eden-backing --from ~/local/.eden-backing-repos/source-repo\n"
            "  wrkslots worktrees-image seed-eden-backing --from ~/local/.eden-backing-repos/source-repo --yes\n"
            "  wrkslots worktrees-image seed-eden-backing --from ~/local/.eden-backing-repos/source-repo --format json"
        ),
        formatter_class=formatter,
    )
    wt_seed.add_argument(
        "--from", dest="source", required=True, metavar="PATH",
        help="host Eden backing repository to clone from (absolute path)",
    )
    wt_seed.add_argument(
        "--name", dest="name", default=None, metavar="NAME",
        help="configured eden_backing_repo name to seed (required when several are configured)",
    )
    wt_seed.add_argument(
        "--yes", action="store_true",
        help="perform the seed (default: dry run - measure and report only)",
    )
    wt_seed.add_argument(
        "--clean-staging", action="store_true",
        help="with --yes: remove leftover .seeding-<name>-* staging dirs first",
    )
    wt_seed.add_argument("--format", choices=("human", "json"), default="human")
    wt_seed.set_defaults(handler=_cmd_wt_seed_eden_backing)
    wt_migrate_layout = wt_actions.add_parser(
        "migrate-layout",
        help="switch the image between per-slot binds and mounting at the slots directory",
        description=(
            "Switch the worktrees image layout. --to direct unbinds every slot, "
            "reclaims any host original left beneath a bind (the verified image "
            "copy is kept), unmounts beside the control files and mounts the image "
            "at the slots directory itself, so slot subvolumes become its top-level "
            "entries. Validation slots stay at worktrees/validate in both layouts "
            "(in direct, the image's validate directory is bind-mounted there). "
            "--to binds does the reverse. Refuses before switching if any active "
            "record would fail the target layout's path checks, while any slot is "
            "in use (the removal census, a live or unverifiable owner, or a hold), "
            "while an active validation slot exists (finish or remove it first; "
            "archived validation rows never block), or while any entry in the "
            "slots directory is not a recorded slot. The worktrees_image "
            "mount_at key is rewritten only after the new mount verifiably holds "
            "every slot; on refusal the previous layout is re-established."
        ),
        epilog=(
            "examples:\n"
            "  wrkslots worktrees-image migrate-layout --to direct\n"
            "  wrkslots worktrees-image migrate-layout --to binds"
        ),
        formatter_class=formatter,
    )
    wt_migrate_layout.add_argument(
        "--to",
        choices=("direct", "binds"),
        required=True,
        dest="target",
        help="direct: mount at the slots directory, no binds; binds: mount beside "
        "the control files with one bind per slot",
    )
    wt_migrate_layout.set_defaults(handler=_cmd_wt_migrate_layout)
    wt_image.set_defaults(handler=_cmd_wt_image_help, wt_image_parser=wt_image)

    res_image = subparsers.add_parser(
        "reservation-image",
        help="manage the fully allocated reservation image (opt-in reservation_image)",
        description=(
            "Manage the project reservation image (#2814): one btrfs image whose device "
            "size is the project budget, fully allocated on the host before formatting, "
            "simple quotas, nodiscard with discard disabled at the loop queue. Configured "
            "by the reservation_image section; absent means no reservation slots. Python "
            "is the only writer; the Rust edition refuses this command by name. No lane "
            "can be created in it yet: create and status are the substrate."
        ),
        formatter_class=formatter,
    )
    res_actions = res_image.add_subparsers(dest="reservation_image_command", metavar="ACTION")
    res_create = res_actions.add_parser(
        "create",
        help="allocate, format and mount the configured reservation image",
        description=(
            "Create the configured reservation image: a zero-byte owner-only file, "
            "chattr +C with NOCOW read back, fallocate over the whole size_bytes, extent "
            "attestation (FIEMAP coverage and flags plus NOCOW), mkfs.btrfs -K, attestation "
            "again, then explicit loop attach with the discard queue disabled, nodiscard "
            "mount and simple quotas. Refuses anything already at the path, and refuses "
            "when allocating size_bytes would leave the host below its configured "
            "provisioning floor. This spends real host disk at once; run it deliberately, "
            "never from a lane."
        ),
        epilog="examples:\n  wrkslots reservation-image create",
        formatter_class=formatter,
    )
    res_create.set_defaults(handler=_cmd_reservation_image_create)
    res_status = res_actions.add_parser(
        "status",
        help="show extents, sidecars, qgroups and admission arithmetic (read-only)",
        description=(
            "Report the reservation image without root and without mounting or locking "
            "anything: extent attestation, reservation sidecars, sysfs qgroups and block "
            "groups, top-level subvolumes, and the admission sum with every pause named. "
            "Kernel loop identity is a privileged read, so status reports "
            "identity_verified false; admissions and launches re-prove it."
        ),
        epilog="examples:\n  wrkslots reservation-image status\n  wrkslots reservation-image status --format json",
        formatter_class=formatter,
    )
    res_status.add_argument("--format", choices=("human", "json"), default="human", help="human prints the summary and problems; json prints the whole report (default: human)")
    res_status.set_defaults(handler=_cmd_reservation_image_status)
    res_image.set_defaults(handler=_cmd_reservation_image_help, reservation_image_parser=res_image)

    pools = subparsers.add_parser(
        "disk-pools",
        help="inspect and move this host's disk-pool reservations (no project)",
        description=(
            "Work with the host's disk pools (#3485): one budget and one ledger per "
            "pool, read from the pool file at ~/.local/etc/host-limits/disk-pools.toml "
            "unless $DISK_POOLS_CONFIG or --pool-config names another. An absent file "
            "means admission isn't enabled. These commands take no project, because "
            "the ledger lives with the pool rather than with whichever registry asked "
            "first, and reserve, commit, release and grandfather are the one verb "
            "another registry clients through instead of reading a ledger itself. "
            "A backed pool's sales need qgroup and allocation evidence this verb "
            "can't gather, so they refuse by name rather than pretending; cleanup "
            "admits nothing and stays ungated at zero free. Create charges the bound "
            "a slot actually gets where one exists, and the pool default where a "
            "plain slot has none, so the ledger can't bound a plain writer."
        ),
        epilog="examples:\n  wrkslots disk-pools status\n  wrkslots disk-pools reconcile --apply",
        formatter_class=formatter,
    )
    pool_actions = pools.add_subparsers(dest="disk_pools_command", metavar="ACTION")
    pool_status = pool_actions.add_parser(
        "status",
        help="show each pool's class, arithmetic, holders and gaps (read-only)",
        description=(
            "Report every pool in the file, or the one --pool names, without a lock "
            "and without mounting anything: the class (ledger-only pools say so, and "
            "they're never called backed), budget, every encumbrance, largest "
            "admissible, holders with leases, pending return, grandfathered rows and "
            "drain dates, reclaimable holder-clean build output, expired leases as "
            "asks, and the pool file's digest. Missing evidence and an expired drain "
            "date degrade by name instead of reading as an empty pool. No pool file "
            "is a plain answer rather than a refusal, since admission simply isn't "
            "enabled on this host."
        ),
        epilog="examples:\n  wrkslots disk-pools status\n  wrkslots disk-pools status --pool slots --format json",
        formatter_class=formatter,
    )
    _pool_arguments(pool_status)
    pool_status.set_defaults(handler=_cmd_disk_pools_status)
    pool_reconcile = pool_actions.add_parser(
        "reconcile",
        help="judge stranded reservations from evidence (dry run by default)",
        description=(
            "Judge every reservation row and say what recovery would do with it, "
            "changing nothing unless --apply is given. Applying frees an expired "
            "reservation no journal knows where no allocation stands, holder-clean "
            "build output at any time and without an ask, a pending-delete row whose "
            "bytes came back, and a live ledger-only row whose allocation is "
            "provably absent. It never deletes unattributed bytes, expiry alone is "
            "an ask whose bytes keep counting, and running it twice changes nothing "
            "the second time. Before judging anything, reconcile scans every "
            "project root the pool names for outstanding create journals, Git and "
            "Eden and both slot types alike, and treats their operation ids as "
            "known, so it can't free a journaled create's row and let recovery "
            "resume that create uncharged. A project or journal it can't read "
            "pauses reconcile by name rather than counting as no journals. "
            "--known-operation-id adds operations from somewhere the pool file "
            "doesn't name."
        ),
        epilog="examples:\n  wrkslots disk-pools reconcile\n  wrkslots disk-pools reconcile --pool slots --apply --format json",
        formatter_class=formatter,
    )
    _pool_arguments(pool_reconcile)
    pool_reconcile.add_argument("--apply", action="store_true", help="free the rows the evidence proves stranded (default: dry run, writes nothing)")
    pool_reconcile.add_argument("--known-operation-id", action="append", default=[], metavar="ID", help="extra 32-hex operation id to treat as known, beyond the create journals reconcile scans from every project root the pool names (repeatable)")
    pool_reconcile.set_defaults(handler=_cmd_disk_pools_reconcile)
    pool_reserve = pool_actions.add_parser(
        "reserve",
        help="admit and durably reserve pool bytes before an allocation exists",
        description=(
            "Sell bytes from one pool and write the sidecar durably before any "
            "allocation may exist, so a crash from here on leaves them counted and "
            "never re-sold. Retrying the same --operation-id with the same request "
            "returns the existing row, which makes a crashed creator's retry safe to "
            "run blind; omitting it mints one and prints it. A refusal names the pool "
            "and its class, the full arithmetic, the largest admissible request, the "
            "holders and the pool file it priced the request from. "
            "--override-disk-floor bypasses a ledger-only pool's live free-space "
            "floor only and records itself in the row; it never reaches past the "
            "summed budget, and a backed pool takes no override at all."
        ),
        epilog="examples:\n  wrkslots disk-pools reserve --pool cache --name lane-a --bytes 4000000000 --kind cache \\\n    --owner-identity lane-a --registry /srv/project --purpose 'task-123 cache' \\\n    --allocation-path /srv/cache/lane-a",
        formatter_class=formatter,
    )
    _pool_arguments(pool_reserve, pool_required=True)
    _pool_sale_arguments(pool_reserve)
    pool_reserve.add_argument("--bytes", type=int, required=True, dest="nbytes", metavar="N", help="bytes to reserve; the pool file's numbers have no code defaults, so the caller states the need")
    pool_reserve.add_argument("--allocation-path", metavar="PATH", help="absolute path the allocation will stand at; commit then requires it to exist, and a release can verify it gone")
    pool_reserve.add_argument("--ceiling-bytes", type=int, metavar="N", help="this row's raise ceiling, between the request and the pool ceiling (default: the pool ceiling)")
    pool_reserve.add_argument("--lease-seconds", type=int, metavar="N", help="lease length in seconds (default: the pool's lease_seconds)")
    pool_reserve.add_argument("--incarnation-id", metavar="ID", help="32-hex incarnation id for the holder (default: minted)")
    pool_reserve.add_argument("--override-disk-floor", action="store_true", help="bypass a ledger-only pool's live free-space floor, recorded in the row; never past the summed budget")
    pool_reserve.add_argument("--reclaimable-build-output", action="store_true", help="record holder-clean build output: it shows as reclaimable, reserves no protection, and reconcile frees it at any time without an ask")
    pool_reserve.set_defaults(handler=_cmd_disk_pools_reserve)
    pool_commit = pool_actions.add_parser(
        "commit",
        help="move a reservation to live on proof that its allocation stands",
        description=(
            "Move one reservation to live where its recorded allocation path exists. "
            "Committing a row that's already live re-judges the same proof and "
            "returns it, so a recovery that can't tell how far a create got can "
            "simply commit again. A backed row needs qgroup evidence this verb can't "
            "gather and refuses by name, leaving the row reserved and counting."
        ),
        epilog="examples:\n  wrkslots disk-pools commit --pool cache --reservation lane-a",
        formatter_class=formatter,
    )
    _pool_arguments(pool_commit, pool_required=True)
    pool_commit.add_argument("--reservation", required=True, metavar="ID_OR_NAME", help="reservation id, or the name it was reserved under")
    pool_commit.set_defaults(handler=_cmd_disk_pools_commit)
    pool_release = pool_actions.add_parser(
        "release",
        help="return a reservation's bytes where the proof shows they came back",
        description=(
            "Remove one sidecar only where its bytes provably came back. "
            "allocation-gone verifies the recorded path is absent, run-finished is a "
            "gate row's own word that its run ended (a validate slot has a path, so it "
            "proves the path gone instead), and qgroup-returned needs image evidence "
            "this verb can't gather, so a backed row refuses by name and keeps "
            "counting. --mark-pending-delete records the teardown first, which is "
            "what leaves the bytes counted as pending return if this process dies "
            "before the proof. Unproven releases refuse, and nothing here deletes an "
            "allocation: removal stays with the tool that owns the bytes."
        ),
        epilog="examples:\n  wrkslots disk-pools release --pool cache --reservation lane-a --proof allocation-gone",
        formatter_class=formatter,
    )
    _pool_arguments(pool_release, pool_required=True)
    pool_release.add_argument("--reservation", required=True, metavar="ID_OR_NAME", help="reservation id, or the name it was reserved under")
    pool_release.add_argument("--proof", required=True, choices=pooladmission.RELEASE_PROOFS, help="what proves the bytes came back")
    pool_release.add_argument("--mark-pending-delete", action="store_true", help="record teardown as pending-delete before proving the return; pending bytes stay counted")
    pool_release.set_defaults(handler=_cmd_disk_pools_release)
    pool_grandfather = pool_actions.add_parser(
        "grandfather",
        help="record a legacy allocation at measured bytes plus headroom",
        description=(
            "Write one inventory row for an allocation that predates admission, at "
            "its measured bytes plus the headroom allowance the owner set, with the "
            "measurement and the pool's drain date recorded. The row lands even "
            "where the pool is already over budget, after which new admission "
            "refuses by name; grandfathered rows only shrink, and cleanup, rescue "
            "and removal never need headroom they don't have. Ledger-only pools "
            "alone take these rows, since legacy lanes drain beside a backed image "
            "rather than inside it on a promise."
        ),
        epilog="examples:\n  wrkslots disk-pools grandfather --pool slots --name lane-a --measured-bytes 9000000 \\\n    --headroom-bytes 1000000 --owner-identity lane-a --registry /srv/project \\\n    --slot lane-a --purpose 'task-123 legacy' --allocation-path /srv/slots/lane-a",
        formatter_class=formatter,
    )
    _pool_arguments(pool_grandfather, pool_required=True)
    _pool_sale_arguments(pool_grandfather, kind_default="lane")
    pool_grandfather.add_argument("--measured-bytes", type=int, required=True, metavar="N", help="measured allocated bytes of the legacy allocation")
    pool_grandfather.add_argument("--headroom-bytes", type=int, required=True, metavar="N", help="the owner's headroom allowance above the measurement")
    pool_grandfather.add_argument("--measured-at", metavar="TIMESTAMP", help="when the allocation was measured, as an ISO timestamp with a zone (default: now)")
    pool_grandfather.add_argument("--allocation-path", required=True, metavar="PATH", help="absolute path the legacy allocation stands at")
    pool_grandfather.set_defaults(handler=_cmd_disk_pools_grandfather)
    pools.set_defaults(handler=_cmd_disk_pools_help, disk_pools_parser=pools)

    migrate = subparsers.add_parser(
        "migrate",
        help="move one slot into the project worktrees image (same path)",
        description=(
            "Copy one idle slot into a btrfs subvolume inside the mounted project "
            "worktrees image, verify the copy file by file (contents, modes, link "
            "targets, and each checkout's HEAD and status), swap it in at the "
            "same path, and reclaim the verified original. The registry record "
            "and slot path do not change. Refuses for an unregistered slot, a "
            "held slot, a slot whose owner is not proven dead, or while any "
            "process uses the slot."
        ),
        formatter_class=formatter,
    )
    _slot_arguments(migrate)
    migrate.set_defaults(handler=_cmd_migrate)

    run = subparsers.add_parser(
        "run",
        help="run a command boxed to one slot (limits + confined file-system view)",
        description=(
            "Run COMMAND boxed to one slot. The calling process joins a transient systemd user "
            "scope in the slot's own slice (limits shared by everything run against the slot) "
            "and then execs, so the PID never changes; when the user manager's D-Bus API can't "
            "place it in place, run falls back to `systemd-run --scope` and the PID does change, "
            "unless --require-in-place makes that a refusal instead. With isolation userns or root, COMMAND "
            "also sees a confined file-system view (an accident boundary for cooperative agents, "
            "not containment of a hostile process; see the user guide's \"Limits of the box\"): "
            "a fresh /tmp per launch; $HOME as the slot's "
            "persistent private layer, in which every real top-level entry is bound read-only "
            "(nothing is copied), home_private_files are private copies seeded once, "
            "home_private directories are per-slot and writable, home_shared paths are the real "
            "ones and writable, and home_hidden credentials are masked; the slot, its Git "
            "directories, the project's outputs, and read_write paths writable; the wrkslots "
            "control directory (registry and other slots) always read-only, so registry commands "
            "such as heartbeat run outside the box; and, with protect_system, every other mount "
            "read-only. The box is the "
            "same for plain-worktree and image-backed slots. An Eden slot binds only the "
            "slot itself (<slot>/checkout and <slot>/.eden-state, whose socket reaches the "
            "per-slot daemon outside the box); its backing repository is deliberately not "
            "bound. Defaults come from "
            "configuration.sandbox (see `wrkslots sandbox show-config`); list options ADD to "
            "the configured lists."
        ),
        epilog=(
            "Isolation: userns (default) builds the view in an unprivileged user namespace, where "
            "setuid programs gain nothing and host processes cannot be ptraced; root builds the "
            "identical view through a short-lived `sudo -n` launcher in a plain mount namespace "
            "and drops to your uid, gid, and groups, sealed with no_new_privs, so setuid helpers "
            "(sudo, a harness launcher that enters a site sandbox) gain nothing inside the box, and "
            "your processes outside the box stay reachable through /proc; cgroup applies limits "
            "only. HOME modes: ro (default) keeps the real $HOME visible "
            "read-only; hidden covers it with an empty tmpfs and binds back only home_expose "
            "paths, read-only.\n\n"
            "Examples:\n"
            "  wrkslots run slot01 -- make test\n"
            "  wrkslots run slot01 --memory-max 32G --cpu-quota 800% -- claude\n"
            "  wrkslots run slot01 --isolation root -- claude\n"
            "  wrkslots run slot01 --home hidden --home-expose .gitconfig -- bash\n"
            "  wrkslots run slot01 --require-in-place -- /usr/local/bin/HARNESS\n"
            "  wrkslots run slot01 --print -- bash\n"
            "  wrkslots run slot01 --place-only --format json\n"
            "  wrkslots run slot01 --in-scope run-1.scope --expect-slices "
            "'{\"enclosing\": null, \"all_slots\": \"wrkslots.slice\", \"slot\": "
            "\"wrkslots-slot01.slice\"}' --isolation root --closed-set --read-write "
            "/path/to/target -- make\n\n"
            "Placing your own scope: --place-only is for a caller that creates and owns its own "
            "transient scope instead of letting run create one. Run it BEFORE creating the scope, "
            "from the caller's own cgroup: it reads the caller's slice once, applies the slot "
            "limits to the all-slots and slot slices derived from that one reading, and prints "
            "the three names. Pass the slot slice to `systemd-run --scope --slice=...`. Then, from "
            "inside that scope, --in-scope UNIT --expect-slices JSON enters the slot's box in place: "
            "it checks that this process is in UNIT directly under those slices (it never reads the "
            "slice again), then runs the ordinary root-isolation steps and execs, creating no "
            "second scope and applying no limits. --closed-set makes the view's writable set "
            "exactly what the options name; with --print it prints that complete set as JSON, "
            "and --expect-writable JSON makes the real entry refuse unless its set is exactly that. "
            "--git-config-policy isolated masks the fixed default Git configuration locations "
            "($HOME/.gitconfig and $HOME/.config/git under every path to $HOME, and /etc/gitconfig) "
            "inside the view; --print reports the complete masks as JSON, and --expect-masks JSON "
            "makes the real entry refuse unless its masks are exactly that."
        ),
        formatter_class=formatter,
    )
    run.add_argument("slot", help="registered slot name")
    run.add_argument("--slot-type", choices=("agent", "validate"), default=None, help="slot type; slot names are unique, so the record supplies it when omitted, and a type the record doesn't hold refuses (default: the record's)")
    _view_arguments(run)
    run.add_argument("--cwd", metavar="PATH", help="working directory (default: the slot directory)")
    run.add_argument(
        "--checkout-alias",
        metavar="PATH",
        default=None,
        help=(
            "Eden slots only: also bind the slot's own Eden checkout at this absolute path inside "
            "the box, writable, for tools that expect the checkout at a fixed location (for "
            "example /checkout). The path must be an existing empty directory on the host, "
            "created once by the host owner, or a path below /tmp, which the view creates in its "
            "own fresh tmpfs; a missing host directory is refused naming the mkdir that creates "
            "it. No alias is bound without this option"
        ),
    )
    run.add_argument("--print", action="store_true", dest="print_only", help="print the scope, slice limits, environment additions, and helper command or view; run nothing")
    run.add_argument(
        "--require-in-place",
        action="store_true",
        help=(
            "refuse by name when this process can't be placed in its scope in place through "
            "the systemd user manager's D-Bus API (busctl --user), instead of falling back to "
            "`systemd-run --scope`, whose monitor never execs COMMAND and so changes the "
            "process ID. The check runs at spawn, so it holds however long ago a caller proved "
            "D-Bus was up; it's for a caller that pinned the PID it spawned, such as a headless "
            "agent wrapper. WRKSLOTS_DENY_LOG goes the same way, since strace in front of "
            "COMMAND would be the process the caller pinned: the variable is dropped from "
            "COMMAND's environment however it arrived (inherited, "
            "configuration.sandbox.env or --env), with a note when it was enabled. The "
            "promise covers the scope placement "
            "and that wrapper: root isolation still execs sudo in front of COMMAND. Takes "
            "no --place-only or --in-scope"
        ),
    )
    run.add_argument(
        "--place-only",
        action="store_true",
        help=(
            "apply the slot's slice limits and print the enclosing, all-slots and slot slice "
            "names, computed from ONE reading of this process's cgroup; join no scope and run "
            "nothing. Takes no COMMAND, --print or --cwd"
        ),
    )
    run.add_argument(
        "--in-scope",
        metavar="UNIT",
        default=None,
        help=(
            "enter the box from inside the caller's own scope UNIT (such as run-1.scope) instead "
            "of creating one: needs --expect-slices and --isolation root, joins no scope, applies "
            "no limits (run --place-only did that first), and refuses unless this process is in "
            "UNIT directly under the expected slot slice"
        ),
    )
    run.add_argument(
        "--expect-slices",
        metavar="JSON",
        default=None,
        help=(
            "with --in-scope: the object --place-only --format json printed, "
            '{"enclosing": NAME or null, "all_slots": NAME, "slot": NAME}; it must name this '
            "slot's slices"
        ),
    )
    run.add_argument(
        "--expect-writable",
        metavar="JSON",
        default=None,
        help=(
            "with --in-scope: the \"writable\" object an earlier --print of the same command "
            "reported; the entry compares its own complete writable set with it, before writing "
            "any private state and again from the view it is about to build, and refuses on any "
            "difference instead of entering the box"
        ),
    )
    run.add_argument(
        "--git-config-policy",
        choices=sandbox.GIT_CONFIG_POLICIES,
        default=None,
        help=(
            "with --in-scope: inherit (default) shows the host's Git configuration as it is; "
            "isolated masks $HOME/.gitconfig and $HOME/.config/git under $HOME and every alias of "
            "it, and /etc/gitconfig (a fixed list; no path input): an existing file reads as an "
            "empty read-only /dev/null and an existing directory as an empty read-only directory "
            "for COMMAND's whole lifetime; a missing location (no mount could keep a file created "
            "there later out), a symbolic link, or any failure refuses. Each outcome is checked "
            "inside the view before COMMAND starts. It also runs "
            "the slot's Git lookup before the view with /usr/bin/git and a fixed environment. It "
            "covers the default locations only: GIT_CONFIG_* or XDG_CONFIG_HOME set in COMMAND's "
            "own environment, and the slot's repositories' own configuration, are not changed"
        ),
    )
    run.add_argument(
        "--expect-masks",
        metavar="JSON",
        default=None,
        help=(
            "with --in-scope: the \"masks\" object an earlier --print of the same command reported "
            "(the complete ordered mask list, the Git configuration policy and its paths); the entry "
            "compares its own with it, before writing any private state and again from the view it "
            "is about to build, and refuses on any difference"
        ),
    )
    run.add_argument(
        "--closed-set",
        action="store_true",
        help=(
            "with --in-scope: --home-shared, --home-private, --output and --read-write REPLACE the "
            "configured lists instead of adding to them (absent means none), and the slot, its Git "
            "directories and other extra roots are read-only. Refuses --no-protect-system. With "
            "--print, the printed JSON lists the complete writable set"
        ),
    )
    run.add_argument(
        "--format",
        choices=("human", "json"),
        default=None,
        help=(
            "with --place-only: human prints one NAME: VALUE line per slice; json prints "
            "{enclosing, all_slots, slot}, where enclosing is null when the caller is in no "
            "slice of the user manager (default: human)"
        ),
    )
    run.add_argument(
        "--deadline-monotonic-ns",
        type=int,
        default=None,
        metavar="NS",
        help=(
            "with --place-only or --in-scope: an absolute CLOCK_MONOTONIC time in nanoseconds (the value "
            "time.monotonic_ns() would return then). Every systemd-escape, systemctl and sudo "
            "probe gets only the time left, is killed at the deadline, and the command is "
            "refused; one already past is refused before it starts (default: no deadline)"
        ),
    )
    run.add_argument("command", nargs="*", help="command to run, after a literal -- (default: $SHELL)")
    run.set_defaults(handler=_cmd_run)

    coordinator = subparsers.add_parser(
        "box",
        help="run a (sub)coordinator boxed to the project: all slots and the registry writable",
        description=(
            "Run COMMAND in a coordinator box: the same file-system view and limits as `run`, "
            "but with no slot. It is for an agent that creates slots and launches its own "
            "subagents into them. What it may write besides the usual home_shared, outputs, "
            "and read_write paths is chosen by --writable: worktrees (default) is the managed "
            "worktrees directory (every slot, the registry, slot images and state, validate "
            "slots) plus the Git directories the project's slots commit into; project is the "
            "whole project root. The agentctl registry (.agentctl in the working directory) "
            "is writable too, so the coordinator can launch agents. The registry being "
            "writable is the one deliberate exception to \"the registry is read-only inside a "
            "box\". $HOME is the box's own persistent private layer (<control>/box-state/NAME), "
            "/tmp is fresh per launch, and limits apply to the box's own slice."
        ),
        epilog=(
            "Image slots created from inside the box are mounted in the host's mount namespace "
            "through the user's systemd manager, so the host, workers launched into those slots, "
            "and the box itself all see them; mounts made on the host after the box started "
            "appear inside it under the worktrees directory. Subagents launched through a "
            "terminal multiplexer start outside this box (their pane shells belong to the "
            "multiplexer's server) and box themselves into their own slot.\n\n"
            "Examples:\n"
            "  wrkslots box -- claude\n"
            "  wrkslots box --isolation root --cwd worktrees -- claude\n"
            "  wrkslots box --writable project --name planner -- codex\n"
            "  wrkslots box --print -- bash"
        ),
        formatter_class=formatter,
    )
    coordinator.add_argument(
        "--name",
        default="coordinator",
        metavar="NAME",
        help="box name: its slice, scope, and persistent private $HOME layer (default: coordinator)",
    )
    coordinator.add_argument(
        "--writable",
        choices=sandbox.COORDINATOR_SCOPES,
        default=None,
        help=(
            "worktrees: the managed worktrees directory and the slots' Git directories; project: "
            "the whole project root (default: configuration.sandbox.coordinator_writable, else "
            "worktrees)"
        ),
    )
    _view_arguments(coordinator)
    coordinator.add_argument("--cwd", metavar="PATH", help="working directory (default: the project root)")
    coordinator.add_argument("--print", action="store_true", dest="print_only", help="print the scope, slice limits, environment additions, and helper command or view; run nothing")
    coordinator.add_argument("command", nargs="*", help="command to run, after a literal -- (default: $SHELL)")
    coordinator.set_defaults(handler=_cmd_box)

    box = subparsers.add_parser(
        "sandbox",
        help="show or complete the configuration.sandbox section",
        description=(
            "configuration.sandbox holds the defaults for `wrkslots run`, `wrkslots "
            "shell-command`, and agent launchers that box agents to slots. `init` writes the "
            "full section for a new project; unknown keys are refused."
        ),
        epilog=(
            "Keys: isolation (userns|cgroup|root), home (ro|hidden), home_shared, home_private, "
            "home_hidden, home_expose ($HOME-relative lists), home_private_files (top-level "
            "names), outputs (project-root-relative list), read_write (absolute or ~/ paths; "
            "$USER and $HOME expanded), env (NAME: value; leading ~ is $HOME), "
            "tmp_size, protect_system, coordinator_writable (worktrees|project: what `wrkslots box` "
            "may write), limits {memory_max, memory_high, cpu_quota, tasks_max, "
            "io_weight, all_slots_memory_max, all_slots_cpu_quota}.\n\n"
            "Examples:\n"
            "  wrkslots sandbox show-config\n"
            "  wrkslots sandbox write-defaults"
        ),
        formatter_class=formatter,
    )
    box_actions = box.add_subparsers(dest="sandbox_command", metavar="ACTION")
    show = box_actions.add_parser(
        "show-config",
        help="print the effective sandbox configuration as JSON",
        description=(
            "Print configuration.sandbox with every default filled in, exactly as `wrkslots "
            "run` will use it (before per-run options)."
        ),
        formatter_class=formatter,
    )
    show.set_defaults(handler=_cmd_sandbox_show)
    write_defaults = box_actions.add_parser(
        "write-defaults",
        help="add every missing sandbox default to the project configuration",
        description=(
            "Write each missing configuration.sandbox key (and missing limits key) with its "
            "default value. Present keys, and every other configuration key, are left as they "
            "are; the result is validated before it is written. A YAML file is rewritten in the "
            "canonical literate form (hand-written comments are regenerated) and a JSON file "
            "stays JSON; the previous bytes are saved to .wrkslots.yml.bak."
        ),
        formatter_class=formatter,
    )
    write_defaults.set_defaults(handler=_cmd_sandbox_write_defaults)
    box.set_defaults(handler=_cmd_sandbox_help, sandbox_parser=box)

    limits = subparsers.add_parser(
        "limits",
        help="show or apply the machine-wide guard on everything this user runs",
        description=(
            "Apply runtime (reboot-cleared) memory and CPU ceilings to this user's whole "
            "user-UID.slice with `sudo -n systemctl set-property --runtime`, so that every "
            "process the user runs, including agents that a harness moves into its own "
            "slice, shares one outer bound. Per-slot limits (wrkslots run) sit inside it. "
            "Nothing is written to host configuration."
        ),
        epilog="Example: wrkslots limits apply --memory-fraction 0.8 --cpu-fraction 0.9",
        formatter_class=formatter,
    )
    limits.add_argument("action", choices=("show", "apply", "clear"), help="show current values, apply new ones, or remove them")
    limits.add_argument("--memory-fraction", type=float, default=0.8, metavar="F", help="fraction of physical RAM for MemoryMax (default: 0.8)")
    limits.add_argument("--cpu-fraction", type=float, default=0.9, metavar="F", help="fraction of all CPUs for CPUQuota (default: 0.9)")
    limits.set_defaults(handler=_cmd_limits)

    shell_command = subparsers.add_parser(
        "shell-command",
        help="print an exec-only shell command line that enters a slot's box",
        description=(
            "Print one shell command line that replaces the current interactive shell with "
            "`wrkslots run SLOT -- SHELL -i`, using absolute interpreter paths and exec at "
            "every step so the process ID never changes. A terminal multiplexer that only "
            "starts agents in a pane whose own shell is at its prompt (Herdr) keeps working. "
            "An agent launcher runs it in a fresh pane before starting a harness. With a COMMAND "
            "after --, the line runs that program boxed instead of the shell (used for root "
            "isolation, where sudo stays in front of the program and the multiplexer cannot start "
            "an agent in the pane itself). The box is the same for plain-worktree and image-backed "
            "slots. With --box and no SLOT, the line enters a coordinator box (`wrkslots box`) "
            "instead, starting in --cwd. A caller that spawns a process itself, rather than "
            "typing a line into a pane, takes the JSON form's argv instead: it's the same command "
            "as words, without the shell's leading exec, ending in `--` and the COMMAND it asked "
            "for, so more words can be appended after it."
        ),
        epilog=(
            "Examples:\n"
            "  wrkslots shell-command slot01 --format json\n"
            "  wrkslots shell-command slot01 --isolation root --format json -- /usr/local/bin/HARNESS ARGS\n"
            "  wrkslots shell-command slot01 --require-in-place --read-write /registry/handoffs --format json -- /usr/local/bin/HARNESS\n"
            "  wrkslots shell-command --box --cwd worktrees --format json\n"
            "  wrkslots shell-command --box --isolation root --format json -- /usr/local/bin/HARNESS ARGS"
        ),
        formatter_class=formatter,
    )
    shell_command.add_argument("slot", nargs="?", help="registered slot name (omitted with --box)")
    shell_command.add_argument("--slot-type", choices=("agent", "validate"), default=None, help="slot type; slot names are unique, so the record supplies it when omitted, and a type the record doesn't hold refuses (default: the record's)")
    shell_command.add_argument(
        "--box",
        action="store_true",
        help="enter a coordinator box (`wrkslots box`) instead of a slot's box; no SLOT",
    )
    shell_command.add_argument(
        "--name",
        default="coordinator",
        metavar="NAME",
        help="with --box: the box name (default: coordinator)",
    )
    shell_command.add_argument(
        "--writable",
        choices=sandbox.COORDINATOR_SCOPES,
        default=None,
        help="with --box: worktrees or project (default: configuration.sandbox.coordinator_writable)",
    )
    shell_command.add_argument(
        "--cwd",
        metavar="PATH",
        help="with --box: the box's working directory (default: the project root)",
    )
    shell_command.add_argument(
        "--isolation",
        choices=sandbox.ISOLATIONS,
        default=None,
        help="passed to run (default: configuration.sandbox.isolation, else userns)",
    )
    shell_command.add_argument("--shell", default=None, metavar="PATH", help="interactive shell (default: $SHELL, else /bin/bash)")
    shell_command.add_argument(
        "--checkout-alias",
        metavar="PATH",
        default=None,
        help="passed to run: also bind an Eden slot's checkout at this absolute path inside the box (see `wrkslots run --help`)",
    )
    shell_command.add_argument(
        "--require-in-place",
        action="store_true",
        help="passed to run: refuse by name when the spawned process can't be placed in its scope in place, instead of falling back to `systemd-run --scope` and changing the process ID (see `wrkslots run --help`). A slot's box only, not --box",
    )
    shell_command.add_argument(
        "--read-write",
        action="append",
        metavar="PATH",
        help="passed to run (or box): extra absolute or ~/ path left writable, skipped if missing; $USER and $HOME are expanded (repeatable; added to configuration.sandbox.read_write)",
    )
    shell_command.add_argument(
        "--format",
        choices=("text", "json"),
        default="text",
        help="text prints the command line; json for a slot prints {command, argv, slot_path, slot_type, isolation, cwd}, plus checkout and checkout_alias for an Eden slot (its cwd is the mount, or the alias); with --box it prints {command, argv, slot_path, isolation, box} with no cwd or slot_type, where slot_path is the box's working directory. argv is the command line as words, without the shell's leading exec, so a caller can spawn it directly and append more words after the COMMAND it ends with (default: text)",
    )
    shell_command.add_argument(
        "command",
        nargs="*",
        help="program to run boxed instead of the interactive shell, after a literal -- (default: SHELL -i)",
    )
    shell_command.set_defaults(handler=_cmd_shell_command)
    for name in ("image", "worktrees-image", "reservation-image", "disk-pools", "migrate", "run", "box", "sandbox", "limits", "shell-command"):
        _fill_help(subparsers.choices[name])


def _view_arguments(parser: argparse.ArgumentParser) -> None:
    """The view and limit options shared by `run` and `box` (and passed through by shell-command)."""

    parser.add_argument(
        "--isolation",
        choices=sandbox.ISOLATIONS,
        default=None,
        help=(
            "userns: limits plus the file-system view in an unprivileged user namespace; root: "
            "the same view built through sudo -n, dropped to you and sealed with no_new_privs "
            "(setuid helpers, sudo included, fail inside); cgroup: limits only, no file-system "
            "view (default: configuration.sandbox.isolation, else userns). Every mode is an "
            "accident boundary for cooperative but sloppy agents — it keeps wayward writes out "
            "of the real home directory and the host /tmp — not a security boundary against a "
            "hostile or racing process running as the same user"
        ),
    )
    parser.add_argument(
        "--home",
        choices=sandbox.HOME_MODES,
        help="ro: every real $HOME entry visible read-only in the slot's layer; hidden: only home_expose paths (default: configuration.sandbox.home, else ro)",
    )
    parser.add_argument(
        "--home-shared",
        action="append",
        metavar="REL",
        help="$HOME-relative path bound read-write onto itself, shared with the host (repeatable; added to configuration.sandbox.home_shared)",
    )
    parser.add_argument(
        "--home-private",
        action="append",
        metavar="REL",
        help="$HOME-relative directory replaced by a persistent per-slot writable directory in the slot's layer (repeatable; added to configuration.sandbox.home_private)",
    )
    parser.add_argument(
        "--home-private-file",
        action="append",
        metavar="NAME",
        help="top-level $HOME file seeded once into the slot's layer as a private writable copy (repeatable; added to configuration.sandbox.home_private_files)",
    )
    parser.add_argument(
        "--home-hidden",
        action="append",
        metavar="REL",
        help="$HOME-relative path masked in the box: empty read-only directory or /dev/null (repeatable; added to configuration.sandbox.home_hidden)",
    )
    parser.add_argument(
        "--home-expose",
        action="append",
        metavar="REL",
        help="with --home hidden: $HOME-relative path bound back read-only (repeatable; added to configuration.sandbox.home_expose)",
    )
    parser.add_argument(
        "--output",
        action="append",
        metavar="REL",
        help="project-root-relative directory in the primary checkout left writable, skipped if missing (repeatable; added to configuration.sandbox.outputs)",
    )
    parser.add_argument(
        "--read-write",
        action="append",
        metavar="PATH",
        help="extra absolute or ~/ path left writable, skipped if missing; $USER and $HOME are expanded (repeatable; added to configuration.sandbox.read_write)",
    )
    parser.add_argument(
        "--env",
        action="append",
        metavar="NAME=VALUE",
        help="extra environment variable for COMMAND; a leading ~ in VALUE is your $HOME (repeatable; overrides configuration.sandbox.env)",
    )
    parser.add_argument("--tmp-size", metavar="SIZE", help="size limit of the per-launch /tmp tmpfs, such as 16G or 25%% (default: configuration.sandbox.tmp_size, else 16G)")
    parser.add_argument("--memory-max", metavar="SIZE", help="slot memory limit, such as 32G (swap is disabled when set)")
    parser.add_argument("--memory-high", metavar="SIZE", help="slot memory throttling threshold, such as 24G")
    parser.add_argument("--cpu-quota", metavar="PERCENT", help="slot CPU limit, such as 800%% for eight CPUs")
    parser.add_argument("--tasks-max", type=int, metavar="N", help=f"slot process and thread limit (default: configuration, else {sandbox.DEFAULT_TASKS_MAX})")
    parser.add_argument("--no-protect-system", action="store_true", help="leave mounts outside the slot writable ($HOME stays read-only; limits and masks still apply)")


def _fill(text: str | None) -> str | None:
    """Wrap prose paragraphs for the raw-description help formatter; keep indented lines."""

    import textwrap

    if not text:
        return text
    blocks = []
    for block in text.split("\n\n"):
        lines = block.split("\n")
        prose = " ".join(line for line in lines if not line.startswith("  "))
        indented = [line for line in lines if line.startswith("  ")]
        parts = [textwrap.fill(prose, width=96)] if prose else []
        blocks.append("\n".join([*parts, *indented]))
    return "\n\n".join(blocks)


def _fill_help(parser: argparse.ArgumentParser) -> None:
    parser.description = _fill(parser.description)
    parser.epilog = _fill(parser.epilog)
    for action in parser._actions:
        if isinstance(action, argparse._SubParsersAction):
            for child in action.choices.values():
                _fill_help(child)


def _slot_arguments(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("slot", help="registered slot name")
    parser.add_argument("--slot-type", choices=("agent", "validate"), default="agent", help="slot type (default: agent)")


def _cmd_wt_image_help(args: argparse.Namespace) -> int:
    parser = args.wt_image_parser
    assert isinstance(parser, argparse.ArgumentParser)
    parser.print_help()
    return 0


def _wt_settings(
    args: argparse.Namespace,
) -> "tuple[cli.Config, worktreesimage.WorktreesImageSettings]":
    config = _config(args)
    if config.worktrees_image is None:
        if config.worktrees_image_skipped is not None:
            raise _refuse(
                f"worktrees_image does not apply on this host: "
                f"{config.worktrees_image_skipped}"
            )
        raise _refuse(
            "no worktrees_image configured; add a worktrees_image section "
            "(path, size_bytes, fs: btrfs, mount: kernel) to enable it"
        )
    return config, config.worktrees_image


def _cmd_reservation_image_help(args: argparse.Namespace) -> int:
    parser = args.reservation_image_parser
    assert isinstance(parser, argparse.ArgumentParser)
    parser.print_help()
    return 0


def _reservation_settings(
    args: argparse.Namespace,
) -> "tuple[cli.Config, worktreesimage.ReservationImageSettings]":
    # Bind-free: create must run before the image exists, and status
    # must never mount. Create mounts the image itself; the next
    # establishing load establishes any binds.
    config = _config(args, mount_images=False, establish_binds=False)
    if config.reservation_image is None:
        if config.reservation_image_skipped is not None:
            raise _refuse(
                "reservation_image does not apply on this host: "
                f"{config.reservation_image_skipped}"
            )
        raise _refuse(
            "no reservation_image configured; add a reservation_image section "
            "(path, size_bytes, default_lane_bytes, metadata_reserve_bytes) "
            "to enable it, after deploying a wrkslots that knows the key"
        )
    return config, config.reservation_image


def _cmd_reservation_image_create(args: argparse.Namespace) -> int:
    config, settings = _reservation_settings(args)
    image_file = settings.image_file(config.root)
    floor = config.disk_provisioning_floor_bytes
    if floor is not None and not os.path.lexists(image_file):
        parent = image_file.parent
        while not parent.exists() and parent.parent != parent:
            parent = parent.parent
        free = shutil.disk_usage(parent).free
        if free - settings.size_bytes < floor:
            raise _refuse(
                "reservation-image-host-floor: allocating "
                f"{settings.size_bytes} bytes with {free} free would leave "
                f"{free - settings.size_bytes}, below the provisioning floor "
                f"{floor}; remedy: free host disk or lower size_bytes by an "
                "owner decision"
            )
    try:
        worktreesimage.create_reservation_image(config.root, config.control, settings)
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    print(
        f"created and mounted {image_file} ({settings.size_bytes} bytes, "
        "fully allocated btrfs, simple quotas, discard disabled)"
    )
    return 0


def _cmd_reservation_image_status(args: argparse.Namespace) -> int:
    config, settings = _reservation_settings(args)
    report = reservations.status_report(config.root, config.control, settings)
    if args.format == "json":
        print(json.dumps(report, indent=2))
        return 0
    print(f"image: {report['image_file']} (exists={report['image_exists']})")
    print(
        f"mount point: {report['mount_point']} state={report['state']} "
        f"size={report['size_bytes']} reserve={report['metadata_reserve_bytes']} "
        f"default_lane={report['default_lane_bytes']} "
        f"identity_verified={report['identity_verified']}"
    )
    attestation = report.get("attestation")
    if isinstance(attestation, dict):
        print(
            f"extents: covered={attestation['covered_bytes']} "
            f"extents={attestation['extents']} nocow={attestation['nocow']}"
        )
    sidecars = report["sidecars"]
    assert isinstance(sidecars, list)
    for sidecar in sidecars:
        assert isinstance(sidecar, dict)
        print(
            f"reservation {sidecar['name']} {sidecar['state']} "
            f"bytes={sidecar['bytes']} subvolume={sidecar['subvolume_id']}"
        )
    admission = report.get("admission")
    if isinstance(admission, dict):
        print(
            f"admission: committed={admission['committed_bytes']} "
            f"largest_admissible={admission['largest_admissible_bytes']} "
            f"encumbrances={admission['encumbrances']}"
        )
        notes = admission["notes"]
        assert isinstance(notes, list)
        for note in notes:
            print(f"note: {note}")
    problems = report["problems"]
    assert isinstance(problems, list)
    for problem in problems:
        print(f"problem: {problem}")
    return 0


def _pool_arguments(
    parser: argparse.ArgumentParser, *, pool_required: bool = False
) -> None:
    parser.add_argument(
        "--pool",
        required=pool_required,
        metavar="ID",
        help="pool id from the pool file; one pool owns each ledger, so a client names the pool rather than a control directory" + ("" if pool_required else " (default: every pool in the file)"),
    )
    parser.add_argument("--pool-config", metavar="PATH", help="pool file to read instead of $DISK_POOLS_CONFIG or ~/.local/etc/host-limits/disk-pools.toml")
    parser.add_argument("--format", choices=("human", "json"), default="human", help="human prints the summary a coordinator acts on; json prints the whole report, which is what another registry clients through (default: human)")


def _pool_sale_arguments(
    parser: argparse.ArgumentParser, *, kind_default: str | None = None
) -> None:
    parser.add_argument("--name", required=True, metavar="NAME", help="reservation name, at most 64 characters; a taken name refuses rather than selling the bytes twice")
    parser.add_argument(
        "--kind",
        choices=reservations.KINDS_V2,
        required=kind_default is None,
        default=kind_default,
        help="what the bytes are for" + (f" (default: {kind_default})" if kind_default else ""),
    )
    parser.add_argument("--owner-kind", choices=reservations.OWNER_KINDS, help="who holds the bytes (default: --kind)")
    parser.add_argument("--owner-identity", required=True, metavar="TEXT", help="the holder as a coordinator would name it, on one line")
    parser.add_argument("--registry", required=True, metavar="TEXT", help="which registry is asking, so a second registry's refusal names the first one plainly")
    parser.add_argument("--agent", metavar="AGENT", help="agent holding the bytes, where one applies")
    parser.add_argument("--slot", metavar="SLOT", help="slot holding the bytes, where one applies")
    parser.add_argument("--run-id", metavar="ID", help="run id holding the bytes, where one applies")
    parser.add_argument("--purpose", required=True, metavar="TEXT", help="one line naming the work, which refusals quote back to whoever they refuse")
    parser.add_argument("--operation-id", metavar="ID", help="32-hex operation id; retrying the same operation with the same request returns the existing row (default: minted and printed)")


_PoolResult = TypeVar("_PoolResult")


def _pool_call(work: Callable[[], _PoolResult], *, locked: bool = True) -> _PoolResult:
    """One pool call, with its lock rank recorded and refusals intact.

    ``ReservationError`` isn't a ``Refusal`` the main handler would
    catch, so the named text crosses here exactly as the core wrote
    it, arithmetic, holders and remedy included.
    """

    from wrkslots import cli

    try:
        if not locked:
            return work()
        with cli._disk_pool_section():
            return work()
    except reservations.ReservationError as exc:
        raise _refuse(str(exc)) from exc


def _host_pool_file(
    args: argparse.Namespace, *, required: bool = True
) -> pooladmission.PoolFile | None:
    explicit = getattr(args, "pool_config", None)
    pool_file = _pool_call(
        lambda: pooladmission.load_pool_file(explicit), locked=False
    )
    if pool_file is None and required:
        raise _refuse(
            "disk-pool-admission-not-enabled: no pool file at "
            f"{pooladmission.pool_file_path(explicit)}, so this host sells "
            "no disk-pool bytes; remedy: write the owner's pool file there, "
            "or point --pool-config or $DISK_POOLS_CONFIG at one"
        )
    return pool_file


def _selected_pools(
    pool_file: pooladmission.PoolFile, args: argparse.Namespace
) -> tuple[pooladmission.Pool, ...]:
    wanted = getattr(args, "pool", None)
    if wanted is None:
        return pool_file.pools
    pool = pool_file.pool(str(wanted))
    if pool is None:
        named = ", ".join(item.id for item in pool_file.pools) or "none"
        raise _refuse(
            f"disk-pool-unknown: {pool_file.path} (sha256={pool_file.sha256}) "
            f"carries no pool {wanted!r}; it names {named}"
        )
    return (pool,)


def _one_selected_pool(
    args: argparse.Namespace,
) -> tuple[pooladmission.PoolFile, pooladmission.Pool]:
    pool_file = _host_pool_file(args)
    assert pool_file is not None
    (pool,) = _selected_pools(pool_file, args)
    return pool_file, pool


def _pool_owner(args: argparse.Namespace) -> dict[str, object]:
    return _pool_call(
        lambda: pooladmission.owner_record(
            getattr(args, "owner_kind", None) or args.kind,
            args.owner_identity,
            args.registry,
            agent=getattr(args, "agent", None),
            slot=getattr(args, "slot", None),
            run_id=getattr(args, "run_id", None),
        ),
        locked=False,
    )


def _reservation_id(pool: pooladmission.Pool, wanted: str) -> str:
    """A reservation named by id or by name, refusing doubt by name."""

    sidecars = _pool_call(
        lambda: pooladmission.load_pool_sidecars(pool), locked=False
    )
    for sidecar in sidecars:
        if sidecar.reservation_id == wanted:
            return sidecar.reservation_id
    named = [item for item in sidecars if item.name == wanted]
    if len(named) == 1:
        return named[0].reservation_id
    if len(named) > 1:
        raise _refuse(
            f"reservation-operation-conflict: pool {pool.id} carries "
            f"{len(named)} rows named {wanted!r}, so the name doesn't pick "
            "one; remedy: pass the reservation id 'wrkslots disk-pools "
            "status' shows"
        )
    raise _refuse(
        f"reservation-sidecar-missing: pool {pool.id} carries no "
        f"reservation {wanted!r}; 'wrkslots disk-pools status' shows "
        "the holders"
    )


def _print_reservation(
    args: argparse.Namespace,
    pool: pooladmission.Pool,
    sidecar: reservations.Sidecar,
    verb: str,
) -> int:
    if getattr(args, "format", "human") == "json":
        print(json.dumps({
            "pool_id": pool.id,
            "pool_class": pool.kind,
            "reservation": reservations.sidecar_to_obj(sidecar),
        }, indent=2, sort_keys=True))
        return 0
    kind = "backed" if pool.backed else "ledger-only, not backed"
    print(
        f"{verb} pool={pool.id} ({kind}) name={sidecar.name} "
        f"state={sidecar.state} bytes={sidecar.bytes} "
        f"reservation_id={sidecar.reservation_id} "
        f"operation_id={sidecar.operation_id}"
    )
    return 0


def _cmd_disk_pools_help(args: argparse.Namespace) -> int:
    parser = args.disk_pools_parser
    assert isinstance(parser, argparse.ArgumentParser)
    parser.print_help()
    return 0


def _cmd_disk_pools_status(args: argparse.Namespace) -> int:
    pool_file = _host_pool_file(args, required=False)
    if pool_file is None:
        path = pooladmission.pool_file_path(getattr(args, "pool_config", None))
        if getattr(args, "format", "human") == "json":
            print(json.dumps({
                "enabled": False, "pool_file": str(path), "pools": [],
            }, indent=2, sort_keys=True))
        else:
            print(
                f"disk pool admission isn't enabled: no pool file at {path}"
            )
        return 0
    reports = [
        _pool_call(lambda: pooladmission.pool_status(pool), locked=False)
        for pool in _selected_pools(pool_file, args)
    ]
    if getattr(args, "format", "human") == "json":
        print(json.dumps({
            "enabled": True,
            "pool_file": str(pool_file.path),
            "pool_file_sha256": pool_file.sha256,
            "pools": reports,
        }, indent=2, sort_keys=True))
        return 0
    print(f"pool file: {pool_file.path} sha256={pool_file.sha256}")
    if not reports:
        print("the pool file names no pools")
    for report in reports:
        kind = "backed" if report["backed"] else "ledger-only, not backed"
        print(f"pool {report['id']} ({kind}) budget={report['budget_bytes']} committed={report['committed_bytes']} largest_admissible={report['largest_admissible_bytes']}")
        print(f"  control={report['control_dir']} ceiling={report['ceiling_bytes']} default_lane={report['default_lane_bytes']} default_validate={report['default_validate_bytes']} lease_seconds={report['lease_seconds']}")
        encumbrances = report["encumbrances"]
        assert isinstance(encumbrances, dict)
        print("  encumbrances: " + " ".join(f"{key}={value}" for key, value in encumbrances.items()))
        if report["drain_date"] is not None:
            print(f"  drain_date={report['drain_date']} free_path={report['free_path']} free={report['free_bytes']} free_floor={report['free_floor_bytes']}")
        print(f"  pending_return={report['pending_return_bytes']} reclaimable_build_output={report['reclaimable_bytes']}")
        holders = report["holder_lines"]
        assert isinstance(holders, list)
        for holder in holders:
            print(f"  holder: {holder}")
        if not holders:
            print("  holders: none")
        for label in ("expired_asks", "problems"):
            rows = report[label]
            assert isinstance(rows, list)
            for row in rows:
                print(f"  {'ask' if label == 'expired_asks' else 'problem'}: {row}")
    return 0


def _cmd_disk_pools_reconcile(args: argparse.Namespace) -> int:
    apply = bool(getattr(args, "apply", False))
    pool_file = _host_pool_file(args, required=False)
    if pool_file is None:
        path = pooladmission.pool_file_path(getattr(args, "pool_config", None))
        if getattr(args, "format", "human") == "json":
            print(json.dumps({
                "enabled": False, "apply": apply,
                "pool_file": str(path), "pools": [],
            }, indent=2, sort_keys=True))
        else:
            print(
                f"disk pool admission isn't enabled: no pool file at {path}"
            )
        return 0
    from wrkslots import cli

    extra: set[str] = set()
    for operation in getattr(args, "known_operation_id", None) or ():
        if re.fullmatch(r"[0-9a-f]{32}", str(operation)) is None:
            raise _refuse(
                f"disk-pool-operation-id-malformed: --known-operation-id "
                f"{operation!r} is not a 32-hex operation id; reconcile "
                "sold nothing and freed nothing"
            )
        extra.add(str(operation))
    # Scan every selected pool before applying any of them, so an
    # unreadable project beside a healthy pool can't leave the healthy
    # pool reconciled and the other one silently assumed journal-free.
    selected = _selected_pools(pool_file, args)
    known_by_pool = {
        pool.id: cli._pool_journal_operation_ids(pool) | frozenset(extra)
        for pool in selected
    }
    judged = [
        {
            "pool_id": pool.id,
            "pool_class": pool.kind,
            "known_operation_ids": sorted(known_by_pool[pool.id]),
            "rows": _pool_call(
                lambda: pooladmission.reconcile(
                    pool, apply=apply,
                    known_operation_ids=known_by_pool[pool.id],
                ),
                locked=apply,
            ),
        }
        for pool in selected
    ]
    if getattr(args, "format", "human") == "json":
        print(json.dumps({
            "enabled": True, "apply": apply,
            "pool_file": str(pool_file.path),
            "pool_file_sha256": pool_file.sha256,
            "pools": judged,
        }, indent=2, sort_keys=True))
        return 0
    print(
        f"{'reconciled' if apply else 'dry run, nothing changed'}: "
        f"{pool_file.path} sha256={pool_file.sha256}"
    )
    for entry in judged:
        kind = (
            "backed" if entry["pool_class"] == "backed"
            else "ledger-only, not backed"
        )
        print(f"pool {entry['pool_id']} ({kind})")
        rows = entry["rows"]
        assert isinstance(rows, list)
        if not rows:
            print("  no reservations")
        for row in rows:
            assert isinstance(row, dict)
            print(
                f"  {row['action']} {row['name']} state={row['state']} "
                f"bytes={row['bytes']} applied={row['applied']}: {row['reason']}"
            )
    if not apply:
        print("rerun with --apply to free the rows the evidence proves stranded")
    return 0


def _cmd_disk_pools_reserve(args: argparse.Namespace) -> int:
    _pool_file, pool = _one_selected_pool(args)
    owner = _pool_owner(args)
    operation_id = getattr(args, "operation_id", None) or uuid.uuid4().hex
    sidecar = _pool_call(lambda: pooladmission.reserve(
        pool,
        name=args.name,
        nbytes=args.nbytes,
        kind=args.kind,
        owner=owner,
        purpose=args.purpose,
        operation_id=operation_id,
        incarnation_id=getattr(args, "incarnation_id", None),
        allocation_path=getattr(args, "allocation_path", None),
        ceiling_bytes=getattr(args, "ceiling_bytes", None),
        lease_seconds=getattr(args, "lease_seconds", None),
        override_disk_floor=bool(getattr(args, "override_disk_floor", False)),
        reclaimable_build_output=bool(
            getattr(args, "reclaimable_build_output", False)
        ),
    ))
    return _print_reservation(args, pool, sidecar, "reserved")


def _cmd_disk_pools_commit(args: argparse.Namespace) -> int:
    _pool_file, pool = _one_selected_pool(args)
    reservation_id = _reservation_id(pool, args.reservation)
    sidecar = _pool_call(lambda: pooladmission.commit(pool, reservation_id))
    return _print_reservation(args, pool, sidecar, "live")


def _cmd_disk_pools_release(args: argparse.Namespace) -> int:
    _pool_file, pool = _one_selected_pool(args)
    reservation_id = _reservation_id(pool, args.reservation)

    def work() -> reservations.Sidecar:
        if getattr(args, "mark_pending_delete", False):
            pooladmission.mark_pending_delete(pool, reservation_id)
        return pooladmission.release(
            pool, reservation_id, proof=args.proof
        )

    return _print_reservation(args, pool, _pool_call(work), "released")


def _cmd_disk_pools_grandfather(args: argparse.Namespace) -> int:
    _pool_file, pool = _one_selected_pool(args)
    owner = _pool_owner(args)
    measured_at: float | None = None
    raw_measured = getattr(args, "measured_at", None)
    if raw_measured is not None:
        try:
            parsed = datetime.datetime.fromisoformat(str(raw_measured))
        except ValueError:
            raise _refuse(
                f"--measured-at {raw_measured!r} isn't an ISO timestamp"
            ) from None
        if parsed.tzinfo is None:
            raise _refuse(
                f"--measured-at {raw_measured!r} carries no zone, so it "
                "doesn't name one instant"
            )
        measured_at = parsed.timestamp()
    sidecar = _pool_call(lambda: pooladmission.record_grandfathered(
        pool,
        name=args.name,
        measured_bytes=args.measured_bytes,
        headroom_bytes=args.headroom_bytes,
        owner=owner,
        purpose=args.purpose,
        operation_id=getattr(args, "operation_id", None) or uuid.uuid4().hex,
        allocation_path=args.allocation_path,
        measured_at=measured_at,
        kind=args.kind,
    ))
    return _print_reservation(args, pool, sidecar, "grandfathered")


def _cmd_wt_image_create(args: argparse.Namespace) -> int:
    if (args.path is None) != (args.size_bytes is None):
        raise _refuse("--path and --size-bytes must be given together")
    if args.path is not None:
        # Before enabling: no section to read yet (#1151). The same
        # validation as a configured section applies to the pair.
        from wrkslots import cli

        root = cli._discover_root(args.project_root)
        try:
            settings = worktreesimage.settings_from_obj(
                {"path": args.path, "size_bytes": args.size_bytes}
            )
            worktreesimage.create_image(settings.image_file(root), settings.size_bytes)
        except worktreesimage.WorktreesImageError as exc:
            raise _refuse(str(exc)) from exc
        print(f"created {settings.image_file(root)} ({settings.size_bytes} bytes, sparse btrfs)")
        return 0
    config, settings = _wt_settings(args)
    try:
        worktreesimage.create_image(settings.image_file(config.root), settings.size_bytes)
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    print(f"created {settings.image_file(config.root)} ({settings.size_bytes} bytes, sparse btrfs)")
    return 0


def _cmd_wt_image_mount(args: argparse.Namespace) -> int:
    config, settings = _wt_settings(args)
    mount_point = settings.mount_point(config.control, config.worktrees)
    try:
        worktreesimage.ensure_image_mounted(
            config.root, config.control, settings, config.worktrees
        )
        worktreesimage.ensure_binds(
            config.control,
            worktreesimage.image_mount_dir(config.control),
            config.worktrees,
            settings,
        )
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    suffix = "" if settings.direct else " (binds re-established)"
    print(f"mounted {settings.image_file(config.root)} at {mount_point}{suffix}")
    return 0


def _cmd_wt_image_collapse_binds(args: argparse.Namespace) -> int:
    config, settings = _wt_settings(args)
    if settings.direct:
        raise _refuse(
            "in mount_at: worktrees_dir layout there are no per-slot "
            "binds to collapse"
        )
    try:
        done, skipped = worktreesimage.collapse_duplicate_binds(
            config.control, config.worktrees, apply=args.apply
        )
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    for line in done:
        print(line)
    for line in skipped:
        print(f"skipped: {line}", file=sys.stderr)
    if not done and not skipped:
        print("no doubled binds")
    return 3 if skipped else 0


def _cmd_wt_image_unmount(args: argparse.Namespace) -> int:
    config, settings = _wt_settings(args)
    mount_point = settings.mount_point(config.control, config.worktrees)
    if settings.direct:
        # Every wrkslots command remounts on config load, and this one is
        # no exception: the direct slots directory cannot be left
        # unmounted here (and must never be unmounted from inside a
        # slot). Say so instead of silently remounting on the next load.
        raise _refuse(
            "in mount_at: worktrees_dir layout the image mounts at the slots "
            "directory and every wrkslots command remounts it; unmount it "
            "outside wrkslots only when no slot is in use, or switch layout "
            "with 'wrkslots worktrees-image migrate-layout --to binds' first"
        )
    try:
        worktreesimage.unmount_image(mount_point)
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    print(f"unmounted {mount_point}")
    return 0


#: What each reclaim marker state means for the slot's bind (#2238).
_RECLAIM_MARKER_MEANING = {
    worktreesimage.RECLAIM_LIVE: "a reclaimer holds it; its bind is not re-established",
    worktreesimage.RECLAIM_STALE: "its reclaimer exited; ignored, reused by the next reclaim",
    worktreesimage.RECLAIM_UNVERIFIABLE: "not a lockable regular file; honoured as live",
}


def _cmd_wt_image_status(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config, settings = _wt_settings(args)
    report = worktreesimage.status_report(config.root, config.worktrees, settings)
    lock_missing: list[str] = []
    try:
        lock_missing = cli._image_slots_missing_lock(config, [cli._load_active(config)])
        report["lock_missing"] = lock_missing
    except (cli.Refusal, cli.StateError, OSError) as exc:
        report["lock_missing"] = lock_missing
        report["lock_check_error"] = str(exc)
    if args.format == "json":
        print(json.dumps(report, indent=2))
        return 0
    print(f"image: {report['image_file']} (exists={report['image_exists']})")
    print(
        f"mount point: {report['mount_point']} state={report['state']} "
        f"mount_at={report['mount_at']} quota={report['quota_mode']}"
    )
    print(f"validate: {report['validate_dir']} bind={report['validate_bind']}")
    doubled_binds = report["doubled_binds"]
    assert isinstance(doubled_binds, list)
    for doubled in doubled_binds:
        assert isinstance(doubled, dict)
        print(
            f"doubled binds: slot {doubled['slot']} at {doubled['target']} "
            f"({doubled['layers']} layers, identical={doubled['identical']}); "
            "repair with 'wrkslots worktrees-image collapse-binds'"
        )
    reclaim_markers = report["reclaim_markers"]
    assert isinstance(reclaim_markers, dict)
    for slot, state in reclaim_markers.items():
        print(f"reclaim marker: slot {slot} {state} ({_RECLAIM_MARKER_MEANING[state]})")
    if report["image_exists"]:
        print(f"apparent={report['apparent_bytes']} allocated={report['allocated_bytes']}")
    for entry in lock_missing:
        print(f"lock missing: {entry}")
    if "lock_check_error" in report:
        print(f"lock check unavailable: {report['lock_check_error']}")
    if report["state"] != worktreesimage.MOUNTED:
        print("remedy: wrkslots worktrees-image mount")
    return 0


def _cmd_wt_image_grow(args: argparse.Namespace) -> int:
    config, settings = _wt_settings(args)
    try:
        worktreesimage.grow_image(
            settings.image_file(config.root),
            settings.mount_point(config.control, config.worktrees),
            args.to_size_bytes,
        )
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    print(f"grew {settings.image_file(config.root)} to {args.to_size_bytes} bytes")
    return 0


def _cmd_wt_image_trim(args: argparse.Namespace) -> int:
    config, settings = _wt_settings(args)
    try:
        output = worktreesimage.trim_image(
            settings.mount_point(config.control, config.worktrees)
        )
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    print(output or "trimmed")
    return 0


def _cmd_wt_seed_eden_backing(args: argparse.Namespace) -> int:
    """Seed the in-image Eden backing repo; dry run unless --yes (#1567)."""

    import time
    from typing import cast

    from wrkslots import cli, eden

    config, settings = _wt_settings(args)
    if not settings.eden_backing_repos:
        raise _refuse(
            "configuration.worktrees_image.eden_backing_repo is not set; name "
            "the in-image backing repo there before seeding it"
        )
    chosen = [
        entry
        for entry in settings.eden_backing_repos
        if args.name is None or entry.name == args.name
    ]
    if args.name is not None and not chosen:
        configured = ", ".join(e.name for e in settings.eden_backing_repos)
        raise _refuse(
            f"no eden backing named {args.name!r}; configured: {configured}"
        )
    if len(chosen) != 1:
        configured = ", ".join(e.name for e in settings.eden_backing_repos)
        raise _refuse(
            "several eden backings are configured; name one with --name "
            f"(configured: {configured})"
        )
    backing_entry = chosen[0]
    if config.worktrees_image_state != worktreesimage.MOUNTED:
        raise _refuse(
            f"worktrees image is {config.worktrees_image_state}; run "
            "'wrkslots worktrees-image mount' first"
        )
    source = Path(args.source).expanduser()
    if not source.is_absolute():
        raise _refuse(f"--from must be an absolute path: {args.source!r}")
    problem = eden.backing_repo_problem(source)
    if problem is not None:
        raise _refuse(problem)
    name = backing_entry.name
    mount_point = settings.mount_point(config.control, config.worktrees)
    root = worktreesimage.eden_backing_root(mount_point)
    final = worktreesimage.eden_backing_path(mount_point, backing_entry)
    cachepath = worktreesimage.hgcache_path(mount_point)
    staging_prefix = f".seeding-{name}-"
    staging_name = f"{staging_prefix}{secrets.token_hex(4)}"
    leftovers = (
        sorted(
            entry.name
            for entry in root.iterdir()
            if entry.name.startswith(staging_prefix)
        )
        if root.is_dir()
        else []
    )
    source_bytes, source_files = eden.measure_tree(source)
    facts = eden.backing_facts(source)
    free_before = shutil.disk_usage(mount_point).free
    report: dict[str, object] = {
        "dry_run": not args.yes,
        "source": str(source),
        "source_bytes": source_bytes,
        "source_files": source_files,
        "lazy_store": facts["lazy"],
        "requires": [
            str(item)
            for item in cast("tuple[str, ...]", facts["requires"])
        ],
        "upstream_default_path": facts["default_path"],
        "destination": str(final),
        "already_seeded": final.exists(),
        "staging_leftovers": leftovers,
        "image_free_bytes_before": free_before,
        "seed_command": [
            "sl", "clone", "-U", str(facts["default_path"]), str(root / staging_name)
        ],
        "hgcache_path": str(cachepath),
        "note": (
            "a lazy store still fetches content from its upstream on demand, "
            "exactly like the host backing"
            if facts["lazy"]
            else "store is not lazy by its requires markers"
        ),
    }
    if not args.yes:
        if args.format == "json":
            print(json.dumps(report, indent=2))
        else:
            print(f"dry run: would seed {final} from {source}")
            print(f"source_bytes={source_bytes} source_files={source_files}")
            print(f"lazy_store={facts['lazy']} upstream={facts['default_path']}")
            print(f"image_free_bytes={free_before}")
            print(f"command: {' '.join(report['seed_command'])}")  # type: ignore[arg-type]
            print(f"note: {report['note']}")
            if final.exists():
                print("already seeded: destination exists; --yes would refuse")
        return 0
    if final.exists():
        raise _refuse(f"eden backing already seeded at {final}; refusing to overwrite")
    if leftovers and not args.clean_staging:
        raise _refuse(
            f"leftover seed staging in {root}: {', '.join(leftovers)}; "
            "inspect it, then rerun with --clean-staging to remove only those"
        )
    # A lazy seed clones the upstream, not the source's store, so the
    # image need not hold the source's bytes (#1804); free space is
    # reported, not gated on the source size.
    started = time.monotonic()
    with cli._mutation_locks(config, args.wait_lock):
        state = cli._load_active(config)
        in_use = sorted(
            record.slot
            for record in state.slots
            for checkout in record.checkouts
            if checkout.vcs == "eden" and checkout.repository == str(final)
        )
        if in_use:
            raise _refuse(
                f"active Eden slots already name {final}: {', '.join(in_use)}; "
                "seeding under a live checkout is refused"
            )
        try:
            worktreesimage.ensure_eden_backing_root(mount_point)
            if args.clean_staging:
                for leftover in leftovers:
                    shutil.rmtree(root / leftover)
            staging = root / staging_name
            eden.seed_backing_repo(cli._eden_runner, source, staging, cachepath)
            os.rename(staging, final)
            descriptor = os.open(root, os.O_RDONLY)
            try:
                os.fsync(descriptor)
            finally:
                os.close(descriptor)
        except (eden.EdenError, worktreesimage.WorktreesImageError, OSError) as exc:
            raise _refuse(str(exc)) from exc
    dest_bytes, dest_files = eden.measure_tree(final)
    report.update(
        {
            "dry_run": False,
            "dest_bytes": dest_bytes,
            "dest_files": dest_files,
            "wall_seconds": round(time.monotonic() - started, 3),
            "image_free_bytes_after": shutil.disk_usage(mount_point).free,
            "qgroup_referenced_bytes": worktreesimage.qgroup_referenced_bytes(
                mount_point, root
            ),
        }
    )
    if args.format == "json":
        print(json.dumps(report, indent=2))
    else:
        print(f"seeded {final} from {source}")
        print(f"source_bytes={source_bytes} dest_bytes={dest_bytes}")
        print(f"wall_seconds={report['wall_seconds']}")
        print(
            f"image_free_bytes before={free_before} "
            f"after={report['image_free_bytes_after']}"
        )
        print(f"qgroup_referenced_bytes={report['qgroup_referenced_bytes']}")
        print(f"lazy_store={facts['lazy']} upstream={facts['default_path']}")
        print(f"note: {report['note']}")
    return 0


def _lock_slot_checkouts(config: "cli.Config", slot: str, slot_type: str) -> None:
    """Take wrkslots' image Git lock on every checkout of one slot row.

    No row (an unregistered directory being migrated by path) means no
    registration exists to lock. An unreadable registry is left to the
    doctor lock-missing finding; a foreign lock refuses.
    """

    from wrkslots import cli

    try:
        state = cli._load_active(config)
    except (cli.Refusal, cli.StateError, OSError):
        return
    record = next(
        (item for item in state.slots if item.slot == slot and item.slot_type == slot_type),
        None,
    )
    if record is None:
        return
    vcs = cli._GitVcs()
    for checkout in record.checkouts:
        _relative, repository = cli._stored_repository_path(config, checkout.repository)
        vcs.lock_worktree(
            repository, cli._stored_path_reference(config, checkout.path, "checkout path")
        )


def _assert_migratable(
    config: "cli.Config", slot: str, slot_type: str, slot_path: Path
) -> None:
    """The migrate-layout census bar for one slot (#1150).

    The slot must be registered (no row means no hold or liveness
    proof exists), have no hold, have an owner the registered
    liveness authority proves dead, and have no process the
    process-use census finds in it. Callers hold the mutation locks,
    so the proofs cannot go stale mid-copy.
    """

    from wrkslots import cli

    try:
        state = cli._load_active(config)
    except (cli.Refusal, cli.StateError, OSError) as exc:
        raise _refuse(
            f"cannot read the slot registry to prove slot {slot} is safe to "
            f"migrate: {exc}"
        ) from exc
    record = next(
        (item for item in state.slots if item.slot == slot and item.slot_type == slot_type),
        None,
    )
    if record is None:
        raise _refuse(
            f"slot {slot} is not registered on machine {config.machine}; migrate "
            "needs its registry row to prove it is unheld and its owner is dead - "
            "create or register the slot first ('wrkslots status' lists the rows "
            "this host knows)"
        )
    hold = cli._load_record_holds(config, [state]).get((record.machine, record.slot))
    if hold is None or hold.error is not None or hold.value is not None:
        detail = hold.error if hold is not None and hold.error else "slot is held"
        raise _refuse(f"slot {slot}: {detail}; unhold it before migrate")
    owner_state, owner_detail = cli._owner_liveness_states(config, [record])[
        (record.machine, record.slot, record.generation)
    ]
    if owner_state != "dead":
        raise _refuse(
            f"slot {slot}: owner is not proven dead ({owner_state}: "
            f"{owner_detail}); stop its agent before migrate"
        )
    try:
        cli._assert_slot_unused(
            slot_path,
            cli._record_for_slot_use_check(
                record, validate_complete=False, allow_live_validate_owner=False
            ),
        )
    except cli.Refusal as exc:
        raise _refuse(f"slot {slot} is in use; migrate only a stopped slot: {exc}") from exc


def _cmd_migrate(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config, settings = _wt_settings(args)
    if config.worktrees_image_state != worktreesimage.MOUNTED:
        raise _refuse(
            f"worktrees image is {config.worktrees_image_state}; run "
            "'wrkslots worktrees-image mount' first"
        )
    # The census proofs and the copy run under the mutation locks
    # (#1150), so a hold placed or an owner revived mid-copy cannot
    # slip past them.
    with cli._mutation_locks(config, args.wait_lock):
        return _cmd_migrate_locked(config, settings, args)


def _cmd_migrate_locked(
    config: "cli.Config",
    settings: worktreesimage.WorktreesImageSettings,
    args: argparse.Namespace,
) -> int:
    from wrkslots import cli

    slot_path = cli._slot_directory(config, args.slot, args.slot_type)
    if not slot_path.is_dir():
        raise _refuse(f"slot directory is missing: {slot_path}")
    if settings.direct:
        return _cmd_migrate_direct(config, settings, args, slot_path)
    if args.slot in worktreesimage.load_binds(config.control):
        _lock_slot_checkouts(config, args.slot, args.slot_type)
        print(f"{args.slot} is already bound from the worktrees image")
        return 0
    _assert_migratable(config, args.slot, args.slot_type, slot_path)
    before = worktreesimage.listing_signature(slot_path)
    before_git = worktreesimage.git_state_signature(slot_path)
    mount_dir = worktreesimage.image_mount_dir(config.control)
    subvolume = mount_dir / args.slot
    if subvolume.exists():
        raise _refuse(f"image subvolume already exists: {subvolume}; inspect it first")
    displaced = slot_path.parent / f".{args.slot}.premigrate-{secrets.token_hex(8)}"
    try:
        worktreesimage.create_slot_subvolume(subvolume, settings.slot_quota_bytes)
        try:
            shutil.copytree(
                slot_path,
                subvolume,
                dirs_exist_ok=True,
                symlinks=True,
                ignore=worktreesimage._skip_special,
            )
        except BaseException:
            # A failed copy must not leave a partial subvolume that the
            # next migrate attempt would refuse on; the original is
            # untouched either way.
            worktreesimage.delete_slot_subvolume(subvolume)
            raise
        if (
            worktreesimage.listing_signature(subvolume) != before
            or worktreesimage.git_state_signature(subvolume) != before_git
        ):
            worktreesimage.delete_slot_subvolume(subvolume)
            raise _refuse("migrated copy does not match the slot file by file; original kept")
        # Reclaim (#1149): move the verified original aside, bind the
        # subvolume at the original real path (path, registry record
        # and agent cwd never change), re-prove the displaced tree
        # unused, then delete it — nothing stays beneath the bind.
        # A crash between the rename and the bind leaves the original
        # at the named sibling; rename it back and rerun migrate.
        os.rename(slot_path, displaced)
        try:
            worktreesimage.bind_slot(config.control, mount_dir, args.slot, slot_path)
        except BaseException:
            if slot_path.is_dir() and next(slot_path.iterdir(), None) is None:
                slot_path.rmdir()
            os.rename(displaced, slot_path)
            worktreesimage.delete_slot_subvolume(subvolume)
            raise
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    try:
        _assert_migratable(config, args.slot, args.slot_type, displaced)
    except Exception as exc:
        raise _refuse(
            f"migrated {args.slot} into the worktrees image, bound at {slot_path}, but "
            f"the verified original at {displaced} could not be proven unused for "
            f"reclaim: {exc}; delete it once inspected"
        ) from exc
    try:
        shutil.rmtree(displaced)
    except OSError as exc:
        raise _refuse(
            f"migrated {args.slot} into the worktrees image, bound at {slot_path}, but "
            f"the verified original remains at {displaced}: {exc}; delete it once inspected"
        ) from exc
    _lock_slot_checkouts(config, args.slot, args.slot_type)
    print(f"migrated {args.slot} into the worktrees image, bound at {slot_path} (original reclaimed)")
    return 0


def _cmd_migrate_direct(
    config: "cli.Config",
    settings: worktreesimage.WorktreesImageSettings,
    args: argparse.Namespace,
    slot_path: Path,
) -> int:
    """Direct-layout `migrate`: turn a plain in-image slot dir into a subvolume.

    The slot already lives inside the mounted image; a staging subvolume
    is filled, compared file by file, and swapped in by two renames, and
    the plain original is then deleted (nothing is kept beneath anything
    in this layout).
    """

    if worktreesimage.is_subvolume(slot_path):
        _lock_slot_checkouts(config, args.slot, args.slot_type)
        print(f"{args.slot} is already a subvolume in the worktrees image")
        return 0
    _assert_migratable(config, args.slot, args.slot_type, slot_path)
    before = worktreesimage.listing_signature(slot_path)
    before_git = worktreesimage.git_state_signature(slot_path)
    staging = slot_path.parent / f".{args.slot}.migrating-{secrets.token_hex(8)}"
    displaced = slot_path.parent / f".{args.slot}.premigrate-{secrets.token_hex(8)}"
    try:
        worktreesimage.create_slot_subvolume(staging, settings.slot_quota_bytes)
        try:
            shutil.copytree(
                slot_path,
                staging,
                dirs_exist_ok=True,
                symlinks=True,
                ignore=worktreesimage._skip_special,
            )
        except BaseException:
            worktreesimage.delete_slot_subvolume(staging)
            raise
        if (
            worktreesimage.listing_signature(staging) != before
            or worktreesimage.git_state_signature(staging) != before_git
        ):
            worktreesimage.delete_slot_subvolume(staging)
            raise _refuse("migrated copy does not match the slot file by file; original kept")
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc
    os.rename(slot_path, displaced)
    try:
        os.rename(staging, slot_path)
    except OSError:
        os.rename(displaced, slot_path)
        worktreesimage.delete_slot_subvolume(staging)
        raise
    try:
        shutil.rmtree(displaced)
    except OSError as exc:
        raise _refuse(
            f"migrated {args.slot} into the worktrees image at {slot_path}, but the "
            f"verified plain original remains at {displaced}: {exc}; delete it once "
            "inspected"
        ) from exc
    _lock_slot_checkouts(config, args.slot, args.slot_type)
    print(f"migrated {args.slot} into the worktrees image at {slot_path} (original reclaimed)")
    return 0


def _layout_census(
    config: "cli.Config", state: "cli.ActiveState"
) -> "list[cli.ActiveRecord]":
    """Every agent slot, proven idle for a layout switch; refuses otherwise.

    The switch unmounts every slot's storage, so the bar is the removal
    fence's: the registered liveness authority says the owner is dead,
    no hold protects the slot, and the process-use census finds nobody
    in it. Validation slots refuse outright (they are ephemeral: finish
    or remove them first), as does a per-slot-image slot.
    """

    from wrkslots import cli

    records = list(state.slots)
    validate = [record for record in records if record.slot_type == "validate"]
    if validate:
        names = ", ".join(sorted(record.slot for record in validate))
        raise _refuse(
            f"validation slots exist ({names}); finish or remove them before "
            "switching the worktrees image layout"
        )
    holds = cli._load_record_holds(config, [state])
    liveness = cli._owner_liveness_states(config, records)
    for record in records:
        hold = holds.get((record.machine, record.slot))
        if hold is None or hold.error is not None or hold.value is not None:
            detail = hold.error if hold is not None and hold.error else "slot is held"
            raise _refuse(f"slot {record.slot}: {detail}; unhold it before migrate-layout")
        owner_state, owner_detail = liveness[
            (record.machine, record.slot, record.generation)
        ]
        if owner_state != "dead":
            raise _refuse(
                f"slot {record.slot}: owner is not proven dead ({owner_state}: "
                f"{owner_detail}); stop its agent before migrate-layout"
            )
        slot_path = cli._slot_directory(config, record.slot, record.slot_type)
        if cli._slot_image_at(config, slot_path) is not None:
            raise _refuse(
                f"slot {record.slot} uses a per-slot image; convert or remove it "
                "before switching the worktrees image layout"
            )
        cli._assert_slot_unused(
            slot_path,
            cli._record_for_slot_use_check(
                record, validate_complete=False, allow_live_validate_owner=False
            ),
        )
    return records


def _assert_target_layout_paths(
    config: "cli.Config",
    settings: worktreesimage.WorktreesImageSettings,
    records: "list[cli.ActiveRecord]",
    want_direct: bool,
) -> None:
    """Refuse before switching if a post-switch command would refuse.

    Runs the strict record-path assertions against a copy of the
    configuration carrying the target ``mount_at`` (#1183), so a record
    whose path or reserved name only works in the current layout stops
    the switch before any mount moves.
    """

    from wrkslots import cli

    target_at = (
        worktreesimage.MOUNT_AT_WORKTREES_DIR if want_direct else worktreesimage.MOUNT_AT_BINDS
    )
    target_settings = dataclasses.replace(settings, mount_at=target_at)
    target_config = dataclasses.replace(config, worktrees_image=target_settings)
    for record in records:
        try:
            cli._assert_record_paths(target_config, record, require_repository=False)
        except (cli.StateError, cli.Refusal) as exc:
            raise _refuse(
                f"migrate-layout to {'direct' if want_direct else 'binds'} would "
                f"leave slot {record.slot} unusable: {exc}; fix or remove that "
                "slot before switching layout"
            ) from exc


def _write_mount_at(config: "cli.Config", mount_at: str) -> None:
    """Rewrite only ``worktrees_image.mount_at``; caller holds mutation locks."""

    from wrkslots import cli

    raw = cli._read_config(config.config_path)
    section = dict(cli._as_mapping(raw.get("worktrees_image"), "configuration.worktrees_image"))
    section["mount_at"] = mount_at
    updated = dict(raw)
    updated["worktrees_image"] = section
    cli._write_config(config.config_path, updated)


def _layout_unknown_entries(
    root: Path, allowed: set[str], *, what: str
) -> None:
    if not root.is_dir():
        return
    unknown = sorted(
        entry.name for entry in root.iterdir() if entry.name not in allowed
    )
    if unknown:
        raise _refuse(
            f"{what} holds entries that are not recorded slots ({', '.join(unknown)}); "
            "inspect and move or register them before switching layout - the switch "
            "mounts over this directory and would hide them"
        )


def _cmd_wt_migrate_layout(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config, settings = _wt_settings(args)
    want_direct = args.target == "direct"
    if settings.direct == want_direct:
        print(f"worktrees image already uses mount_at: {settings.mount_at}")
        return 0
    if config.worktrees_image_state != worktreesimage.MOUNTED:
        raise _refuse(
            f"worktrees image is {config.worktrees_image_state}; run "
            "'wrkslots worktrees-image mount' and resolve what it reports first"
        )
    with cli._mutation_locks(config, args.wait_lock):
        cli._refuse_partial_state(config)
        state = cli._load_active(config)
        cli._load_archive(config)
        _assert_target_layout_paths(config, settings, list(state.slots), want_direct)
        agents = _layout_census(config, state)
        if want_direct:
            _migrate_layout_to_direct(config, settings, agents)
        else:
            _migrate_layout_to_binds(config, settings, agents)
    fresh = cli._load_config(args.project_root, args.machine)
    fresh_settings = fresh.worktrees_image
    if (
        fresh_settings is None
        or fresh_settings.direct != want_direct
        or fresh.worktrees_image_state != worktreesimage.MOUNTED
    ):
        raise _refuse(
            "layout switched and the configuration rewritten, but reloading it "
            f"reports state={fresh.worktrees_image_state}; inspect "
            "'wrkslots worktrees-image status' before creating slots"
        )
    mode = worktreesimage.quota_mode_at(
        fresh_settings.mount_point(fresh.control, fresh.worktrees),
        fresh_settings.image_file(fresh.root),
    )
    print(
        f"worktrees image now mounts at "
        f"{fresh_settings.mount_point(fresh.control, fresh.worktrees)} "
        f"(mount_at: {fresh_settings.mount_at}, quota={mode}, {len(agents)} slots)"
    )
    return 0


def _migrate_layout_to_direct(
    config: "cli.Config",
    settings: worktreesimage.WorktreesImageSettings,
    agents: "list[cli.ActiveRecord]",
) -> None:
    from wrkslots import cli

    mount_dir = worktreesimage.image_mount_dir(config.control)
    records = worktreesimage.load_bind_records(config.control)
    for record in agents:
        bind = records.get(record.slot)
        if bind is None:
            raise _refuse(
                f"slot {record.slot} is not in the worktrees image (no bind "
                "record); run 'wrkslots migrate' for it, or remove it, first"
            )
        if record.slot == worktreesimage.VALIDATE_SUBDIR:
            raise _refuse(
                "agent slot 'validate' cannot switch to the direct layout: that "
                "top-level entry holds the validation slots there; remove or "
                "rename (recreate) the slot first"
            )
        if not (mount_dir / bind.subvolume).is_dir():
            raise _refuse(
                f"slot {record.slot}: image subvolume is missing: "
                f"{mount_dir / bind.subvolume}"
            )
    stray = sorted(set(records) - {record.slot for record in agents})
    if stray:
        raise _refuse(
            f"binds recorded for slots with no active row ({', '.join(stray)}); "
            "inspect .worktrees-image.json before switching layout"
        )
    _layout_unknown_entries(
        config.worktrees,
        {record.slot for record in agents},
        what=f"slots directory {config.worktrees}",
    )
    _layout_unknown_entries(
        cli._validate_slots_directory(config),
        set(),
        what=f"validation directory {cli._validate_slots_directory(config)}",
    )
    image_file = settings.image_file(config.root)
    direct_settings = dataclasses.replace(
        settings, mount_at=worktreesimage.MOUNT_AT_WORKTREES_DIR
    )
    # Slots whose bind record this switch may have dropped; a rollback
    # puts back only theirs (#2238).
    attempted: list[str] = []
    try:
        for record in agents:
            attempted.append(record.slot)
            worktreesimage.unbind_slot(
                config.control,
                record.slot,
                cli._slot_directory(config, record.slot, record.slot_type),
            )
        for record in agents:
            host_path = cli._slot_directory(config, record.slot, record.slot_type)
            if host_path.is_dir() and not host_path.is_symlink():
                # The empty mount point, plus the stale host original a
                # `migrate` kept beneath the bind (#1149): the subvolume
                # in the image is the slot; the original is reclaimed.
                shutil.rmtree(host_path)
        worktreesimage.unmount_image(mount_dir)
        worktreesimage.mount_image(image_file, config.worktrees, direct_settings)
        worktreesimage.ensure_validate_bind(config.worktrees)
        for record in agents:
            slot_path = cli._slot_directory(config, record.slot, record.slot_type)
            if not worktreesimage.is_subvolume(slot_path):
                raise worktreesimage.WorktreesImageError(
                    f"slot {record.slot} is not a subvolume at {slot_path} after "
                    "mounting the image at the slots directory"
                )
    except (worktreesimage.WorktreesImageError, OSError) as exc:
        try:
            with contextlib.suppress(Exception):
                worktreesimage.unmount_image(config.worktrees)
            # Put back only the records this switch dropped, under the
            # records lock (#2238): a whole-map save of the records read
            # before the switch would drop another slot's concurrent
            # bind or resurrect a record a reclaimer dropped meanwhile.
            worktreesimage.restore_bind_records(
                config.control,
                {slot: records[slot] for slot in attempted if slot in records},
            )
            worktreesimage.ensure_image_mounted(
                config.root, config.control, settings, config.worktrees
            )
            worktreesimage.ensure_binds(
                config.control, mount_dir, config.worktrees, settings
            )
        except Exception as rollback_exc:
            raise _refuse(
                f"migrate-layout failed ({exc}) and re-establishing the bind "
                f"layout also failed ({rollback_exc}); the image and its "
                "subvolumes are intact: inspect the mounts, then run "
                "'wrkslots worktrees-image mount'"
            ) from exc
        raise _refuse(
            f"migrate-layout failed ({exc}); the bind layout was "
            "re-established and the configuration is unchanged"
        ) from exc
    for record in agents:
        _lock_slot_checkouts(config, record.slot, record.slot_type)
    _write_mount_at(config, worktreesimage.MOUNT_AT_WORKTREES_DIR)


def _migrate_layout_to_binds(
    config: "cli.Config",
    settings: worktreesimage.WorktreesImageSettings,
    agents: "list[cli.ActiveRecord]",
) -> None:
    from wrkslots import cli

    for record in agents:
        slot_path = cli._slot_directory(config, record.slot, record.slot_type)
        if not worktreesimage.is_subvolume(slot_path):
            raise _refuse(
                f"slot {record.slot} at {slot_path} is a plain directory inside "
                "the image, not a subvolume; run 'wrkslots migrate' for it first"
            )
    _layout_unknown_entries(
        config.worktrees,
        {record.slot for record in agents}
        | {worktreesimage.VALIDATE_SUBDIR, worktreesimage.EDEN_BACKING_SUBDIR},
        what=f"slots directory {config.worktrees}",
    )
    validate_dir = cli._validate_slots_directory(config)
    if validate_dir.is_dir() and next(validate_dir.iterdir(), None) is not None:
        raise _refuse(
            f"{validate_dir} is not empty; remove its validation slots before "
            "switching to the bind layout"
        )
    image_file = settings.image_file(config.root)
    binds_settings = dataclasses.replace(
        settings, mount_at=worktreesimage.MOUNT_AT_BINDS
    )
    mount_dir = worktreesimage.image_mount_dir(config.control)
    bound: list[str] = []
    try:
        worktreesimage.unmount_image(config.worktrees)
        worktreesimage.ensure_image_mounted(
            config.root, config.control, binds_settings, config.worktrees
        )
        for record in agents:
            worktreesimage.bind_slot(
                config.control,
                mount_dir,
                record.slot,
                cli._slot_directory(config, record.slot, record.slot_type),
            )
            bound.append(record.slot)
    except (worktreesimage.WorktreesImageError, OSError) as exc:
        try:
            for slot in bound:
                with contextlib.suppress(Exception):
                    worktreesimage.unbind_slot(
                        config.control, slot, config.worktrees / slot
                    )
            with contextlib.suppress(Exception):
                worktreesimage.unmount_image(mount_dir)
            worktreesimage.mount_image(image_file, config.worktrees, settings)
        except Exception as rollback_exc:
            raise _refuse(
                f"migrate-layout failed ({exc}) and re-establishing the direct "
                f"layout also failed ({rollback_exc}); the image and its "
                "subvolumes are intact: inspect the mounts, then run "
                "'wrkslots worktrees-image mount'"
            ) from exc
        raise _refuse(
            f"migrate-layout failed ({exc}); the direct layout was "
            "re-established and the configuration is unchanged"
        ) from exc
    for record in agents:
        _lock_slot_checkouts(config, record.slot, record.slot_type)
    _write_mount_at(config, worktreesimage.MOUNT_AT_BINDS)


def _cmd_image_help(args: argparse.Namespace) -> int:
    parser = args.image_parser
    assert isinstance(parser, argparse.ArgumentParser)
    parser.print_help()
    return 0


def _config(
    args: argparse.Namespace, *, mount_images: bool = True, establish_binds: bool = True
) -> "cli.Config":
    from wrkslots import cli

    return cli._load_config(
        args.project_root, args.machine,
        mount_images=mount_images, establish_binds=establish_binds,
    )


def _refuse(message: str) -> "cli.Refusal":
    from wrkslots import cli

    return cli.Refusal(message)


def _load_image(config: "cli.Config", slot_type: str, slot: str) -> slotimage.SlotImage:
    try:
        image = slotimage.load(config.control, slot_type, slot)
    except slotimage.ImageError as exc:
        raise _refuse(str(exc)) from exc
    if image is None:
        raise _refuse(f"{slot_type} slot {slot!r} is not image-backed")
    return image


def _cmd_image_status(args: argparse.Namespace) -> int:
    # Status is read-only (#2061): it must never mount. It reports the
    # observed mount state (not mounted / unknown) instead.
    config = _config(args, mount_images=False)
    try:
        reports = [slotimage.usage(image) for image in slotimage.all_images(config.control)]
    except slotimage.ImageError as exc:
        raise _refuse(str(exc)) from exc
    wt_report = (
        worktreesimage.status_report(config.root, config.worktrees, config.worktrees_image)
        if config.worktrees_image is not None
        else None
    )
    if args.format == "json":
        payload: dict[str, object] = {
            "new_slot_representation": config.slot_representation,
            "images": reports,
        }
        if wt_report is not None:
            payload["worktrees_image"] = wt_report
        print(json.dumps(payload, indent=2))
        return 0
    print(f"new slots: {config.slot_representation}")
    if wt_report is not None:
        print(
            f"worktrees image: {wt_report['state']} at {wt_report['mount_point']} "
            f"(mount_at={wt_report['mount_at']})"
        )
    if not reports:
        print("no image-backed slots")
    for report in reports:
        print(f"{report['slot_type']}/{report['name']} at {report['location']} ({report['phase']})")
        for label in ("slot", "state"):
            entry = report.get(label)
            if not isinstance(entry, dict):
                continue
            print(
                f"  {label:5s} mounted={entry.get('mounted')} backend={entry.get('backend', '-')} "
                f"host={_gib(entry.get('host_allocated_bytes'))} used={_gib(entry.get('used_bytes'))} "
                f"ceiling={_gib(entry.get('ceiling_bytes'))} inodes={entry.get('used_inodes', '-')}"
                + (f" error={entry.get('error')}" if entry.get("error") else "")
            )
    return 0


def _gib(value: object) -> str:
    if not isinstance(value, int):
        return "-"
    return f"{value / GIB:.2f}G"


#: Git's pointer file is one short line; anything larger is not one.
_STRAY_POINTER_LIMIT = 4096


def stray_worktree_pointer(
    config: "cli.Config", record: "cli.ActiveRecord", image: slotimage.SlotImage
) -> tuple[Path, str] | None:
    """``(file, content)`` when an unmounted slot's mount point holds only Git's own pointer.

    ``git worktree repair``, run in the main worktree while a flat image slot
    was unmounted, writes ``.git`` into the empty mount point, which then
    refuses the mount. That file is recognised only when it is exactly Git's
    pointer to this slot's own registration: the mount point holds nothing
    else; ``.git`` is a regular file the user owns, at most 4096 bytes, reading
    ``gitdir: <admin>`` and a newline; ``<admin>`` is a linked-worktree
    directory of the checkout's recorded repository; and ``<admin>/gitdir``
    names exactly this mount point's ``.git``.
    """

    from wrkslots import cli

    location = image.location
    if slotimage.is_mounted(image.slot_image, location) or len(record.checkouts) != 1:
        return None
    try:
        entries = sorted(os.listdir(location))
    except OSError:
        return None
    if entries != [".git"]:
        return None
    pointer = location / ".git"
    try:
        info = os.lstat(pointer)
        if (
            not (info.st_mode & 0o170000 == 0o100000)
            or info.st_uid != os.getuid()
            or info.st_size > _STRAY_POINTER_LIMIT
        ):
            return None
        content = pointer.read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return None
    if not content.startswith("gitdir: ") or not content.endswith("\n") or content.count("\n") != 1:
        return None
    admin = Path(content.removeprefix("gitdir: ").removesuffix("\n"))
    checkout = record.checkouts[0]
    try:
        if cli._stored_path(config, checkout.path, "checkout path") != location:
            return None
        _relative, repository = cli._stored_repository_path(config, checkout.repository)
        common = cli._GitVcs().common_directory(repository)
    except (cli.Refusal, cli.StateError):
        return None
    if not admin.is_absolute() or admin.parent != common / "worktrees" or not admin.is_dir():
        return None
    try:
        registered = (admin / "gitdir").read_text(encoding="utf-8")
    except (OSError, UnicodeError):
        return None
    if registered.rstrip("\n") not in (str(pointer), os.path.realpath(pointer)):
        return None
    return pointer, content


def _clear_stray_pointers(config: "cli.Config", authorized: bool) -> list[str]:
    """Remove exact stray Git pointers (when authorized) and describe each one found."""

    from wrkslots import cli

    notes: list[str] = []
    try:
        state = cli._load_active(config)
    except (cli.Refusal, cli.StateError):
        return notes
    for record in state.slots:
        try:
            image = slotimage.load(config.control, record.slot_type, record.slot)
        except slotimage.ImageError:
            continue
        if image is None or image.phase != "ready":
            continue
        found = stray_worktree_pointer(config, record, image)
        if found is None:
            continue
        pointer, content = found
        if not authorized:
            notes.append(
                f"{record.slot_type}/{record.slot}: its mount point holds only Git's own pointer "
                f"to its worktree registration ({pointer}: {content.strip()!r}); rerun "
                "'wrkslots image mount --coordinator-authorized' to remove it and mount the slot"
            )
            continue
        pointer.unlink()
        cli._fsync_directory(pointer.parent)
        state = cli._replace_record(state, record)
        cli._write_active_state(
            config,
            state,
            action="stray-git-pointer-removed",
            slot=record.slot,
            evidence={
                "generation": record.generation,
                "path": str(pointer),
                "content": content,
                "coordinator_authorized": True,
                "actor": cli._identity_to_obj(cli._read_process_identity(os.getpid())),
                "reason": (
                    "the image was not mounted and its mount point held only Git's own pointer "
                    "to this slot's worktree registration"
                ),
            },
            require_repository=False,
        )
        print(f"removed stray Git pointer {pointer} (recorded in the event log)")
    return notes


def _cmd_image_mount(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config = _config(args)
    with cli._mutation_locks(config, args.wait_lock):
        notes = _clear_stray_pointers(config, bool(getattr(args, "coordinator_authorized", False)))
        try:
            actions, failures = slotimage.ensure_all_mounted(
                config.control,
                remount_discarded=bool(getattr(args, "coordinator_authorized", False)),
            )
        except slotimage.ImageError as exc:
            raise _refuse(str(exc)) from exc
        cli._refresh_owned_mounts(config)
    print("\n".join(actions) if actions else "no image-backed slot needed mounting")
    if failures:
        raise _refuse(
            f"{len(failures)} image-backed slot(s) could not be mounted; every other slot was: "
            + "; ".join([*failures, *notes])
        )
    return 0


def _cmd_image_unmount(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config = _config(args)
    image = _load_image(config, args.slot_type, args.slot)
    with cli._mutation_locks(config, args.wait_lock):
        cli._assert_slot_unused(image.location)
        try:
            residual = [
                *slotimage.unmount(image.state_image, image.state_mount),
                *slotimage.unmount(image.slot_image, image.location),
            ]
        except slotimage.ImageError as exc:
            raise _refuse(str(exc)) from exc
        cli._refresh_owned_mounts(config)
    lingering = [
        (image_file, servers)
        for image_file in (image.slot_image, image.state_image)
        if (servers := slotimage.fuse_servers(image_file))
    ]
    if lingering:
        held = "; ".join(
            f"fuse2fs ({', '.join(map(str, servers))}) still serves {image_file}"
            for image_file, servers in lingering
        )
        raise _refuse(
            f"unmounted {args.slot_type}/{args.slot} on this host, but {held} "
            "for readers that hold it after a lazy detach (#2965 "
            "restore-drill-fuse-teardown). Do not copy or change the image file "
            "until those readers close and the server exits; the next wrkslots "
            "command refuses to remount it until then"
        )
    if residual:
        raise _refuse(
            f"unmounted {args.slot_type}/{args.slot} on this host, but {', '.join(residual)} "
            "still holds its image (a mount in another mount namespace that is still in use). "
            "Do not copy or change the image file until that is released; the next wrkslots "
            "command remounts the slot through the same device"
        )
    print(f"unmounted {args.slot_type}/{args.slot}; the next wrkslots command remounts it")
    return 0


def _cmd_image_detach_orphan(args: argparse.Namespace) -> int:
    # No slot is loaded: the image (and possibly its record) is deleted.
    # The privileged helper verifies the orphan shape before acting.
    try:
        receipt = slotimage.detach_orphan(
            args.device, Path(args.image), Path(args.mount_point)
        )
    except slotimage.ImageError as exc:
        raise _refuse(str(exc)) from exc
    print(receipt)
    return 0


def _cmd_image_trim(args: argparse.Namespace) -> int:
    config = _config(args)
    image = _load_image(config, args.slot_type, args.slot)
    for line in slotimage.trim(image):
        print(line)
    return 0


def _cmd_image_grow(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config = _config(args)
    image = _load_image(config, args.slot_type, args.slot)
    with cli._mutation_locks(config, args.wait_lock):
        try:
            grown = slotimage.grow(image, args.ceiling_gib * GIB)
        except slotimage.ImageError as exc:
            raise _refuse(str(exc)) from exc
    print(f"{args.slot_type}/{args.slot} ceiling is now {grown.ceiling_bytes // GIB} GiB")
    return 0


def _cmd_image_set_default(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config = _config(args)
    # A config-file write, not a registry mutation: the legacy lock
    # alone, exactly as before stage D (callers may hold only a stub
    # config with a path, never a control directory).
    with cli._locked_config(config.config_path, args.wait_lock):
        raw = cli._read_config(config.config_path)
        updated = dict(raw)
        if args.representation == "worktree":
            updated.pop("slot_representation", None)
        else:
            updated["slot_representation"] = args.representation
        cli._write_config(config.config_path, updated)
    print(
        f"new slots will use the {args.representation} representation; "
        "existing slots are unchanged (see `wrkslots image convert`)"
    )
    return 0


def _checkout_paths(config: "cli.Config", record: "cli.ActiveRecord") -> list[tuple[Path, Path, str]]:
    from wrkslots import cli

    rows: list[tuple[Path, Path, str]] = []
    for checkout in record.checkouts:
        if checkout.vcs == "eden":
            # An Eden checkout's repository is its backing repo: judged by
            # the Eden rule create trusts, never the Git sibling rule (#1569).
            repository = cli._eden_backing_repository(checkout.repository)
        else:
            _relative, repository = cli._stored_repository_path(
                config, checkout.repository
            )
        path = cli._stored_path(config, checkout.path, "checkout path")
        rows.append((repository, path, checkout.head))
    return rows


def _verify_checkouts(config: "cli.Config", record: "cli.ActiveRecord") -> None:
    from wrkslots import cli

    if any(checkout.vcs == "eden" for checkout in record.checkouts):
        raise _refuse(
            "image convert does not support Eden checkouts: an Eden mount "
            "is never copied into or out of a slot image; remove the slot "
            "through the ordinary Eden lifecycle instead"
        )
    vcs = cli._GitVcs()
    for repository, path, _head in _checkout_paths(config, record):
        vcs.verify_existing_worktree(repository, path)


def _cmd_image_convert(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config = _config(args)
    with cli._mutation_locks(config, args.wait_lock):
        cli._refuse_partial_state(config)
        state = cli._load_active(config)
        record = cli._find_record(state, args.slot)
        if record.slot_type != args.slot_type:
            raise _refuse(f"slot {args.slot!r} is a {record.slot_type} slot, not {args.slot_type}")
        slot_path = cli._record_slot_directory(config, record)
        # Both directions, before any mutation (#2698): a row recorded
        # under a validation root has no per-slot-image composition,
        # even one an older build left image-backed. A legacy row
        # records no root and converts exactly as before.
        cli._refuse_validate_root_per_slot_image(
            record.slot, cli._record_validate_root(config, record)
        )
        current = cli._slot_representation_of(config, args.slot, args.slot_type)
        if current == args.target:
            print(f"{args.slot_type}/{args.slot} is already {args.target}-backed")
            return 0
        if not slot_path.is_dir() or slot_path.is_symlink():
            raise _refuse(f"slot directory is missing or unsafe: {slot_path}")
        _assert_convert_rename_same_filesystem(config, record, slot_path)
        # Path use, not owner liveness: an idle agent may stay registered and
        # alive; what must not happen is copying files out from under a process
        # that has them open or is working inside the slot.
        cli._assert_slot_unused(slot_path)
        _verify_checkouts(config, record)
        if args.target == "image":
            _convert_to_image(config, record, slot_path, keep_original=args.keep_original)
        else:
            _convert_to_worktree(config, record, slot_path, keep_original=args.keep_original)
        cli._refresh_owned_mounts(config)
        _verify_checkouts(config, record)
    print(f"converted {args.slot_type}/{args.slot} to {args.target} at {slot_path}")
    return 0


def _assert_convert_rename_same_filesystem(
    config: "cli.Config", record: "cli.ActiveRecord", slot_path: Path
) -> None:
    """Refuse a conversion whose closing rename would cross filesystems.

    Both directions rename between the slot's parent and the control
    directory's image tree, and one direction discards the image
    first, so an uncaught ``EXDEV`` there would leave no slot and no
    image. The parents are judged, never the slot itself: an
    image-backed slot is its own mount. A not-yet-created image tree
    is judged by its nearest existing ancestor, where it will be made.
    """

    from wrkslots import cli

    images = slotimage.image_directory(config.control, record.slot_type, record.slot).parent
    while not images.exists() and images.parent != images:
        images = images.parent

    def mount_identity(path: Path) -> tuple[int, int]:
        # Device and mount: a rename crosses neither, and a bind of
        # one filesystem is a second mount with the same device.
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
        try:
            return os.fstat(fd).st_dev, cli._fd_mount_id(fd, str(path))
        finally:
            os.close(fd)

    try:
        same = mount_identity(slot_path.parent) == mount_identity(images)
    except OSError as exc:
        raise _refuse(
            f"image convert cannot inspect the filesystems of {slot_path.parent} "
            f"and {images}: {exc}; the slot is unchanged"
        ) from exc
    if not same:
        raise _refuse(
            f"image convert cannot rename between filesystems: the slot parent "
            f"{slot_path.parent} and the image tree {images} are on different "
            "filesystems; the slot is unchanged"
        )


def _convert_to_image(
    config: "cli.Config", record: "cli.ActiveRecord", slot_path: Path, *, keep_original: bool
) -> None:
    from wrkslots import cli

    staging = slotimage.image_directory(config.control, record.slot_type, record.slot).with_name(
        f".{record.slot}.convert-{secrets.token_hex(4)}"
    )
    image = cli._provision_slot_image(config, record.slot, record.slot_type, staging)
    original = image.directory / "pre-image-original"
    try:
        slotimage.copy_tree(slot_path, image.location)
        cli._assert_slot_unused(slot_path)
    except (slotimage.ImageError, cli.Refusal) as exc:
        slotimage.destroy(image, allow_content=True)
        raise _refuse(f"conversion to image abandoned; the slot is unchanged: {exc}") from exc
    os.rename(slot_path, original)
    try:
        slotimage.relocate(image, slot_path)
    except slotimage.ImageError as exc:
        os.rename(original, slot_path)
        raise _refuse(f"conversion to image failed; the original was restored: {exc}") from exc
    if keep_original:
        print(f"kept the pre-conversion copy at {original}")
    else:
        shutil.rmtree(original)


def _convert_to_worktree(
    config: "cli.Config", record: "cli.ActiveRecord", slot_path: Path, *, keep_original: bool
) -> None:
    image = _load_image(config, record.slot_type, record.slot)
    staging = image.directory.with_name(f".{record.slot}.convert-{secrets.token_hex(4)}")
    staging.mkdir(mode=0o755)
    try:
        slotimage.copy_tree(slot_path, staging)
    except slotimage.ImageError as exc:
        shutil.rmtree(staging)
        raise _refuse(f"conversion to worktree abandoned; the slot is unchanged: {exc}") from exc
    if keep_original:
        kept = image.directory.with_name(f".{record.slot}.pre-worktree-image")
        slotimage.unmount(image.state_image, image.state_mount)
        slotimage.unmount(image.slot_image, image.location)
        lingering = [
            (image_file, servers)
            for image_file in (image.slot_image, image.state_image)
            if (servers := slotimage.fuse_servers(image_file))
        ]
        if lingering:
            # The same quiescence guard destroy/discard apply (#2965):
            # renaming the kept image away and putting the worktree in
            # its place would leave a lingering reader writing to a
            # ghost file system nobody mounts again.
            shutil.rmtree(staging)
            held = "; ".join(
                f"fuse2fs ({', '.join(map(str, servers))}) still serves {image_file}"
                for image_file, servers in lingering
            )
            raise _refuse(
                f"conversion to worktree abandoned; {held} for readers that "
                "hold it after a lazy detach. The slot image is left "
                "unmounted where it was; retry once those readers close"
            )
        os.rename(image.directory, kept)
        print(f"kept the pre-conversion image directory at {kept}")
    else:
        try:
            slotimage.discard_files(image)
        except slotimage.ImageError:
            shutil.rmtree(staging)
            raise
    slotimage.remove_mount_point(slot_path, image.directory.parent)
    os.rename(staging, slot_path)


#: The Git executable and the complete environment of the isolated policy's
#: lookup before the view (:func:`_isolated_common_directory`): nothing comes
#: from PATH or the caller's environment, and no global or system configuration
#: is read.
ISOLATED_GIT_EXECUTABLE = "/usr/bin/git"
ISOLATED_GIT_ENVIRONMENT = {
    "PATH": "/usr/bin:/bin",
    "HOME": "/nonexistent",
    "LC_ALL": "C",
    "GIT_CONFIG_NOSYSTEM": "1",
    "GIT_CONFIG_GLOBAL": "/dev/null",
    "GIT_CONFIG_SYSTEM": "/dev/null",
    "GIT_NO_REPLACE_OBJECTS": "1",
    "GIT_TERMINAL_PROMPT": "0",
    "GIT_OPTIONAL_LOCKS": "0",
}
ISOLATED_GIT_SECONDS = 30.0


def _isolated_common_directory(repository: Path) -> Path:
    """``git rev-parse --git-common-dir`` for the isolated Git configuration policy.

    Runs the fixed :data:`ISOLATED_GIT_EXECUTABLE` (a root-owned regular file no
    group or other user can write; a link is refused) with exactly
    :data:`ISOLATED_GIT_ENVIRONMENT`, bounded by :data:`ISOLATED_GIT_SECONDS`.
    The ordinary lookup keeps its own behaviour.
    """

    import stat
    import subprocess

    try:
        status = os.lstat(ISOLATED_GIT_EXECUTABLE)
    except OSError as exc:
        raise _refuse(f"git-config-policy isolated: cannot inspect {ISOLATED_GIT_EXECUTABLE}: {exc}") from exc
    if not stat.S_ISREG(status.st_mode) or status.st_uid != 0 or status.st_mode & 0o022:
        raise _refuse(
            f"git-config-policy isolated: {ISOLATED_GIT_EXECUTABLE} is not a root-owned regular file "
            "that only root can write; refusing"
        )
    command = [
        ISOLATED_GIT_EXECUTABLE, "--no-replace-objects", "-c", "core.useReplaceRefs=false",
        "-C", str(repository), "rev-parse", "--path-format=absolute", "--git-common-dir",
    ]
    try:
        completed = subprocess.run(
            command, env=dict(ISOLATED_GIT_ENVIRONMENT), text=True, capture_output=True,
            check=False, timeout=ISOLATED_GIT_SECONDS, stdin=subprocess.DEVNULL,
        )
    except subprocess.TimeoutExpired as exc:
        raise _refuse(f"git-config-policy isolated: the Git lookup in {repository} timed out") from exc
    except OSError as exc:
        raise _refuse(f"git-config-policy isolated: cannot execute Git: {exc}") from exc
    if completed.returncode != 0:
        detail = (completed.stderr or completed.stdout).strip()
        raise _refuse(f"Git refused in {repository}: git rev-parse --git-common-dir" + (f": {detail}" if detail else ""))
    lines = completed.stdout.splitlines()
    common = Path(lines[0]).absolute() if len(lines) == 1 else None
    if common is None or common.is_symlink() or not common.is_dir():
        raise _refuse(f"Git reported an unsafe common directory: {completed.stdout.strip()}")
    return common


def _resolved_slot_type(record: "cli.ActiveRecord", slot: str, requested: str | None) -> str:
    """The record's slot type, refusing a different one the caller named (#3132).

    Active slot names are unique across types, so a caller that doesn't
    name a type doesn't leave a guess behind: the one record the name
    finds supplies it. Defaulting to ``agent`` instead refused every
    validate slot a launcher asked about without the option, which is
    every launcher, and the refusal read as the slot's fault. An
    explicit type still has to match, so a caller that means one type
    can't quietly get the other.
    """

    held = record.slot_type
    if requested is not None and held != requested:
        raise _refuse(f"slot {slot!r} is a {held} slot, not {requested}")
    return held


def slot_view(
    config: "cli.Config", slot: str, slot_type: str | None, *, isolated_git: bool = False
) -> sandbox.SlotView:
    """Describe a registered slot for the sandbox, whatever its representation.

    A ``slot_type`` of ``None`` takes the record's own type.
    ``isolated_git`` (the isolated Git configuration policy) finds the Git
    common directories with :func:`_isolated_common_directory` instead of the
    ordinary lookup.
    """

    from wrkslots import cli

    state = cli._load_active(config)
    record = cli._find_record(state, slot)
    slot_type = _resolved_slot_type(record, slot, slot_type)
    _assert_one_eden_checkout(record)
    slot_path = cli._record_slot_directory(config, record)
    try:
        image = slotimage.load(config.control, slot_type, slot)
    except slotimage.ImageError as exc:
        raise _refuse(str(exc)) from exc
    # Representation decides only where the slot's private state lives.
    if image is not None:
        state_directory = image.state_mount
    else:
        state_directory = config.control / "slot-state" / slot_type / slot
    vcs = cli._GitVcs()
    common_directory = _isolated_common_directory if isolated_git else vcs.common_directory
    git_directories: list[Path] = []
    eden_checkout: Path | None = None
    eden_backing: Path | None = None
    for checkout, (repository, path, _head) in zip(
        record.checkouts, _checkout_paths(config, record), strict=True
    ):
        if checkout.vcs == "eden":
            # No Git directory to bind: the box binds the slot itself
            # (<slot>/.eden-state, whose socket reaches the per-slot
            # daemon outside the box) and the checkout at its recorded
            # mount path (outside the slot since #1730). The backing
            # repo is deliberately not bound (#1569).
            eden_checkout = path
            eden_backing = repository
            continue
        common = common_directory(path if path.exists() else repository)
        if common not in git_directories:
            git_directories.append(common)
    build_cache_root = cli._slot_build_cache_root(config, slot)
    kache_store = None
    if build_cache_root is not None:
        cli._assert_kache_mode(config, slot)
        (build_cache_root / "cargo").mkdir(parents=True, exist_ok=True)
        kache_store = cli._active_kache_store(config)
    return sandbox.SlotView(
        slot=slot,
        slot_type=slot_type,
        slot_path=slot_path,
        state_directory=state_directory,
        git_directories=tuple(git_directories),
        control_directory=config.control,
        representation="image" if image is not None else "worktree",
        project_root=config.root,
        build_cache_root=build_cache_root,
        kache=kache_store is not None,
        kache_wrapper=cli._kache_wrapper(),
        kache_store=kache_store,
        # The kache client writes the shared store and reaches its
        # daemon socket under <store>/run (#2946), so an active store
        # is a writable root beside the slot's own cache root.
        writable=(
            (build_cache_root,)
            + ((kache_store,) if kache_store is not None else ())
            if build_cache_root is not None
            else ()
        ),
        eden_checkout=eden_checkout,
        eden_backing=eden_backing,
        eden_hidden=_other_eden_state_dirs(config, slot_path) if eden_checkout is not None else (),
    )


def _other_eden_state_dirs(config: "cli.Config", own_slot_path: Path) -> tuple[Path, ...]:
    """Every other slot's ``.eden-state`` directory under the slot roots."""

    from wrkslots import cli

    found: list[Path] = []
    for root in (config.worktrees, *cli._validate_bases(config)):
        try:
            siblings = sorted(root.iterdir())
        except OSError:
            continue
        for sibling in siblings:
            state = sibling / ".eden-state"
            if sibling != own_slot_path and state.is_dir() and state not in found:
                found.append(state)
    return tuple(found)


def _project_git_directories(config: "cli.Config", state: "cli.ActiveState") -> list[Path]:
    """Git common directories a coordinator commits into or creates slots from.

    The project root's own repository (with its modules/ and worktrees/), every
    repository directly below the project root, and every repository an active
    slot's checkouts belong to.
    """

    from wrkslots import cli

    vcs = cli._GitVcs()
    found: list[Path] = []

    def add(repository: Path) -> None:
        try:
            common = vcs.common_directory(repository)
        except (cli.Refusal, cli.StateError, OSError):
            return
        if common not in found:
            found.append(common)

    managed = cli._managed_worktrees_root(config)
    if (config.root / ".git").exists():
        add(config.root)
    try:
        children = sorted(config.root.iterdir())
    except OSError:
        children = []
    for child in children:
        if child in (managed, config.control) or child.is_symlink() or not child.is_dir():
            continue
        if (child / ".git").exists():
            add(child)
    for record in state.slots:
        for checkout, (repository, path, _head) in zip(
            record.checkouts, _checkout_paths(config, record), strict=True
        ):
            if checkout.vcs == "eden":
                continue
            add(path if path.exists() else repository)
    return found


def box_view(config: "cli.Config", name: str, scope: str) -> sandbox.SlotView:
    """Describe a coordinator box: no slot; the registry and slots (or the project) writable."""

    from wrkslots import cli

    cli._validate_name(name, "box name")
    if scope not in sandbox.COORDINATOR_SCOPES:
        raise _refuse(f"--writable must be one of {', '.join(sandbox.COORDINATOR_SCOPES)}")
    state = cli._load_active(config)
    managed = cli._managed_worktrees_root(config)
    # Both validation bases (#2698): writable already covered the legacy
    # root through the managed root, but its mounts must propagate too.
    roots = (config.worktrees, *cli._validate_bases(config))
    if scope == "project":
        primary = config.root
        # The configured validation root lives outside the project
        # (#2698): the wider scope must write at least what slots can.
        # The legacy root is already covered by the project root.
        writable = [config.root] + (
            [config.validate_root] if config.validate_root is not None else []
        )
    else:
        primary = managed
        writable = [managed, config.control, *roots]
    for directory in _project_git_directories(config, state):
        writable.append(directory)
    # Image slots are mounted at the slot directories, their state images under
    # the control directory: those are the mounts the box must see arrive.
    propagate = [config.control, *roots]
    # A root below another writable root is already writable: one bind each.
    unique = [
        path
        for index, path in enumerate(writable)
        if path not in writable[:index] and not any(other in path.parents for other in writable)
    ]
    return sandbox.SlotView(
        slot=name,
        slot_type="box",
        slot_path=primary,
        state_directory=config.control / "box-state" / name,
        git_directories=(),
        control_directory=config.control,
        representation=scope,
        project_root=config.root,
        coordinator=True,
        writable=tuple(path for path in unique if path != primary),
        propagate=tuple(dict.fromkeys(propagate)),
    )


def _agent_registry(view: sandbox.SlotView, cwd: Path, *, create: bool = True) -> sandbox.SlotView:
    """Make ``cwd/.agentctl`` (agentctl's default registry) writable when it lies in the project."""

    registry = cwd / ".agentctl"
    root = view.project_root
    if root is None or not (registry == root / ".agentctl" or root in registry.parents):
        return view
    covered = [view.slot_path, *view.writable]
    if any(registry == path or path in registry.parents for path in covered):
        return view
    if registry.is_symlink():
        raise _refuse(f"the agent registry {registry} is a symbolic link; remove it or use a real directory")
    if not registry.exists():
        if not create:
            return dataclasses.replace(view, writable=(*view.writable, registry))
        registry.mkdir(mode=0o700)
    if registry.is_symlink() or not registry.is_dir():
        raise _refuse(f"the agent registry {registry} is not a real directory")
    return dataclasses.replace(view, writable=(*view.writable, registry))


def _cmd_box(args: argparse.Namespace) -> int:
    config = _config(args)
    try:
        settings = _override_settings(config.sandbox_settings, args)
        view = box_view(config, args.name, settings.coordinator_writable)
        cwd = Path(args.cwd).absolute() if args.cwd else config.root
        if not cwd.is_dir():
            raise _refuse(f"--cwd {cwd} is not a directory")
        _assert_reservation_box_cwd(config, cwd)
        if settings.isolation != "cgroup":
            view = _agent_registry(view, cwd, create=not args.print_only)
        command = list(args.command)
        if not command:
            command = [os.environ.get("SHELL", "/bin/sh")]
        return sandbox.run(view, settings, command, cwd=cwd, print_only=args.print_only)
    except sandbox.SandboxError as exc:
        raise _refuse(str(exc)) from exc


def _assert_reservation_launch(config: object, slot: str, slot_type: str) -> None:
    """Refuse launching a reservation slot whose image identity fails (#2814).

    Slots with no reservation bind record pass untouched. The check
    runs at the two launch entries (``run`` and ``shell-command``,
    the latter being what ``agentctl start --slot`` asks for), so a
    pane can never start in an unmounted reservation slot path.
    """

    from wrkslots import cli

    settings = getattr(config, "reservation_image", None)
    if settings is None and not os.path.lexists(
        worktreesimage.record_path(config.control, reservation=True)  # type: ignore[attr-defined]
    ):
        return
    slot_path = cli._slot_directory(config, slot, slot_type)  # type: ignore[arg-type]
    try:
        worktreesimage.assert_reservation_launch_ok(
            config.control, slot, slot_path, settings, config.root  # type: ignore[attr-defined]
        )
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc


def _assert_reservation_box_cwd(config: object, cwd: Path) -> None:
    """Refuse a coordinator box landing in an unproven reservation slot."""

    from wrkslots import cli

    settings = getattr(config, "reservation_image", None)
    if settings is None and not os.path.lexists(
        worktreesimage.record_path(config.control, reservation=True)  # type: ignore[attr-defined]
    ):
        return
    try:
        worktreesimage.assert_reservation_box_cwd_ok(
            config.control,  # type: ignore[attr-defined]
            cwd,
            settings,
            config.root,  # type: ignore[attr-defined]
            (config.worktrees, *cli._validate_bases(config)),  # type: ignore[attr-defined,arg-type]
        )
    except worktreesimage.WorktreesImageError as exc:
        raise _refuse(str(exc)) from exc


def _cmd_run(args: argparse.Namespace) -> int:
    config = _config(args)
    git_config_policy: str | None = getattr(args, "git_config_policy", None)
    view = slot_view(config, args.slot, args.slot_type, isolated_git=git_config_policy == "isolated")
    if getattr(args, "checkout_alias", None) is not None:
        view = dataclasses.replace(view, checkout_alias=Path(args.checkout_alias))
    deadline_ns: int | None = getattr(args, "deadline_monotonic_ns", None)
    output_format: str | None = getattr(args, "format", None)
    try:
        settings = _override_settings(config.sandbox_settings, args)
        in_scope: str | None = getattr(args, "in_scope", None)
        expect_slices: str | None = getattr(args, "expect_slices", None)
        expect_writable: str | None = getattr(args, "expect_writable", None)
        expect_masks: str | None = getattr(args, "expect_masks", None)
        closed_set = bool(getattr(args, "closed_set", False))
        # Before --place-only too: a placement printed for an
        # unmounted reservation slot invites an external launch. The
        # view carries the type the record supplied (#3132), so an
        # omitted --slot-type judges the slot that stands.
        _assert_reservation_launch(config, args.slot, view.slot_type)
        if getattr(args, "place_only", False):
            for option, given in (
                ("--in-scope", in_scope is not None),
                ("--expect-slices", expect_slices is not None),
                ("--expect-writable", expect_writable is not None),
                ("--git-config-policy", git_config_policy is not None),
                ("--expect-masks", expect_masks is not None),
                ("--closed-set", closed_set),
                ("--require-in-place", bool(getattr(args, "require_in_place", False))),
            ):
                if given:
                    raise _refuse(f"--place-only runs nothing and takes no {option}")
            return _place_only(args, view, settings, deadline_ns, output_format or "human")
        if output_format is not None:
            raise _refuse("--format applies only with --place-only")
        if in_scope is not None or expect_slices is not None:
            if getattr(args, "require_in_place", False):
                raise _refuse(
                    "--require-in-place doesn't apply with --in-scope: that entry creates no "
                    "scope, since the caller already stands in its own, so there's no "
                    "`systemd-run --scope` fallback to refuse"
                )
            return _in_scope(args, view, settings, in_scope, expect_slices, closed_set, deadline_ns)
        if expect_writable is not None:
            raise _refuse("--expect-writable applies only with --in-scope")
        for option, given in (
            ("--git-config-policy", git_config_policy is not None),
            ("--expect-masks", expect_masks is not None),
        ):
            if given:
                raise _refuse(f"{option} applies only with --in-scope")
        for option, given in (
            ("--deadline-monotonic-ns", deadline_ns is not None),
            ("--closed-set", closed_set),
        ):
            if given:
                raise _refuse(f"{option} applies only with --place-only or --in-scope")
        command = list(args.command)
        if not command:
            command = [os.environ.get("SHELL", "/bin/sh")]
        return sandbox.run(
            view,
            settings,
            command,
            cwd=Path(args.cwd).absolute() if args.cwd else None,
            print_only=args.print_only,
            require_in_place=bool(getattr(args, "require_in_place", False)),
        )
    except sandbox.SandboxError as exc:
        raise _refuse(str(exc)) from exc


def _place_only(
    args: argparse.Namespace,
    view: sandbox.SlotView,
    settings: sandbox.SandboxSettings,
    deadline_ns: int | None,
    output_format: str,
) -> int:
    """``run --place-only``: apply the slot's slice limits and print the names; run nothing."""

    import sys

    for option, given in (
        ("COMMAND", bool(args.command)),
        ("--print", bool(args.print_only)),
        ("--cwd", args.cwd is not None),
    ):
        if given:
            raise _refuse(f"--place-only runs nothing and takes no {option}")
    placement, applied = sandbox.place_only(view, settings.limits, deadline_ns=deadline_ns)
    for line in applied:
        print(f"wrkslots run: limits {line}", file=sys.stderr)
    if output_format == "json":
        print(json.dumps(placement.to_obj(), sort_keys=True))
    else:
        print(f"enclosing: {placement.enclosing or '-'}")
        print(f"all_slots: {placement.all_slots}")
        print(f"slot: {placement.slot}")
    return 0


def _expected_slices(text: str) -> sandbox.SlicePlacement:
    try:
        loaded: object = json.loads(text)
    except ValueError as exc:
        raise _refuse(f"--expect-slices must be the JSON object --place-only printed: {exc}") from exc
    keys = {"enclosing", "all_slots", "slot"}
    if not isinstance(loaded, dict) or set(loaded) != keys:
        raise _refuse("--expect-slices must be an object with exactly enclosing, all_slots and slot")
    enclosing, all_slots, slot = loaded["enclosing"], loaded["all_slots"], loaded["slot"]
    if not (enclosing is None or (isinstance(enclosing, str) and enclosing)):
        raise _refuse("--expect-slices enclosing must be a slice name or null")
    if not (isinstance(all_slots, str) and all_slots and isinstance(slot, str) and slot):
        raise _refuse("--expect-slices all_slots and slot must be slice names")
    return sandbox.SlicePlacement(enclosing=enclosing, all_slots=all_slots, slot=slot)


def _expected_writable(text: str | None) -> dict[str, object] | None:
    if text is None:
        return None
    try:
        loaded: object = json.loads(text)
    except ValueError as exc:
        raise _refuse(f"--expect-writable must be the JSON object --print reported as writable: {exc}") from exc
    if not isinstance(loaded, dict):
        raise _refuse("--expect-writable must be the JSON object --print reported as writable")
    return {str(key): value for key, value in loaded.items()}


def _expected_masks(text: str | None) -> dict[str, object] | None:
    if text is None:
        return None
    try:
        loaded: object = json.loads(text)
    except ValueError as exc:
        raise _refuse(f"--expect-masks must be the JSON object --print reported as masks: {exc}") from exc
    if not isinstance(loaded, dict):
        raise _refuse("--expect-masks must be the JSON object --print reported as masks")
    return {str(key): value for key, value in loaded.items()}


def _in_scope(
    args: argparse.Namespace,
    view: sandbox.SlotView,
    settings: sandbox.SandboxSettings,
    unit: str | None,
    expect_slices: str | None,
    closed_set: bool,
    deadline_ns: int | None,
) -> int:
    """``run --in-scope``: enter the slot's box from inside the caller's own scope."""

    if unit is None or expect_slices is None:
        raise _refuse("--in-scope and --expect-slices are given together")
    if closed_set and args.no_protect_system:
        raise _refuse("--closed-set refuses --no-protect-system: every other mount must stay read-only")
    expected = _expected_slices(expect_slices)
    expected_writable = _expected_writable(getattr(args, "expect_writable", None))
    expected_masks = _expected_masks(getattr(args, "expect_masks", None))
    git_config_policy = getattr(args, "git_config_policy", None) or "inherit"
    command = list(args.command)
    cwd = Path(args.cwd).absolute() if args.cwd else None
    if args.print_only:
        plan = sandbox.in_scope_plan(
            view,
            settings,
            command,
            unit=unit,
            expected=expected,
            cwd=cwd,
            slot_writable=not closed_set,
            deadline_ns=deadline_ns,
            expected_writable=expected_writable,
            git_config_policy=git_config_policy,
            expected_masks=expected_masks,
        )
        print(json.dumps(plan, indent=2, sort_keys=True))
        return 0
    sandbox.enter_in_place(
        view,
        settings,
        command,
        unit=unit,
        expected=expected,
        cwd=cwd,
        slot_writable=not closed_set,
        deadline_ns=deadline_ns,
        expected_writable=expected_writable,
        git_config_policy=git_config_policy,
        expected_masks=expected_masks,
    )
    raise AssertionError("enter_in_place returns only by raising")


def _cmd_sandbox_help(args: argparse.Namespace) -> int:
    parser = args.sandbox_parser
    assert isinstance(parser, argparse.ArgumentParser)
    parser.print_help()
    return 0


def _cmd_sandbox_show(args: argparse.Namespace) -> int:
    config = _config(args)
    print(json.dumps(sandbox.settings_to_obj(config.sandbox_settings), indent=2))
    return 0


def _cmd_sandbox_write_defaults(args: argparse.Namespace) -> int:
    from wrkslots import cli

    config = _config(args)
    # As in _cmd_image_set_default: a config-file write under the
    # legacy lock alone.
    with cli._locked_config(config.config_path, args.wait_lock):
        raw = cli._read_config(config.config_path)
        existing = raw.get("sandbox", {})
        if not isinstance(existing, dict):
            raise _refuse("configuration.sandbox must be an object")
        try:
            merged, added = sandbox.merge_defaults(existing)
        except sandbox.SandboxError as exc:
            raise _refuse(str(exc)) from exc
        if added:
            updated = dict(raw)
            updated["sandbox"] = merged
            cli._write_config(config.config_path, updated)
    if added:
        print(f"added to configuration.sandbox in {config.config_path}: {', '.join(added)}")
    else:
        print(f"configuration.sandbox in {config.config_path} already has every key")
    return 0


def _assert_one_eden_checkout(record: object) -> None:
    """One Eden checkout, alone (#3195): the view keeps one mount, so a
    second or a mix would silently lose a checkout rather than refuse."""

    eden = [c for c in record.checkouts if c.vcs == "eden"]  # type: ignore[attr-defined]
    if eden and len(record.checkouts) != 1:  # type: ignore[attr-defined]
        raise _refuse(
            "an Eden slot with one checkout is what a launch supports; this slot holds "
            f"{len(record.checkouts)} checkouts, so no one of them is the landing directory"  # type: ignore[attr-defined]
        )


def _shell_launch(config: object, record: object, isolation: str, alias: str | None) -> tuple[Path, Path | None, Path]:
    """Where a slot pane lands: (slot_path, Eden checkout, cwd) (#3195).

    Wrkslots owns the record that says where the mount is, so it decides
    the cwd rather than agentctl guessing from the slot directory. A Git
    slot lands in the slot, an Eden slot in its mount, and an Eden slot
    with an alias at the alias. Several Eden checkouts, or a mix, refuse:
    picking one would be a guess dressed as a default. Root stays
    printable here, because the Rust agentctl may coerce a
    write-sandbox root launch to userns after this call -- Python
    doesn't implement that key and refuses it -- and each edition
    refuses the rest itself.
    """

    from wrkslots import cli

    slot_path = cli._record_slot_directory(config, record)  # type: ignore[arg-type]
    _assert_one_eden_checkout(record)
    eden = [c for c in record.checkouts if c.vcs == "eden"]  # type: ignore[attr-defined]
    checkout = None
    if eden:
        checkout = cli._stored_path(config, eden[0].path, "checkout path")  # type: ignore[arg-type]
    bound = None
    if alias is not None:
        # The alias is judged against the masks the printed run will
        # apply, so the view here carries exactly what spec_masks reads,
        # derived the way slot_view derives it: the control directory,
        # the checkout, its backing store and other slots' Eden state.
        # The whole view stays the printed run's job (build cache, Git
        # directories, image state); none of it reaches a mask.
        view = sandbox.SlotView(
            slot=record.slot,  # type: ignore[attr-defined]
            slot_type=record.slot_type,  # type: ignore[attr-defined]
            slot_path=slot_path,
            state_directory=config.control / "slot-state" / record.slot_type / record.slot,  # type: ignore[attr-defined]
            git_directories=(),
            control_directory=config.control,  # type: ignore[attr-defined]
            representation="shell-command",
            eden_checkout=checkout,
            eden_backing=cli._eden_backing_repository(eden[0].repository) if eden else None,
            eden_hidden=_other_eden_state_dirs(config, slot_path) if eden else (),  # type: ignore[arg-type]
            checkout_alias=Path(alias),
        )
        settings = dataclasses.replace(config.sandbox_settings, isolation=isolation)  # type: ignore[attr-defined]
        home = Path(os.environ.get("HOME", str(Path.home())))
        try:
            bound = sandbox.preflight_checkout_alias(view, settings, home)
        except sandbox.SandboxError as exc:
            raise _refuse(str(exc)) from exc
    cwd = bound[1] if bound is not None else (checkout if checkout is not None else slot_path)
    return slot_path, checkout, cwd


def _cmd_shell_command(args: argparse.Namespace) -> int:
    import shlex
    import sys

    from wrkslots import cli

    config = _config(args)
    command = list(args.command)
    if args.box and getattr(args, "checkout_alias", None) is not None:
        raise _refuse("shell-command --checkout-alias applies to a slot's box, not --box")
    if args.box and args.slot_type is not None:
        raise _refuse("shell-command --slot-type applies to a slot's box, not --box")
    if args.box and getattr(args, "require_in_place", False):
        raise _refuse("shell-command --require-in-place applies to a slot's box, not --box")
    if args.box:
        if args.slot is not None:
            # With --box there is no SLOT: argparse hands the first word after -- to it.
            # A word before -- is a mistaken SLOT, not a program to run boxed.
            raw = list(getattr(args, "raw_arguments", []) or [])
            after = raw[raw.index("--") + 1 :] if "--" in raw else []
            if not after or after[0] != args.slot:
                raise _refuse(
                    f"shell-command --box takes no SLOT ({args.slot!r}); put a program to run "
                    "boxed after a literal --"
                )
            command = [args.slot, *command]
        cli._validate_name(args.name, "box name")
        _assert_reservation_box_cwd(
            config, Path(args.cwd).absolute() if args.cwd else config.root
        )
    else:
        if args.slot is None:
            raise _refuse("shell-command needs a SLOT, or --box for a coordinator box")
        state = cli._load_active(config)
        record = cli._find_record(state, args.slot)
        # The record supplies the type a launcher didn't name (#3132);
        # the reply and the printed run line then carry it explicitly,
        # so what a launcher may bind is its judgement to make from
        # evidence rather than from a mismatch it never asked for.
        slot_type = _resolved_slot_type(record, args.slot, args.slot_type)
        _assert_reservation_launch(config, args.slot, slot_type)
        shell_isolation = args.isolation or config.sandbox_settings.isolation
        slot_path, eden_checkout, slot_cwd = _shell_launch(
            config, record, shell_isolation, getattr(args, "checkout_alias", None)
        )
    if not sandbox.scope_in_place_available():
        # The line must keep the pane's process ID (a multiplexer checks it); the
        # fallback that `wrkslots run` uses without D-Bus cannot.
        raise _refuse(
            "shell-command needs the systemd user manager's D-Bus API (busctl --user) so the "
            "boxed shell keeps the pane's process ID; it is unavailable here"
        )
    shell = args.shell or os.environ.get("SHELL") or "/bin/bash"
    # The real interpreter (a wrapper script that forks would change the PID)
    # running the entry script in isolated mode: nothing is added to the
    # environment the boxed shell inherits (no PYTHONPATH). The words are
    # built once and the line is rendered from them, so the argv a caller
    # spawns and the line a pane types can't drift. argv carries no leading
    # "exec": that's the shell's builtin, not a program, and spawning argv
    # directly is what the field is for (#3328).
    argv = [
        os.path.realpath(sys.executable),
        "-I",
        str(Path(__file__).resolve().with_name("__main__.py")),
        "--project-root",
        str(config.root),
    ]
    if args.box:
        cwd = Path(args.cwd).absolute() if args.cwd else config.root
        argv += ["box", "--name", args.name, "--cwd", str(cwd)]
        if args.writable is not None:
            argv += ["--writable", args.writable]
    else:
        argv += ["run", args.slot, "--slot-type", slot_type, "--cwd", str(slot_cwd)]
    if getattr(args, "checkout_alias", None) is not None:
        argv += ["--checkout-alias", args.checkout_alias]
    if args.isolation is not None:
        argv += ["--isolation", args.isolation]
    # Passed through only when asked, so a caller that asks for nothing
    # new gets the line it always got, byte for byte.
    if getattr(args, "require_in_place", False):
        argv.append("--require-in-place")
    for path in getattr(args, "read_write", None) or ():
        argv += ["--read-write", path]
    if command:
        # A command given after -- replaces the interactive shell: the pane then
        # runs that program boxed, and closes when it exits. It stays last,
        # behind the one separator, so a caller spawning argv can append its
        # own launch arguments after it and `run` still hands them to COMMAND.
        argv += ["--", *command]
    else:
        argv += ["--", os.path.realpath(shutil.which(shell) or shell), "-i"]
    line = "exec " + " ".join(shlex.quote(part) for part in argv)
    if args.format == "json":
        isolation = args.isolation or config.sandbox_settings.isolation
        if args.box:
            # slot_path is where the pane lands: the box's working directory.
            payload = {"command": line, "argv": argv, "slot_path": str(cwd), "isolation": isolation, "box": args.name}
        else:
            payload = {"command": line, "argv": argv, "slot_path": str(slot_path), "slot_type": slot_type, "isolation": isolation, "cwd": str(slot_cwd)}
            if eden_checkout is not None:
                payload["checkout"] = {"kind": "eden", "path": str(eden_checkout)}
                payload["checkout_alias"] = getattr(args, "checkout_alias", None)
        print(json.dumps(payload))
    else:
        print(line)
    return 0


def _cmd_limits(args: argparse.Namespace) -> int:
    import subprocess

    unit = f"user-{os.getuid()}.slice"
    keys = ("MemoryMax", "MemorySwapMax", "CPUQuotaPerSecUSec")
    if args.action in ("apply", "clear"):
        if args.action == "apply":
            for label, value in (("--memory-fraction", args.memory_fraction), ("--cpu-fraction", args.cpu_fraction)):
                if not 0 < value <= 1:
                    raise _refuse(f"{label} must be greater than 0 and at most 1")
            memory = int(os.sysconf("SC_PHYS_PAGES") * os.sysconf("SC_PAGE_SIZE") * args.memory_fraction)
            cpu = max(1, int((os.cpu_count() or 1) * 100 * args.cpu_fraction))
            properties = [f"MemoryMax={memory}", "MemorySwapMax=0", f"CPUQuota={cpu}%"]
        else:
            properties = ["MemoryMax=infinity", "MemorySwapMax=infinity", "CPUQuota="]
        limits_argv = ["sudo", "-n", "systemctl", "set-property", "--runtime", unit, *properties]
        refused = privexec.refusal(limits_argv, "imagecmd.limits")  # #2685
        if refused is not None:
            raise _refuse(refused)
        result = subprocess.run(
            limits_argv,
            capture_output=True,
            text=True,
            check=False,
        )
        if result.returncode != 0:
            raise _refuse(f"cannot set {unit} limits (needs sudo -n): {result.stderr.strip()}")
    shown = subprocess.run(
        ["systemctl", "show", unit, *(f"--property={key}" for key in keys)],
        capture_output=True,
        text=True,
        check=False,
    )
    print(f"{unit}:")
    for line in shown.stdout.splitlines():
        print(f"  {line}")
    return 0 if shown.returncode == 0 else 1


def _override_settings(settings: sandbox.SandboxSettings, args: argparse.Namespace) -> sandbox.SandboxSettings:
    """Apply per-run options on top of the configured settings, then re-validate."""

    merged = sandbox.settings_to_obj(settings)
    if getattr(args, "closed_set", False):
        # A closed set: the per-run options are the whole list, not additions.
        for key in ("home_shared", "home_private", "outputs", "read_write"):
            merged[key] = []
    if getattr(args, "writable", None) is not None:
        merged["coordinator_writable"] = args.writable
    if args.isolation is not None:
        merged["isolation"] = args.isolation
    if args.home is not None:
        merged["home"] = args.home
    for option, key in (
        ("home_shared", "home_shared"),
        ("home_private", "home_private"),
        ("home_private_file", "home_private_files"),
        ("home_hidden", "home_hidden"),
        ("home_expose", "home_expose"),
        ("output", "outputs"),
        ("read_write", "read_write"),
    ):
        extra = getattr(args, option)
        if extra:
            current = merged[key]
            assert isinstance(current, list)
            merged[key] = [*current, *extra]
    if args.env:
        env = merged["env"]
        assert isinstance(env, dict)
        for item in args.env:
            name, separator, value = item.partition("=")
            if not separator:
                raise sandbox.SandboxError(f"--env needs NAME=VALUE, not {item!r}")
            env[name] = value
    if args.tmp_size is not None:
        merged["tmp_size"] = args.tmp_size
    if args.no_protect_system:
        merged["protect_system"] = False
    limits = merged["limits"]
    assert isinstance(limits, dict)
    for option in ("memory_max", "memory_high", "cpu_quota"):
        value = getattr(args, option)
        if value is not None:
            limits[option] = sandbox.validate_limit(value, "--" + option.replace("_", "-"))
    if args.tasks_max is not None:
        limits["tasks_max"] = args.tasks_max
    return sandbox.settings_from_obj(merged)
