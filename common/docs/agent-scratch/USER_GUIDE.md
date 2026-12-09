# agent-scratch user guide

`agent-scratch` gives disk-bound agent work a lifetime. Each reservation
is one btrfs subvolume in a dedicated image. It has a purpose, a named
owner, a lane, a one-paragraph README, a time to live, and a qgroup quota.
A reaper warns the owner before the deadline and deletes expired
reservations only when the rules below all hold.

Install the command with `python3 -m pip install agent-scratch`. Python
3.10 or newer, btrfs tools, sudo, and `agentctl` for warnings are
required, plus a human-installed root helper and configuration. Run
`agent-scratch init --print-install` for the exact install text. This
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
`/etc/agent-scratch/config.json`. It checks `SUDO_UID`, the btrfs mount
and filesystem UUID, direct-child slugs, metadata, UUID, and subvolume
root. Its own clock decides expiry. No operation takes a general path,
a command, or a shell string.

## Numbers

The default TTL is 3d and the default quota is 16GiB. One grant allows
4h to 30d and 64MiB to 128GiB. Bare numbers refuse. Admission has no
overcommit: valid quotas at face value, plus referenced bytes for
problem entries, plus the new quota must fit the configured budget.
Unknown problem bytes refuse creation rather than count as zero.

Two cumulative caps also apply. Quotas in one lane sum to at most the
configured lane cap, 128GiB in the printed configuration. One
reservation may live at most the configured lifetime, 90 days in the
printed configuration, counting from creation through every renewal.
Configuration can lower these values within compiled limits. Confirm
both cumulative defaults against real disk use before enablement; they
are policy values in configuration, not kernel facts.

Quota means the btrfs qgroup referenced limit, after compression. It is
not apparent bytes or exclusive bytes. `list` calls the measured field
`qgroup_bytes` and reports null when it cannot be read, never zero.
Quotas are enabled during `init --apply`, before the first reservation.
Simple quotas are the printed default; configuration may select full
qgroups for a fresh image.

## Commands

```sh
agent-scratch create build-a --purpose 'build cache' --owner agent-a \
  --lane lane-a --readme 'Disposable cache for one build.' --ttl 3d --quota 16GiB
agent-scratch list --format json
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
form. Open-file or working-directory use blocks it. A live owner blocks
only the reaper; the owner may still release on purpose.

Reports accept `--format human` or `--format json`. JSON is the stable
surface. There is no clock flag or environment override.

## Warnings and the reaper

The reaper is one run, suited to an hourly persistent user timer. Warnings
go to the owner with `agentctl send` at 24h and 1h before expiry. A
threshold at or above the whole grant is skipped, so a 4h grant warns
at 1h only. If owner delivery fails, a configured coordinator is tried.
A stamp is written only after delivery succeeds, so a failed delivery is
retried on the next run.

Expired data with no warning delivered before expiry is warned once and
kept for 24h after that warning. Undeliverable data is kept and reported.
Deletion also needs valid metadata and no process with an open file,
working directory, or executable inside the reservation, and no live
owner. The helper re-checks name, UUID, subvolume root, and expiry.
A nested subvolume can make the single delete refuse; the row reports
that refusal. Space return after kernel cleanup and any trim are human
concerns; the reaper never trims.

The in-use scan reads `/proc`. It sees the served user's descriptors; it
cannot prove a negative for other users, kernel references, or a process
that starts after the scan. Owner liveness uses positive running
evidence from `agentctl status`. Both are deletion blocks, not a census.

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
needs `--force --yes --reason TEXT`, a terminal, and the typed name.
In-use evidence still blocks it. Foreign entries refuse. The reason
enters the audit log. Non-interactive callers cannot use this path; a
terminal check is a human gate for cooperative use, not proof of a
person against a hostile process.

## Limits of this slice

There is no migration, copy-in claim, adoption, quota resize, audit walk,
boot mount, grow, or trim command. Existing scratch outside the image
stays outside it until a human inventories and decides each entry. The
image must be mounted by a human-owned mount unit or fstab entry before
ordinary calls; an unmounted or wrong mount refuses.

Before a timer is enabled, a human must run gated root tests on a fresh
temporary image: ordinary writes to the root and shell refuse while
`work/` accepts them, and a small quota actually bounds writes while a
neighbour still writes. Directory-backend tests prove decision logic,
not kernel enforcement. `init --apply`, mount, simple quotas, nested
subvolumes, and delete behaviour need that real-image proof.
