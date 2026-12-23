# agent-scratch user guide

`agent-scratch` gives disk-bound agent work a lifetime. Each reservation
is one btrfs subvolume in a dedicated image. It has a purpose, a named
owner, a lane, a one-paragraph README, a time to live, and a qgroup quota.
A reaper warns the owner before the deadline and deletes expired
reservations only when the rules below all hold.

Install the command with `python3 -m pip install agent-scratch`. Python
3.10 or newer, btrfs tools, sudo, and `agentctl` for warnings are
required, plus a human-installed root helper and configuration. Run
`agent-scratch init --print-install` for the exact install text. It pins
a 3.10-or-later interpreter by full path (`/usr/local/bin/python3` by
default, `--python` to name another) in the helper and CLI shebangs,
because bare `python3` may be older; copies the package with `cp -rL`
and a no-link check, because its documents are links out of the package;
and names the root-owned `/usr/local/bin/agent-scratch` CLI file. This
tool installs no helper, sudoers entry, configuration, mount, or timer.
Those are human acts.

## Shape and boundary

The image top level is root-owned and is the only registry. Each
reservation root is root-owned and read-only to the served user. It holds
`reservation.json`, the authority, and a rendered `README.md`. Callers
write only in `work/`, whose path `create` prints. Never construct a
path by hand, and never parse the README as authority.

This is an accident and authority boundary for cooperative agents. It is
not containment of a hostile process. A served user with unrestricted
passwordless sudo can bypass the helper entirely. Ordinary writes to the
image root or a reservation root fail, and every tool mutation goes
through one checking root helper. The helper reads paths, budget, caps,
and the served uid only from root-owned configuration at
`/etc/agent-scratch/config.json`, opened without following a link, with
every parent directory root-owned. The mount is one direct child of
`/mnt`, the image is outside system trees under a root-owned chain, and
the helper refuses its own code if that file or chain is not root-owned.
It checks `SUDO_UID`, the btrfs mount and filesystem UUID, direct-child
slugs, metadata, UUID, and subvolume root. Its own clock decides expiry;
requests carry no client clock or claimed human, and unknown fields
refuse. No operation takes a general path, a command, or a shell string.

Sudoers has two entries for the one helper. No argument is `NOPASSWD`,
for ordinary operations, and refuses force and init. The pinned `force`
argument is `PASSWD`, with the timestamp timeout at zero, and serves
force-delete and init only. Every mutation, and every validated
operation refused only for its mode, holds a root flock beside the
configuration and appends attempt and outcome, including any force
reason, to the root audit log there. Unknown operations and wrong
fields have no validated operation to name and refuse unaudited. The
client's state-directory audit is a report copy, never the authority.

## Numbers

The default TTL is 3d and the default quota is 16GiB. One grant allows
4h to 30d and 64MiB to 128GiB. Bare numbers refuse. Admission has no
overcommit: valid quotas at face value, plus referenced bytes for
problem entries, plus the new quota must fit the smaller of the
configured budget and the size `statvfs` reports for the filesystem.
Unknown problem bytes refuse creation rather than count as zero.
Metadata is at most 64KiB, with at most 256 renewals and one stamp per
warning threshold. Renewal and stamp writers round-trip the strict
reader before writing, so a record that would read back unreadable is
refused instead.

Two cumulative caps also apply. Quotas in one lane sum to at most the
configured lane cap, 128GiB in the printed configuration. One
reservation may live at most the configured lifetime, 90 days in the
printed configuration, counting from creation through every renewal.
Configuration can lower these values within compiled limits. Confirm
both cumulative defaults against real disk use before enablement; they
are policy values in configuration, not kernel facts.

Quota means the btrfs simple-quota qgroup referenced limit the helper
sets, after compression. It is not apparent bytes or exclusive bytes.
`list` calls the measured field `qgroup_bytes` and reports null when it
cannot be read, never zero. Simple quotas are enabled during
`init --apply`, before the first reservation. Full qgroups are not
selectable: `quota_mode` must be `simple`.

Treat the bound itself as unproven until the gated root proof below
passes on the installed kernel and image, in that configured simple
mode. In particular, do not claim that a nested subvolume, a
snapshot taken with the original, or a reflink from a neighbour stays
within quota. The served user may be able to make all three inside
`work/`, and simple-quota accounting was not shown here to charge them
to the reservation. The proof tries each as the served uid and fails
enablement if one escapes. A pass claims only those tried cases on
that kernel and filesystem, not every sharing path; a kernel, btrfs
tools, or quota-mode change needs the proof again. Admission no
overcommit above is arithmetic on configured quotas, not proof that
actual bytes stay within them.

## Commands

```sh
agent-scratch create build-a --purpose 'build cache' --owner agent-a \
  --lane lane-a --readme 'Disposable cache for one build.' --ttl 3d --quota 16GiB
agent-scratch list --json
agent-scratch renew build-a --ttl 3d --reason 'build still running'
agent-scratch release build-a          # report only
agent-scratch release build-a --yes
agent-scratch reap                      # dry run
agent-scratch reap --apply
```

`create` sets the qgroup limit before `work/` exists. A failed create
deletes only the subvolume it made; a failed rollback leaves an entry
the report names. `renew` sets expiry to now plus the TTL, revives an
expired reservation that still exists, and clears warning stamps.
`release` names one valid reservation. It has no pattern, list, or bulk
form. In-use evidence blocks it in the root helper, not only in the
client. A live owner blocks only the reaper; the owner may still release
on purpose. `init --apply` needs a terminal, the typed mount path, and
the sudo password.

Every command that answers a report takes `--json`, before or after the
command, and the JSON rows are the stable surface. The rows keep the shape
they always had, because installed reaper units spell `--format json` and
a cleanup shouldn't move a stable surface to look tidy. What `--json` adds
is the unhappy path: a refusal prints one `agent-scratch-error/v1`
document on stdout, naming the command, the message and the exit code,
while the words still go to stderr. A usage error does the same at exit 2,
provided the line spelled `--json` or `--format json` in full; an
abbreviation argparse accepts still works on a line that parses, but it
doesn't turn a broken one into JSON. An unexpected failure, such as a
helper timeout, isn't a refusal and gets no document. An unclean reap
isn't an error either. Its rows are the report, so they print as rows and
the exit status stays 1. Stdout carries the document alone in every case:
the human gate's typed-text prompt goes to stderr, and only stdin and
stderr need a terminal, so a gated report may redirect its JSON.

`init --print-install --json` wraps the whole plan in an
`agent-scratch-install-plan/v1` document, with `installed` and
`provisioned` both false, rather than inventing fields for sudoers lines.
The guides are text, so `--json quickstart` refuses instead of wrapping
a book; `--help` and `--version` aren't reports and stay text too.
`--format human` and `--format json` still work, as does `--userguide`,
because scripts carry those spellings; the help just doesn't teach them
any more. A line that contradicts itself refuses at exit 2 before touching
anything: `--json` beside `--format human`, `--dry-run` beside `--apply`,
`--yes` or `--force`, `--print-install` beside `--apply`, and
`--userguide` beside any command, since the alias used to win over the
command after it and a reap spelled that way reaped nothing.

There's no project to discover and no clock flag or environment override.
The configuration is the root-owned file above, so the current directory
never decides which image a command touches. That's deliberate, since a
discovered file would let whoever wrote a directory point the client at
another image.

## Warnings and the reaper

The reaper is one run, suited to an hourly persistent timer. The printed
system service sets `User=` to the served user, with that user's `HOME`
and a `PATH` naming their own bin directories: without `User=` it would
run as root, sudo would set `SUDO_UID=0`, and the helper would refuse
every reap. Warnings go to the owner with `agentctl send` at 24h and
1h before expiry. A
threshold at or above the whole grant is skipped, so a 4h grant warns
at 1h only. If owner delivery fails, a configured coordinator is tried.
A stamp is written only after delivery succeeds, so a failed delivery is
retried on the next run. The stamp writer also refuses a threshold
outside its due window, so an early direct stamp cannot clear the
missed-warning deferral before a warning was due.

Expired data with no warning delivered before expiry is warned once and
kept for 24h after that warning. The helper enforces the same deferral
from the metadata stamps, so a direct expired delete cannot skip it.
Undeliverable data is kept and reported. Deletion also needs valid
metadata, no in-use evidence, and, for the reaper, no live owner. The
helper re-checks name, UUID, subvolume root, and expiry. Nested
subvolumes inside the shell are deleted confined and deepest first,
from the btrfs list, with no link in any chain; an unconfined or
unparsable entry refuses the whole delete. Space return after kernel
cleanup and any trim are human concerns; the reaper never trims.

The root in-use scan reads every process in `/proc`: open files, working
directory, executable, chroot root, memory maps, and mounts at or under
the shell or bind mounts of anything inside it. Unreadable evidence
blocks the helper. It scans again immediately before the final shell
delete, after nested deletes. It still cannot prove a negative for
kernel references or a process that starts after that last scan, and a
process that opens a nested subvolume during nested deletes may be
found too late for that nested data. Owner liveness uses
positive running evidence from `agentctl status`. Both are deletion
blocks, not a census.

A dry run sends nothing and mutates no reservation. Applied runs append
audit rows and problem first-seen state under the configured state
directory. That state can never extend or shorten a TTL. Exit status 1
names problems, deferrals, or undeliverable warnings.

## Problem entries and force-release

Unreadable, unowned, incomplete, and foreign top-level entries appear in
every report. None is auto-deleted, adopted, or given a TTL from a
modification time. Applied reaps warn the coordinator when a problem is
first seen and again after seven days.

Force-release is for one unreadable, unowned, or incomplete entry. It
needs `--force --yes --reason TEXT`, a terminal, the typed name, and the
sudo password on the pinned `force` path. In-use evidence still blocks
it in the helper. Foreign entries refuse. The reason enters the root
audit log. Non-interactive callers cannot use this path.

## Limits of this slice

There is no migration, copy-in claim, adoption, quota resize, audit walk,
boot mount, grow, or trim command. Existing scratch outside the image
stays outside it until a human inventories and decides each entry. The
image must be mounted by the human-enabled `agent-scratch-mount.service`
the printed install text pins, before ordinary calls, with
`loop,compress=zstd:3,noatime,nosuid,nodev`; the reaper requires that
unit, and an unmounted or wrong mount refuses.

Before a timer is enabled, a human must run the gated root proof on a
fresh disposable image. The printed install text names its pinned
configuration, `/etc/agent-scratch-proof/config.json`, beside production.
`PYTHONPATH=/usr/local/lib/agent-scratch /usr/local/bin/python3 -m agent_scratch.root_proof`
prints the checklist and does nothing; `--run --disposable --config
/etc/agent-scratch-proof/config.json` also needs root, a terminal with
the typed mount path, and a 1GiB to 16GiB budget. It refuses any other
config path, or a proof config naming the production image or mount. No
sudoers line serves the proof config: the helper always serves only
production, and the human's own root process is the proof's authority.
With `fs_uuid` null it provisions the fresh disposable image through the
same helper init as production and records the UUID; a provisioned
image must be empty. If it passes, it has shown on that image the
disposable init, served-uid plain writes, a nested subvolume, snapshot
plus original, and a neighbour reflink against quota, plus in-use,
deferral, force, lock, and audit behaviour through the helper. If any
quota case escapes, it fails and the timer stays off. Sudoers,
password, production init, and boot-mount items stay manual checklist
lines. Directory-backend tests prove decision logic, not kernel
enforcement, and no root-proof result is recorded here.
