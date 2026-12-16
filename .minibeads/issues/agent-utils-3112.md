---
title: 'farmd-executor-idmap: a profile can name its starting user, ID mapping, capabilities, and a writable /build'
status: open
priority: 1
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T05:28:14Z
updated_at: 2026-12-16T05:28:14Z
---

# Description

[galaxy_preview_int] A package-build profile can't run the contract its
generator wrote, so the job wrapper nests its own namespace instead and
builds as root where only one ID exists. This issue restores that
contract in the executor: a subordinate mapping, root setup that drops
to an unprivileged builder, named capabilities, a writable root
filesystem and `/build`, and declared compressed detail logs. An empty
`/test` mount folded in before any of it landed, because schema v3
could still absorb it and the alternative was a v4 for one tmpfs. The
code is in; the disposable live proof isn't, and it waits for the gate
the coordinator named. No standing worker, image, or config has
changed.

The evidence is a governed bulk run on 2026-12-15: 31 package-build
legs on one governed worker, 20 succeeded and 11 failed. At least five
failures carry a root or unmapped-ID signature. Coreutils and tar stop
in configure with "you should not run configure as root", although their
build scripts say they run as the unprivileged build user. Base-files
fails at `chown root:staff var/local` and pam at `chgrp shadow`, both
`Invalid argument` — an ID that isn't mapped at all, not a missing
capability. Findutils' locate tests can't drop group privileges. Sed's
panic test fits root ignoring the permissions it relies on, acl's
`setfacl` errors may as easily be the FUSE filesystem, and db5.3,
openssl, and glibc carry no such signature in what was collected, so a
rerun that fixes the first group and leaves those red hasn't failed this
issue. Glibc also lost its build log whole to `artifact-cap`, which is
the detail-log half below.

The generator wasn't wrong. Its runner maps `--uidmap 0:1:65536` and the
gid map beside it, so container root is the first subordinate ID rather
than the invoking account and the image's system groups exist. Root
setup creates the rootfs and the builder at 1000, the build drops with
`setpriv --reuid=1000 --regid=1000 --clear-groups`, and root builds stay
only for the named fakeroot-absent fallback, recorded in the result.
farmd gave the wrapper none of that: `executor::plan` ran
`--userns=keep-id` at the worker's ID, a read-only root,
`--cap-drop=ALL`, and only `/work` writable, while the image's `/build`
is mode 755 owned by root and the build path is part of what a build
embeds. So the wrapper ran `unshare --user --map-root-user --mount` to
bind `/work/build` there, and an unprivileged namespace can map only its
creator's ID.

That answers one shape of #3069 farmd-single-id-userns without closing
it. Its eight passive failures out of 38 reported jobs still aren't
classified by layer, and this was a job-side wrapper rather than the
dagrun step namespace that issue names. Under #3008
job-farm-prototype and #3065 passive-worker-tiers; #3066
farmd-device-profiles is the precedent for shape checks, named refusals,
and cache identity.

# Design

Five administrator-configured fields on `executor`, each defaulting to
today's behaviour and skipped at that default, so a profile naming none
of them writes a byte-identical record. Its Podman argv moves once,
below, for isolation flags that were never identity-only. Four of the
fields are the identity contract:

```json
{"kind": "podman", "image": "name@sha256:<64 hex>", "pids": 8128,
 "identity": {"size": 65536, "uid": 0, "gid": 0},
 "capabilities": ["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID", "KILL",
                  "SETGID", "SETUID"],
 "build_mount": true, "writable_rootfs": true}
```

farmd derives the mapping and accepts no string for it. `size` defaults
to 65536 and may not exceed it, both IDs stay below it, and gaps or host
references aren't config anyone can write by accident. Keeping the
worker unmapped matters beyond root: per-user kernel accounting belongs
to the build rather than to a busy host account, and a builder mapped
back to the worker would quietly give that up for easier output custody.
Capabilities are closed in code to the seven above and emitted sorted
after the unchanged `--cap-drop=ALL`. That drop is the whole answer to
settled `default_capabilities`, since Podman says an empty list there
means the engine defaults get added, and a pin line for it would only
claim work the drop is doing. `SYS_ADMIN`, `MKNOD`, `SETFCAP`, `SETPCAP`,
the `NET_*` family, and any privileged flag stay out, and a capability
needs a root identity, because one that may not survive `exec` for a
non-root start is a field that silently does nothing.

`/build` is one named bind of the attempt's own `/work/build`,
`rw,nosuid,nodev`, created by farmd and never bound through a symlink.
The same bytes sit at `/work` without `nosuid,nodev`, so those options
aren't a boundary anyone should lean on. `writable_rootfs` names
`--read-only=false` and needs an identity. Merely omitting
`--read-only` would have let a settled `read_only=true` keep the root
read-only while doctor called it writable. Its overlay layer sits in
the image store, outside the governed disk declaration, and doctor says
so in words; `/build` does spend the declaration, because it's the ext4
image under a second name. That unbounded overlay is the weakest part
of this shape. It isn't a reason to hold the code, since the profile is
trusted and opt-in, but it does block a standing worker: a job can fill
the store whatever disk it declared, so enabling one wants a quota
farmd hasn't proven yet, or an explicit operator decision with the
store on its own filesystem.

Settled containers.conf doesn't get a vote on the namespaces, limits,
mounts, or environment, either, and this is where default Podman argv
moves. farmd names the scalars on argv for every Podman job —
private PID, IPC, UTS, and cgroup namespaces,
`--cgroups=split` governed and `enabled` otherwise,
`--privileged=false`, `--env-host=false` where the client has the flag,
and the read-only root in both shapes — because a planted host PID
namespace or the worker's whole environment was never an identity-only
hole. The sealed pin clears the lists that have no clearing flag,
mounts and container `env` included, and it spells them
`[{append=false}]` rather than empty. I checked that against Podman
5.8.5 by reading `run --help` defaults under a planted config: a list
carrying `{append=true}` keeps its entries through a later `[]`, since
appending nothing changes nothing. Container environment keeps
Podman's own PATH, so clearing a planted variable doesn't take the path
with it. `--env-host` isn't a remote-client flag at all, which I also
checked, so it rides only on local calls; identity, devices, egress,
and governed jobs already refuse a service, while a plain profile under
one still trusts that service's settled lists. Seccomp remains the
operator's by design: a planted `seccomp_profile="unconfined"` really
runs the job unconfined, root setup included, and settled `shm_size`
and `default_sysctls` are honoured too, with the memory cgroup still
bounding what shm can spend and the sysctls namespaced. Docker and
host argv didn't move, and `SANDBOX_VERSION` 3 pays for the Podman move. A planted
test against a real Podman covers each one a container can observe,
and the disposable governed proof still owes the writable direction under a planted
`read_only=true`.

Only one shape runs an identity: governed rootless Podman at network
none, for named trusted submitters. An unmapped worker can't reach
outputs or residue in a host work directory, while an ext4 image is
deleted whole whatever ownership is inside it, and retention's
`remove_dir_all` already swallows its error. Host, Docker, and the OCI
runner, egress or host network, an ungoverned worker, a device beside
it, HTCondor in `attrs` and the wrapper, and `CONTAINER_HOST` each
refuse by name where each shape is decided — config load, admission,
`plan`, and the HTCondor surfaces — with no fallback to keep-id.
`/build` alone is wider, because those bytes are already writable at
`/work/build`. A submitter still names only a profile; no identity, capability, or mount field exists on the wire.

The subordinate ranges get a probe rather than a hope, which also covers
candidate (b) in #3069 farmd-single-id-userns, a worker with no ranges
at all. The poll loop's cached snapshot reads `/etc/subuid` and
`/etc/subgid`, bounded, before it claims anything, so admission refuses
a box that can't cover the size without burning an attempt and no NSS
lookup happens under the accounting lock. The lookup itself is
`getpwuid_r`, because attempt threads probe at the same time. Each
attempt rechecks, so ranges removed in between are could-not-run
instead of a Podman exit reported as the job's failure, and that failure
invalidates the cache. Both files key on the user, several ranges sum, a
malformed own line fails closed, and ranges held only in a directory
service refuse by name. Own ranges may not overlap each other, by name
or by number: summing a duplicate twice would pass a box `newuidmap`
then refuses. Doctor prints the mapping and the totals and starts no container.

### The empty `/test` mount

`empty_mounts` is the fifth field, and it isn't part of the identity
contract at all. A test graph can assert its working directory
literally — the path is `/test`, the filesystem is a tmpfs, the
directory is empty when the guest starts, and a marker file can be
created there — and its runner refuses a repointed variable rather
than quietly running a different environment from the one that was
validated. Farmd's read-only root gave that job nothing to name. An
empty directory under `/work` fails the path and the filesystem, a
directory baked into the image sits under the read-only root while a
few tests write to the outer `/test` directly, preflight refuses an
image `VOLUME`, and `writable_rootfs` would open the whole image tree
for one directory. Supplying the mount in the executor also keeps the
job's identity, build, and test phases in one container, which a
job-side namespace wrapper wouldn't.

The field is default-empty and matched as exact strings against a
closed in-code allowlist, the way devices and capabilities already
work, and today that list holds `"/test"` and nothing else. Config
carries no source, no options, and no size. The entry in code fixes
`--tmpfs=/test:rw,nosuid,nodev,mode=1777,size=<payload memory / 2>`,
once per mount and sorted. It isn't `noexec`, because guests compile
and run programs from their working directory and the tests that skip
a per-run namespace mount do that in the outer directory. Mode 1777
lets parallel steps under different mapped IDs share it without owning
each other's files, and the size is a ceiling rather than a
reservation, since tmpfs pages already charge against the payload
cgroup. Deriving it from payload memory keeps it out of config while
the job manifest already keys that figure. I chose the tmpfs over a
`/work` bind deliberately: governed `/work` is FUSE-served ext4 with
fakeroot, and the outer `/test` is where chown, set-id bits, and ctime
get checked, so a bind would put those checks on the filesystem with
the most interesting answers, alias the bytes under `/work`, and spend
declared disk on residue retention keeps. The tmpfs bytes come out of
declared memory instead, which doctor says in words. `/results` stays
out of it, since results have to persist back into `/work`.

The shape rules follow `build_mount` where the reasoning carries. An
unlisted path, a duplicate, or an over-long list refuses by name at
config load, and `plan` rechecks the shared validation so no
construction path grants one by accident. Only Podman may carry one.
I didn't restrict the network, the governor, a Podman service, or
`allowed_submitters`, because the mount carries no host bytes and no
device and the flag is on argv wherever that argv lands; the
acceptance proof only has to claim the governed, network-none shape
the job uses. HTCondor refuses a profile that names one in both
`attrs` and the wrapper, by its own name rather than the identity's.
One correction to the plan that asked for this: the wrapper does call
`executor::plan`, so it would have carried the flag. The honest
refusal is that an empty tmpfs isn't proven in that wrapper, and
that's what the message says. Reaping retains a recorded container
with an invalid mount, since farmd couldn't have written it.

What's left belongs to the image and the job. The image should carry a
real, empty `/test` directory, neither a symlink nor a volume, because
farmd hasn't tested whether Podman creates the mountpoint under a
read-only root. Farmd sets no environment variable for the mount,
either. The wrapper exports what its graph expects and asserts the
mount first, so a profile that lost the field fails by name at the
start.

### The wrapper contract

Declared outputs carry the evidence, and the wrapper owns writing it.
farmd already collects after any outcome, so its half is this contract,
the guide, and a test that a failed job returns a log bigger than the
whole cap; the wrapper itself lives with the jobs, not in this tree.
The wrapper copies named files after any exit code and keeps the build's
exit, while the submitter declares each fixed name. Declaration order is
priority, because collection spends one shared artifact cap from the
first output to the last and stops at 64 names. Small provenance goes
first, then the evidence that explains a difference, then logs, and
build products last. Anything that can approach the cap travels
compressed with `gzip -n`, which keeps a name and timestamp out of the
bytes.

Every leg declares the image's installed package list and the
`.buildinfo` it produced, beside its result record. The wrapper captures
the package list before root setup touches the writable root, or it would
describe the mutated tree instead of the image. The container can't
attest its own digest and root can tamper with dpkg status, so that list
is evidence for humans rather than provenance; the coordinator binds the
digest from the profile. A leg that fails in configure produces no
`.buildinfo`, and farmd won't fail a succeeded job over a missing
declared output, so the coordinator has to check `missing_outputs` for
each leg it scores.

Every leg also declares the full pkgbinarymangler log and the translations
tarball the mangler produced, under fixed names. Full means the whole
log, compressed if it needs it, never a tail. A leg that stops before the
mangler has neither file, which is another reason the coordinator checks
what came back rather than assuming a succeeded job owed nothing. These
two sit ahead of the build products, since they're the first place to look
when Installed-Size moves and the data members don't.

Detail logs follow the same rule: a compressed build log for the long
ones, test-framework logs where a suite writes its own, and config and
test-suite logs beside them. Glibc gets the compressed build log,
findutils gets its DejaGnu logs, and tar and sed keep their config and
test-suite logs.

Diffutils and procps both keep a staging listing, because both differed
only in Installed-Size while every data member matched, and a listing is
the evidence that can settle where those bytes were counted. Naming only
procps was an oversight: mangler evidence doesn't substitute for
diffutils either, since the mangler doesn't rewrite Installed-Size. Each
leg declares the dpkg version plus a listing of each binary package tree
taken just before the dh_gencontrol invocation that counts it, with no
build step in between, because later steps strip and symlink files the
count already included. The listing records the path (the package tree's
root and its `DEBIAN` entries included), type, mode, numeric owner,
apparent size from `lstat`, `nlink` with a hardlink group identity, and
the symlink target, without following links; it travels sorted and
compressed, with the substvars beside it, since dpkg skips its scan where
Installed-Size is already set and adds `Extra-Size` on top. That set comes
from dpkg-gencontrol itself, which adds `ceil(size/1024)` for each file or
link, once per hardlink group, and 1 for every directory or other object,
and never reads allocated blocks. The earlier allocated-blocks and block-size wording was
wrong, so the proof doesn't ask for them and nobody should build the
fresh fixed filesystem it suggested. Outputs travel as bytes only, so
set-id bits in staging can't leak to the host, and a tree shipped whole
wouldn't preserve the ownership question the listing answers.

Libfaketime is a named per-leg option, and it doesn't become a farmd
field. Diffutils bundles a help2man that predates SOURCE_DATE_EPOCH
support and stamps the wall-clock month, so such a leg may run under the
expected buildinfo Build-Date, realtime only, with monotonic time real and
the clock advancing. The option lives in the hashed bundle or the
profile's argv as a closed name the wrapper maps itself — never a wire
environment, an arbitrary preload path or time string, or an undeclared
wrapper default that would fall outside the v3 cache identity. The image
recipe pins libfaketime if the image lacks it; farmd doesn't inject a
preload into a container it didn't build. The wrapper applies it only
after the drop to the builder, proves monotonic time stayed real rather
than assuming the flag did it, and records the option and its timestamp
in the result, since `.buildinfo` would otherwise report a faked
Build-Date as an observed one. Kernel inode times on FUSE and overlay
stay real, so a faked past can trip GNU make's clock-skew warnings and
rebuild loops. Fakeroot is itself an `LD_PRELOAD`, so preload order under
`dpkg-buildpackage` needs a live check, and static binaries and direct
syscalls bypass the intercept entirely. The expected-hash gate doesn't
move for any of this.

The profile manifest is schema v3 with `SANDBOX_VERSION` 3, carrying the
identity, capabilities, the writable root and `/build`, the empty
mounts, and whether the profile is governed, unconditionally. Every
fingerprint changed once, default profiles included, and the golden
vectors come from a separate Python encoder that was first checked
against the v2 vectors it replaces and then against the v3 vectors the
empty mounts superseded. Those mounts absorbed into v3 rather than
taking a v4, since they folded in before this landed and nothing was
wired to a cache; both constants' descriptions name them now, the
field is required in the record, and an empty list encodes as a zero
count. A job with `/test` observes a different filesystem from one
without it, so it can't inherit that job's result. The mount's size
stays out, because farmd derives it from payload memory and the job
manifest keys the declaration. Validation refuses a governed shape on
its own as well, so
governed Docker and governed Podman at egress, host, or `re-gateway`
have no hash even where no identity rides along. Fingerprinting
separates profiles rather than kernels: the
host's ranges, the FUSE stack's chown and ACL answers, and whether
overlay ID-maps or copies stay undeclared, so cache wiring has to settle
that before crediting a result across boxes.

## What the live proof still owes

A disposable governed run in scratch storage, changing no standing
worker, and only once the coordinator's gate has run. It records `id`,
both maps, and the effective and bounding capability sets at worker,
container, and builder layers for #3069 farmd-single-id-userns; shows
root setup creating the builder, owning `/build`, and dropping to 1000
with no capabilities left in either set; and checks chown, ACLs, and
chmod in the FUSE `/work`, where `fakeroot,allow_other` may not give the
kernel's usual answers. The ACL check runs as the builder in `/build`,
where the tests run, and it sets named-user and named-group entries plus
a default ACL and reads them back, because the observed failure was an
unmapped `bin` rather than a filesystem that plainly lacks ACLs. If a
mapped entry still refuses, that's a farmd provision question to settle
before any batch, not a skip to invent afterwards. Loopback belongs in
the same run: farmd doesn't drop `--no-hosts` or grant `NET_ADMIN`, so
the image carries `/etc/hosts`, while the proof shows `lo` is up and a
builder process can resolve `localhost` and connect over every address
that file advertises. A down `lo` would refuse the shape by name, since
no job-side workaround should paper over it. Checkout readability
belongs here too, as both root and builder. The checkout is worker-owned
and its owner isn't mapped, `DAC_OVERRIDE` in a child namespace doesn't help with an
unmapped inode, and the modes come from the worker's umask, so a hardened
`0077` worker could make the whole shape unreadable without any flag
being wrong.

Cgroupfs ownership, split custody and proven removal, ENOSPC at the
declaration, output collection from subordinate-owned files, overlay
growth and start time for a second container from one image, and
`/build` where the image lacks the directory all belong in the same run,
because each one could refuse the shape on its own. So do a keep-id
profile sharing one image store with an identity profile, a planted
settled config with `read_only=true` and the append-mode lists, and the
libfaketime checks above where a leg names that option. Kernel skips get
counted by test name rather than argued away — e2fsprogs loop, openssl
AF_ALG, and acl where ACLs are absent each need their own name — and a
leg that next fails for missing fakeroot is an image recipe fix. The
empty mount owes its own lines in the same disposable run, in the
governed, network-none shape the job uses and with the image carrying
a real empty `/test`: `/test` starts empty and writable at mode 1777, a
script written there executes, a nested
`unshare --user --map-root-user --mount` can mount a fresh empty tmpfs
over a marker and see the marker again after exiting, `/work` and the
read-only root are unchanged, and a second attempt starts empty again.
Until that runs, this design only matches the established pinned
root's mount and farmd's own precedents, and nobody should claim a farm
job has validated on it. Grep
remains a toolchain comparison, not something this shape claims, but
the coordinator still scores it: from the produced `.buildinfo` and the
image package list it names the first package that differs from the
expected buildinfo, or it says plainly that none does.

# Acceptance Criteria

- A profile naming none of the fields writes a byte-identical record,
  and Docker and host argv didn't move. Default Podman argv is the exact
  vector the device test pins, isolation flags included, because sandbox
  3 moved it once on purpose.
- The identity argv is the generator's mapping exactly, capabilities
  sorted after the drop, `/build` as one bind, and a planted settled
  containers.conf can't undo its namespaces, limits, mounts, or
  environment, with seccomp staying the operator's settled default.
  Recorded identity and capabilities are validated before reaping
  trusts them.
- Out-of-range IDs and sizes, duplicate or unlisted capabilities,
  `CAP_` spellings, capabilities without a root identity, empty
  `allowed_submitters`, and every unproven combination refuse by name.
- `["/test"]` is exactly one flag more than the default vector, at half
  the payload memory governed and ungoverned, with no `noexec` in it
  and `/tmp`, `/run`, and `/var/tmp` keeping theirs. An unlisted,
  nested, or near-spelled path, a duplicate, an over-long list, host,
  Docker, the OCI runner, and HTCondor on both surfaces refuse by name,
  the fingerprint moves when the field does, and reaping retains an
  invalid record while still proving a valid one gone. Egress and a
  governor load and plan, since neither narrows the mount.
- The range probe has fixtures for several ranges, name and numeric
  entries, adjacent and overlapping ranges, a range starting at the
  host root, a malformed own line, overflow, and the exact boundary.
  Admission refuses from its cached
  snapshot without burning an attempt; a range removed after admission
  is could-not-run and invalidates the cache.
- A failed job returns its declared compressed build log and plain test
  logs, with the plain log bigger than the whole artifact cap. Every leg
  declares the image package list, its `.buildinfo`, the full
  pkgbinarymangler log, and the translations tarball, diffutils and
  procps keep their staging listings, and the coordinator checks
  `missing_outputs`.
- The disposable governed proof above is recorded pass or fail, and a
  failure names the shape it refuses rather than degrading silently.
- The bulk legs that carried the signature rerun twice without the nested
  namespace: configure proceeds as the builder, ownership succeeds,
  locate failures fall, failed jobs still return logs, and kernel skips
  are counted by name. The expected-hash gate doesn't move, and the legs
  this issue didn't claim are reported as whatever they are. Closing
  this issue isn't the coordinator's batch acceptance, though: that gate
  runs every leg in its roster twice, however the signature legs come
  back, with run-to-run member comparison and any new mismatch counted.
  A signature-only rerun can't judge it, because it would never see a
  regression in a leg that was exact before.
- #3069 farmd-single-id-userns gets the layer-by-layer probe output and
  stays open or closes on its own eight jobs, not on this run.
