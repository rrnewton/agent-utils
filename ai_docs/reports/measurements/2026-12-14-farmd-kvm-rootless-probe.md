# farmd rootless KVM probe — 2026-12-14

#3066 farmd-device-profiles, under #3065 passive-worker-tiers section 2.
One development host, mechanism only: no standing worker, no named
workload, no guest booted, and no claim about another box. The probe ran
in the implementing slice through farmd's own `executor::plan` argv, not
a hand copy and not before the code was written; it passed before the
slice was committed, and the shapes it did not run refuse by name.

Test: `rootless_kvm_granted_exactly_and_absent_without_it` in
`rs/farmd/tests/containers.rs` (skips by name where `/dev/kvm` does not
open or Podman cannot build; CI never depends on KVM), with the whole
default argv and the one-flag delta pinned by
`device_argv_is_one_flag_and_default_is_unchanged` against a fake CLI.

## Host

- Linux 7.1.3, x86_64; cgroup v2 (`cpuset cpu io memory hugetlb pids`).
- Podman 5.8.5, crun 1.29.1, rootless (farmd preflight proves it),
  isolated storage, locally built scratch image pinned by digest for
  the run (no pull; the digest itself was not recorded).
- `/dev/kvm`: `crw-rw-rw- root kvm 10, 232` (0666). The worker user is
  not in group `kvm`, so the open rode the `other` bits. **This host
  cannot test the common `0660 root:kvm` case**, where rootless keep-id
  may not carry the supplementary group. Acceptance on a standing
  worker re-runs this probe there; a `0660` box is an operator decision
  (device mode, a dedicated primary group, or an enumerated group grant
  as its own designed field), never `--group-add keep-groups`.

Both cells ran farmd's exact ungoverned argv — `--pull=never
--read-only --cap-drop=ALL --security-opt no-new-privileges
--network=none --http-proxy=false --no-hosts`, CPU/memory/pids limits,
bounded tmpfs, the two mounts, thread-cap environment,
`--userns=keep-id`, the sealed containers.conf override — under a
planted settled user `containers.conf` naming
`devices=["/dev/kvm:/dev/kvm:rw"]`, a volume at `/planted`,
`privileged=true`, and `run.oci.keep_original_groups=1`. No
`--privileged`, `--cap-add`, `--device-cgroup-rule`, `seccomp=unconfined`,
rootful runtime, or `CONTAINER_HOST` service in any cell.

## Cells

| Cell | Delta | Result |
|---|---|---|
| P0+P3 | no grant, planted settled config | pass: device absent |
| P1+P3 | `--device=/dev/kvm:/dev/kvm:rw`, planted config | pass: exactly KVM |
| P2 | governed `--cgroups=split` | not run; `device-governed-unproven` |
| P4 | diagnosis variants | not needed |

Guest output, user ids redacted:

```text
plain:   lstat=-1 errno=2  open=0 errno=2 api=-1 create_vm=0
         CapEff=0000000000000000 NoNewPrivs=1 Seccomp=2
         ifs=lo, mem=0 planted=0 root_writable=0 mknod=0 mknod_errno=30
         dev=core,fd,full,mqueue,null,ptmx,pts,random,shm,stderr,stdin,stdout,tty,urandom,zero,
granted: lstat=0 char=1 rdev=10:232 mode=0666 uid=65534 gid=65534
         open=1 errno=0 api=12 create_vm=1
         CapEff=0000000000000000 NoNewPrivs=1 Seccomp=2
         ifs=lo, mem=0 planted=0 root_writable=0 mknod=0 mknod_errno=30
         dev=core,fd,full,kvm,mqueue,null,ptmx,pts,random,shm,stderr,stdin,stdout,tty,urandom,zero,
```

So, on this host: rootless `--device=host:container:rw` works under
`--cap-drop=ALL` with no capability, seccomp, or group change;
`KVM_GET_API_VERSION == 12` and `KVM_CREATE_VM` (closed at once, no
guest, no memory) pass through the settled runtime seccomp and the
device cgroup, which an open alone would not have proven; the granted
`/dev` listing is the plain one plus `kvm` and nothing else; and the
sealed override's emptied `devices`/`volumes`/`privileged`/`annotations`
beat the planted settled config (`planted=0`, no device without a grant,
`CapEff` still 0, only the worker's primary group inside). `mknod` in
`/work` failed with errno 30 in both cells, recorded rather than read as
proof that rootless honours the `m` bit of `rw`. Containers left: none.

One probe bug found on the way: `KVM_GET_API_VERSION` refuses a nonzero
argument, and a variadic `ioctl` call that omits it passes whatever was
in the register — `EINVAL` on the first run, fixed by passing 0.

## Not proven

Governed nesting, Docker, egress or host network, a Podman service,
HTCondor, `0660` group access, another Podman/crun/kernel, a standing
worker, a real guest workload, and device cacheability (host kernel,
KVM, and CPU features are undeclared manifest inputs). Each refuses by
name or stays a named decision; none is inferred from this pass.
