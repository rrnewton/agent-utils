# agent-scratch: related work

| System | What it does | Difference |
| --- | --- | --- |
| systemd-tmpfiles and tmpwatch | Delete files by age from shared directories | Age is not ownership, purpose, quota, or a warned deadline; `agent-scratch` makes the reservation the unit and refuses to guess a TTL for problem entries |
| btrfs qgroups and subvolumes | Kernel quotas and independently deletable trees | A mechanism, not a policy: no owner, README, admission, warnings, or reaper |
| ZFS and XFS project quotas, datasets | Quota'd datasets and project trees | Similar kernel bounds in other filesystems; no agent owner or warning path |
| Kubernetes ephemeral volumes and TTL controllers | Lifetime-bound storage with a controller | Cluster machinery for pods, not one host's agent scratch or a root-owned accident boundary |
| Temporary-directory libraries | Private directories for one process | Lifetime ends with the process; disk-bound agent work needs named, auditable survival across sessions |

No surveyed system combines a dedicated image, root-owned metadata,
no-overcommit admission with cumulative lane and lifetime caps, warned
expiry with a missed-warning deferral, and non-deletion of problem
entries for coding agents on one host.
