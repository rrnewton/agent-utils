---
title: 'farmd-executor-idmap: a profile can name its starting user, ID mapping, capabilities, and a writable /build'
status: open
priority: 1
issue_type: feature
labels:
- farmd
created_at: 2026-12-16T05:28:14Z
updated_at: 2026-12-16T09:46:27Z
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
code landed dormant in farmd 0.16.0 and the disposable governed proof
has run. The mapping,
builder, empty `/test`, FUSE outputs, and isolation half passed, and
the proof corrected three claims that release still carries, which
0.17.0 then fixed: a private
`TMPDIR` ancestor kills every identity in crun, the FUSE `/work`
records permissions without enforcing them, and a builder dropped from
root keeps granted capabilities in its bounding set. `/build` is kernel
tmpfs on that evidence and doctor says all three in words. The governed
rerun has now run too: permissions and ACL inheritance held on the
tmpfs, the private `TMPDIR` refused by name on all three surfaces, and
one claim didn't survive, because a `/build` capped at the whole
payload can't reach ENOSPC — the cgroup OOM killer always arrives
first and takes init with the build. The cap therefore sits below
`memory.max` by a heap-and-init reserve, measured below, and a
disposable governed run filled it to a clean ENOSPC with the evidence
intact. `unmask_proc` has since
landed as the closed opt-in for a nested procfs (#3113
farmd-seccomp-field, farmd 0.20.0), and no standing worker, image, or
config has changed.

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
non-root start is a field that silently does nothing. Leaving
`SETPCAP` out costs a clean sentence, and the contract pays that
rather than growing the list: the proof measured
`setpriv --bounding-set=-all` exiting 0 while changing nothing, so the
builder keeps the granted seven in `CapBnd` beside empty effective and
permitted sets under NoNewPrivs. There's no bounding drop, and a
wrapper shouldn't assert one.

`/build` is a fresh kernel tmpfs per attempt,
`--tmpfs=/build:rw,nosuid,nodev,mode=1777,size=<payload minus reserve>`,
with no `noexec` and nothing about source, options, size, or reserve in
config. It
started as one named bind of `/work/build`, and the proof's FUSE
answers are why it moved. Governed `/work` is FUSE-served ext4 mounted
with `fakeroot,allow_other`, and that stack recorded every ownership,
mode, ACL entry, set-id bit, and capability-free chown the probes asked
for while enforcing none of the permissions: the builder read root's
600 file and one under a 700 directory, overwrote and deleted a 444,
and chowned and chmodded root's files; default ACLs read back but new
files didn't inherit them, and a setgid directory's new file came out
gid 65534 where tmpfs gave the group's ID. Ownership signatures would
have cleared on the bind, which is exactly the trap, since sed's panic
and acl's inheritance tests check the answers FUSE gets wrong and their
logs wouldn't say why. `/work` permissions still aren't a boundary and
doctor says so. Nothing aliases those bytes under `/work`, so
`nosuid,nodev` is real, and they die with the container. Evidence has
to reach `/work` before exit, and retention keeps no build tree.

The ceiling moved once, and the rerun is why. It started at the whole
payload memory rather than the empty mounts' half, because a build
tree is the job's main allocation and the declaration shouldn't have to
be twice the build, with a sentence here saying a job that fills
`/build` beside a large heap *can* meet the OOM killer before ENOSPC.
The rerun said it always does. Filling `/test` gave a clean "No space
left on device" because that mount is half the payload, while filling
`/build` gave exit 137 and `oom_kill 1` with no heap at all and
`oom_kill 2` beside a 64 MiB heap, and init died with the build in
both. Tmpfs pages charge the payload cgroup and processes need memory
too, so a whole-payload cap isn't a ceiling a job can reach; it's
`memory.max` spelled a second time. The wrapper softened it by raising
the build child's `oom_score_adj` to 1000, and the evidence phase still
died partway, because the cgroup stays full of tmpfs. That's a farmd
decision rather than a wrapper one, so farmd now makes it.

The reserve is a third of the payload, at least 128 MiB, and the cap is
what's left. What rides in the reserve decides the fraction. Kernel
slab for the tree doesn't come out of the tmpfs size — I measured about
80 MB beside 87,296 files of 4 KiB in a 341 MiB tmpfs, some 22% of the
cap, in a throwaway cgroup before choosing — so a quarter would leave
almost nothing for heap past a many-small-files tree, while half makes
every declaration twice its tree and spends fleet capacity on a bound
`/test` can afford because it isn't the main allocation. At a third,
that slab takes about 15% of the payload and heap, init, and evidence
share the rest, with larger files handing slab room back. The floor is
there because init and evidence don't scale down with the declaration:
the rerun's bare init beside its 64 MiB heap measured about 10–12 MiB
of non-heap payload, and a real wrapper adds Python probes and shims,
tar, and gzip on top of a tree that stays full. A payload that would
leave under 32 MiB of build refuses as
`build-mount-memory-under-reserve`, on the runtime reserve's terms,
rather than trimming the reserve to make a small declaration plan.

This is a contract, and the issue shouldn't claim more than that. No
cap can promise ENOSPC against any heap, because a heap that fills the
cgroup on its own leaves nothing for tmpfs pages to charge against.
What farmd promises is the split: a leg whose tree fits the cap and
whose other unreclaimable memory — heap, init, slab, and the bytes in
`/tmp`, `/test`, and the other tmpfs mounts, all in the same cgroup —
stays inside the reserve meets a clean ENOSPC with its evidence phase
still able to run. Declaring tree plus heap as one sum isn't enough by
itself, which the guide and operations now say, and a wrapper's
`oom_score_adj` volunteering stays worthwhile for the leg that
outgrows its reserve anyway. Farmd deliberately doesn't deduct the
other tmpfs ceilings from `/build`, either. Those ceilings aren't
reservations, and a profile naming both `/build` and `/test` would be
left with almost nothing for the tree it's mainly there for; the bytes
a job actually puts in them count against the reserve, and that's the
honest statement.

Inodes are the one bound farmd can't reach. A size cap alone doesn't
bound slab: empty files OOM'd a 512 MiB throwaway cgroup under a 256
MiB tmpfs with 132 million inodes on offer, where one inode per page
stopped the same leg at a clean ENOSPC with 60 MB of slab. I therefore
wrote `nr_inodes` into the flag first, and the disposable governed run
refused every leg at exit 125, because Podman 5.8.5 calls it an unknown
mount option on `--tmpfs` and on `--mount type=tmpfs` alike, in every
spelling I tried against a scratch image. Doctor states the caveat
instead of the code claiming a bound it can't set, and the proof below
ran the slab runaway as a documented negative leg rather than leaving
it as arithmetic.

Config didn't move at all, which is the point of deriving the size. The
bool is still the whole field, a default record is still byte-identical,
reaping still validates what it validated, and HTCondor still refuses
the mount on both surfaces. A reserve knob would have been a second
declaration on a profile shared across legs whose heaps differ, and
nothing would key it in the manifest. Where the refusal lives does
matter, though. Admission decides it from the profile and the
declaration alone, before the claim, because a governed payload loses
the runtime reserve first and the same job may still fit an ungoverned
worker; `plan` rechecks it before preflight as could-not-run, with no
record and no runtime call. Doctor has no job and so no payload, so its
line states the formula, the inode caveat, and the refusal's name
without calling a profile unhealthy for a declaration nobody made
yet.

`writable_rootfs` names
`--read-only=false` and needs an identity. Merely omitting
`--read-only` would have let a settled `read_only=true` keep the root
read-only while doctor called it writable. Its overlay layer sits in
the image store, outside the governed disk declaration, and doctor says
so in words. `/build` spends declared memory rather than declared
disk, which doctor also says, since a disk declaration sized for a
build tree now buys nothing. That unbounded overlay is the weakest part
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
and the disposable governed proof ran the writable direction under a
planted `read_only=true` beside host namespaces, privilege, settled
mounts, devices, volumes, environment, capability, and proxy keys. All
of it came back farmd's shape, network included.

Only one shape runs an identity: governed rootless Podman at network
none, for named trusted submitters. An unmapped worker can't reach
outputs or residue in a host work directory, while an ext4 image is
deleted whole whatever ownership is inside it, and retention's
`remove_dir_all` already swallows its error. Host, Docker, and the OCI
runner, egress or host network, an ungoverned worker, a device beside
it, HTCondor in `attrs` and the wrapper, and `CONTAINER_HOST` each
refuse by name where each shape is decided — config load, admission,
`plan`, and the HTCondor surfaces — with no fallback to keep-id.
`/build` alone is wider, on the empty mounts' terms, because a tmpfs
carries no host bytes and no device; HTCondor still refuses it. A submitter still names only a profile; no identity, capability, or mount field exists on the wire.

The host gets a probe rather than a hope, and its two halves share one
name each across doctor, admission, and every attempt. The ranges half
also covers
candidate (b) in #3069 farmd-single-id-userns, a worker with no ranges
at all. The poll loop's cached snapshot reads `/etc/subuid` and
`/etc/subgid`, bounded, before it claims anything, so admission refuses
a box that can't cover the size without burning an attempt and no NSS
lookup happens under the accounting lock. The lookup itself is
`getpwuid_r`, because attempt threads probe at the same time. Each
attempt rechecks both halves, so ranges removed in between are
could-not-run instead of a Podman exit reported as the job's failure,
and that failure invalidates the cache. Both files key on the user, several ranges sum, a
malformed own line fails closed, and ranges held only in a directory
service refuse by name. Own ranges may not overlap each other, by name
or by number: summing a duplicate twice would pass a box `newuidmap`
then refuses.

The second half is the worker's `TMPDIR`, which the proof found by
failing every identity leg at once. Podman creates an
`intermediate-mountpoint-<uid>.<n>` under `TMPDIR`, or `/tmp` where
that's unset or empty, and crun opens it after entering the
subordinate namespace, where the worker isn't mapped and
`DAC_OVERRIDE` doesn't help with an unmapped inode. The proof worker
inherited a scratch `TMPDIR` under a mode-700 ancestor, so identity
alone died in crun with `Permission denied` while keep-id passed, and
the worker reported that exit as the job's failure. Moving only the
worker's `TMPDIR` to a traversable directory made all eight variants
pass, which is the discrimination. A standing systemd worker with
`TMPDIR` unset wouldn't have hit it, but a worker started from a
private scratch root would, and the suite's own private run root is
mode 700 by design. Farmd therefore requires an absolute directory the
worker can write, with other-execute on its whole resolved ancestry.
Resolving first means a symlink doesn't launder a private ancestor,
root first means the refusal names the directory the kernel would meet
rather than a nearer one behind it, and a relative path refuses because
doctor, admission, and a Podman spawned in the attempt work directory
would each resolve it somewhere else. Plain profiles aren't probed at
all. This is deliberately not a DAC evaluation: farmd doesn't read
ACLs or work out which subordinate ID container root lands on, so a
directory an ACL would have opened still refuses with the remedy in the
message, while an LSM policy or a FUSE mount without `allow_other` can
still refuse a path whose modes look open. Doctor prints the mapping,
the totals, and the temp directory it probed, states the FUSE and
bounding caveats beside them, and starts no container.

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
real, empty `/test` directory, neither a symlink nor a volume. Podman
did create a missing `/build` mountpoint under a read-only root in a
scratch check, but an image that carries the directory doesn't depend
on that. Farmd sets no environment variable for the mount,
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
findutils gets its DejaGnu logs (the `.sum` summaries beside the
`.log` files, since a `*.log` find pattern alone misses them), and tar
and sed keep their config and test-suite logs.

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
Build-Date as an observed one. Kernel inode times on tmpfs, FUSE, and overlay
stay real, so a faked past can trip GNU make's clock-skew warnings and
rebuild loops. Fakeroot is itself an `LD_PRELOAD`, so preload order under
`dpkg-buildpackage` needs a live check, and static binaries and direct
syscalls bypass the intercept entirely. The expected-hash gate doesn't
move for any of this.

The profile manifest is schema v3 with `SANDBOX_VERSION` 5, carrying the
identity, capabilities, the writable root and `/build`, the empty
mounts, and whether the profile is governed, unconditionally. Sandbox 3
changed every fingerprint once, default profiles included, and 4 changed
them again without moving a default profile's argv. The golden
vectors come from a separate Python encoder that was checked
against the v2 vectors it replaces, the v3 vectors the
empty mounts superseded, and the sandbox 3 vectors before 4 was taken.
Those mounts absorbed into v3 rather than
taking a v4, since they folded in before this landed, but `/build` moving
from a FUSE bind to kernel tmpfs came after sandbox 3 landed in 0.16.0, so
the recipe version moved even though the bool kept its place in the
encoding and nothing is wired to a cache yet; both
constants' descriptions name them now, the field is required in the
record, and an empty list encodes as a zero count. The reserve gets the
same answer, and it's worth saying why that one isn't automatic. Moving
the cap below the payload changes the statfs a job can read, so the
formula is exactly `SANDBOX_VERSION`'s business; sandbox 4 had already
landed in 0.17.0 with the whole-payload cap when the rerun moved it, so
the recipe is 5 even though the encoding didn't move at all, the encoder
reproduced the sandbox 4 vectors exactly before 5 was taken, and the
constant's description now says the next change to that formula bumps it
whenever it comes. A job with `/test` observes a different filesystem
from one without it, so it can't inherit that job's result. Neither
mount's size travels in the record, because farmd derives both from
payload memory, the job manifest keys the declaration, and `governed`
says whether the runtime reserve came off it first. Validation refuses a
governed shape on its own as well, so
governed Docker and governed Podman at egress, host, or `re-gateway`
have no hash even where no identity rides along. Fingerprinting
separates profiles rather than kernels: the
host's ranges, the FUSE stack's chown and ACL answers, and whether
overlay ID-maps or copies stay undeclared, so cache wiring has to settle
that before crediting a result across boxes.

## What the live proof measured, and what it still owes

The disposable governed run happened in scratch storage on a real box,
changing no standing worker, and its scratch is gone. The identity half
passed on the terms this issue asked for. Both maps read
`0 <subordinate> 65536` with the worker nowhere in them, root setup
created the builder and dropped to 1000, and capabilities were recorded
at worker, container, and builder layers for #3069
farmd-single-id-userns: `CapEff=CapPrm=00000000000000fb` at root, both
empty at the builder, and `CapBnd` still `fb` there, which is the
bounding correction above rather than a failure nobody named. The old
wording here asked for no capabilities in either set, and it was wrong
about what the shape can deliver without `SETPCAP`. Named-user and
named-group ACL entries for mapped IDs set and read back, loopback was
up and answered on every advertised address, AF_ALG bound and hashed,
checkout readability held as root and builder, cgroupfs was owned by
the mapped subordinate root with custody and removal proven, outputs
owned by root, a system user, and the builder collected at 644 and 600
alike, 0077 residue deleted cleanly, and a second container from the
same image started faster than the first. A keep-id profile shared the
store without trouble, and the planted settled config came back farmd's
shape in every key. `/test` started empty and writable at 1777 on both
attempts, a script and a copied binary ran there, and a nested
namespace mounted a fresh tmpfs over a marker that was back after exit.
Overlay growth reached 159 MB in the store with `df` still reporting the
full host filesystem, which is the unbounded-overlay warning measuring
exactly what it claimed.

Three things didn't come back as designed, and they've each changed
something rather than joining a list of caveats nobody acts on. The
private `TMPDIR` ancestor is now a named host probe, above. FUSE
permission behaviour moved `/build` to kernel tmpfs, above, and it also
answers the ACL question this section used to pose: mapped ACL entries
didn't refuse, they simply weren't enforced or inherited on `/work`, so
the provision question was real and the answer is to build where the
kernel decides. A fresh procfs is the third, and it hasn't got a field.
The nested PID namespace couldn't mount one at `/proc`, at another path,
with `subset=pid`, or through `--mount-proc`, because Podman's masked
and read-only overmounts leave the existing procfs less than fully
visible; tmpfs, overlayfs, and bind worked in the same namespace, so
the refusal is proc-specific, and sysfs refused too. A scratch check
afterwards found `--security-opt unmask=/proc/*` fixes procfs for
keep-id and identity alike, including mounting over `/proc` itself,
while sysfs stays denied even under `unmask=ALL`, with a network
namespace added as well. Unmasking isn't free, though. The keep-id job
could read the worker's `/proc/keys` metadata (95 lines, not printed),
interrupts, and ACPI tree, although kcore and timer_list stayed
unreadable and sysrq and the sysctls opened for writing still refused.
An outer `proc-opts=subset=pid` also allows the nested mount, but it
takes cpuinfo and meminfo from the outer job and the nested full procfs
exposes the same keys. Farmd therefore doesn't unmask by default or
behind an existing field. A validate job that needs its own procfs
needs a closed, opt-in profile decision that names that exposure, and
it should settle sysfs at the same time rather than discovering it next.

The governed rerun took the list that paragraph used to owe. `/build`
started empty at 1777 on kernel tmpfs and was empty again on the second
attempt, the builder got permission denied where `/work` still said
yes, default ACLs reached new files and directories on the tmpfs, and
a setgid directory's new file came out with the group's ID. The private
`TMPDIR` refused by name in doctor, in admission without an attempt
directory or a burned attempt, and in `plan` as could-not-run where the
ancestor went private under the probe cache, while a plain profile on
the same worker ran fine. Evidence copied to `/work` before exit
arrived, and only the deliberate absent name sat in `missing_outputs`.
The one claim that didn't survive is the cap, above: ENOSPC on `/build`
wasn't something a governed job could reach, and the wrapper's OOM leg
returned its log and result while losing the detail tar, the mangler
log, and the package.

A disposable governed run then measured the reserve on its own terms,
with throwaway state and store, one scratch image, and the planted
settled config, touching no standing worker. At a 512 MiB payload the
cap read 87,382 blocks against `memory.max` 536,870,912, and filling
it beside a 128 MiB heap gave "No space left on device" at the cap with
`oom_kill 0` and the evidence phase — gzip, tar, a Python process, a
copy out — running while the tree was full and the heap was still
alive. Filling it with 87,332 single-page files beside a 64 MiB heap
stopped at errno 28 with 80,268,744 bytes of slab and no OOM, which is
the leg a quarter-payload reserve wouldn't have survived, and the
rerun's own 384/256 shape with its 64 MiB heap is clean at the floor.
The wrapper's old OOM bundle now exits 1 with no OOM and everything it
produced, against exit 137, `oom_kill 3`, and five missing outputs
before; only the staging listing it didn't request is absent. A
declaration the reserve would swallow refused in admission by name
with no new attempt directory, and a plain profile at the same size
ran. The negative legs matter as much. A 256 MiB heap past the reserve
still met the killer (`oom_kill 1`, the heap child), and a runaway of
empty files spent 532,968,472 bytes of slab and lost its fill child and
then its evidence Python, which is the inode bound Podman won't carry.
Init survived both because the child volunteered, and I haven't claimed
either leg as ENOSPC.

What still owes is narrower than it was. None of this is a package
build, so debhelper finding `dh_gencontrol` through PATH in a real
sequence, fakeroot and libfaketime composing, a whole mangler log, and
a real tree-and-heap ratio against the reserve all want the bulk rerun.
Libfaketime checks ride where a leg names that option.
Kernel skips get counted by test name rather than argued away, and the
proof shortened that list honestly: AF_ALG works and ACL inheritance
works on tmpfs, so openssl and acl shouldn't carry skips at all, while
there are no loop devices and e2fsprogs loop tests still need their
exact names from the recipe. A leg that next fails for missing fakeroot
is an image recipe fix. Grep remains a toolchain comparison, not
something this shape claims, but the coordinator still scores it: from
the produced `.buildinfo` and the image package list it names the first
package that differs from the expected buildinfo, or it says plainly
that none does.

# Acceptance Criteria

- A profile naming none of the fields writes a byte-identical record,
  and Docker and host argv didn't move. Default Podman argv is the exact
  vector the device test pins, isolation flags included, because sandbox
  3 moved it once on purpose.
- The identity argv is the generator's mapping exactly, capabilities
  sorted after the drop, `/build` as one kernel tmpfs flag capped below
  the payload memory by the heap-and-init reserve, governed at the
  floor and ungoverned at the crossover, and a planted settled
  containers.conf can't undo its namespaces, limits, mounts, or
  environment, with seccomp staying the operator's settled default.
  The reserve's arithmetic is
  pinned at the floor, the crossover, and the third itself; a payload
  it would swallow refuses as `build-mount-memory-under-reserve` in
  admission without accounting or an attempt directory, where the same
  declaration still admits ungoverned, and again in `plan` with no
  record and no runtime call. Recorded identity and capabilities are
  validated before reaping trusts them.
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
  The temp directory probe covers
  unset and empty, other-execute alone, a mode-700 ancestor and
  directory, a symlink into a private tree, the first barrier where two
  refuse, and relative, absent, dangling, file, and unwritable paths.
  Admission refuses either half from its cached snapshot without burning
  an attempt, `plan` rechecks as could-not-run and invalidates the
  cache, doctor exits nonzero by name, and a plain profile on the same
  private `TMPDIR` still plans and stays healthy. Doctor also states
  the FUSE `/work` and bounding-set caveats, with no residual warning
  where no capabilities were granted.
- A failed job returns its declared compressed build log and plain test
  logs, with the plain log bigger than the whole artifact cap. Every leg
  declares the image package list, its `.buildinfo`, the full
  pkgbinarymangler log, and the translations tarball, diffutils and
  procps keep their staging listings, and the coordinator checks
  `missing_outputs`.
- The disposable governed proof above is recorded pass or fail, and a
  failure names the shape it refuses rather than degrading silently.
  That run is recorded, and so are the tmpfs `/build` governed rerun
  and the reserve run that followed it: a full tree beside a heap, a
  tree of single-page files, and the reserve floor each meet a clean
  ENOSPC with the evidence intact, while a heap past the reserve and a
  runaway of empty files are recorded as the OOM legs they are. The
  nested-procfs decision is the part still open, and it isn't claimed
  from the scratch checks.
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
