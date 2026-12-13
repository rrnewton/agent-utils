# farmd: image GC is metered by a bounded cache filesystem

Status: contract landed, nothing wired (#3008 job-farm-prototype).
`rs/farmd/src/image_gc.rs` carries the policy, the proved cache
filesystem, the runtime seam, and the collection pass, with the policy
unit-tested beside the controller and the mount proof in
`rs/farmd/tests/image_gc.rs`. No runtime adapter, pull path, worker
pass, or doctor line calls it yet; the worker still never pulls and
prunes nothing, so nothing here deletes an image today.

## Why not LRU arithmetic

The earlier container note left image eviction to a scheduler's
LRU-by-count with farmd holding only a disk-budget guard, and named
the residue itself: a count is not bytes, and a guard that cannot
evict must say what it does at the bound. Summing image sizes in farmd
answers neither. Image sizes double-count shared layers, so the sum
is not what the store holds and one image's size is not what removing
it reclaims; a partial pull, runtime metadata, and anything another
writer landed are in none of farmd's records; and a quota in
configuration bounds nothing against a runaway pull or a farmd bug.
Kubelet's shape is the settled answer to exactly this, and this slice
takes it whole: a filesystem whose usage is the meter, high and low
thresholds with hysteresis between them, a minimum age, pinned and
in-use images exempt, and least-recently-used order for the rest.
LRU decides *which* image goes next, never *whether* or *how much*.

## The bound: a dedicated filesystem sized to a quota

The image store lives on its own filesystem — a loop file, a volume,
a partition; provisioning is an operator or helper act, like the
registry credentials — sized to the operator's quota and mounted at
the store root, which is the executor's existing `storage_root`.
That root is podman-only today, so this bound is too until another
runtime gets a farmd-owned store; and it is not the governor's ext4
job-disk image — governed workers are host-only, and a per-job quota
filesystem is not a shared image cache.
`CacheFilesystem::verify` proves it from the mount rather than the
configuration: the root is an absolute directory in its own right (a
symlink proves nothing about its target), its device differs from its
parent's, it is farmd's own uid at mode 0700, and `statvfs` capacity is
no larger than the quota. A plain directory on the host filesystem, the
host root, a shared world-writable mount, and a filesystem larger than
the quota refuse by name. Every later reading re-checks device, inode,
ownership, and capacity, because an unmounted cache leaves an empty
directory on the host filesystem and pulling into that is precisely
the unbounded store this exists to prevent.

A project quota on a shared filesystem is deliberately not credited:
configuration saying one exists is not proof, and `statvfs` does not
report one portably. A slice that proves one with `quotactl` adds that
bound beside this one, judged by the same refusals. Until then a box
that cannot provision a filesystem keeps today's behaviour — operator
store, farmd never pulls or prunes — rather than a cache bounded by a
claim. Inode exhaustion is contained by the same filesystem but is
not a collection trigger here; if a store is ever seen to wedge on
inodes, that is a measured second meter, not a guess added now.

## The pass

`ImageGcPolicy` defaults to kubelet's numbers: collect above 85% of
the cache filesystem, stop at 80%, never collect an image used within
two minutes, no maximum age unless the operator sets one. Usage is
`statvfs` capacity less free blocks (reserved blocks count as used),
compared in exact integer arithmetic, strictly over the threshold —
at 85% exactly nothing happens. The five-point gap is the point: one
threshold would collect a little on every pull.

A pass re-asks the runtime for the inventory before each removal and
re-reads the filesystem after it. That ordering is the design, not an
implementation detail: an image that came into use mid-pass is seen
before it can be chosen, and whatever a removal actually reclaimed —
unique layers only, whatever the runtime reported as the image's
size — is what the next reading says. Reported sizes are carried for
records and read by no decision; the test that pins this has a huge
image reclaim almost nothing and a tiny one finish the pass, which
size arithmetic gets wrong in both directions. Candidates are
least-recently-used first, digest as tie-break, excluding:

- **pinned** images, an operator pin and nothing else — merely being
  a configured profile image is not a pin, or a superseded profile
  could never be collected;
- **in-use** images: live attempt containers and claims in flight.
  An adapter that cannot tell fails the inventory rather than guessing
  `false`, and the runtime refusing an in-use removal is a recorded
  per-image failure the pass goes on past, a second check working;
- images inside the **minimum age**, so a just-pulled image is not
  collected by the pressure its own pull created. A future-dated
  last use reads as age zero, protected, never as ancient.

An optional **maximum age** sweeps long-unused images even without
pressure, still pinned- and in-use-exempt. A corrupt inventory —
duplicate or malformed digests, more than the cap — collects nothing
more. A removal the runtime claims but keeps listing is attempted once,
so no runtime behaviour loops the pass. `high_percent` must be under
100, which usage can never be over. The runtime adapter reports its
store root and the store refuses one rooted anywhere but the proved
filesystem; removal is never forced and refuses an image any container
references, failing closed. Claim, pull, and collect serialise through
the one store — an admitted pull holds its borrow until recorded, a
claim is recorded in-use under the same lock — and a pass that fails
after a removal returns the partial report with the error, so recorded
digests never diverge from the store.

When candidates run out above the low threshold the report carries
the removals already made plus `image-gc-still-over-low` naming the
bytes and how many images were pinned, in use, young, failed, or
already attempted: the pass succeeded, the cache is wedged, and an
operator needs to know which knob or pin wedged it.

## Admission at the bound

The guard's answer is now sayable. A cold pull over the high
threshold refuses (`image-cache-over-high`) until a pass has made
room; a declared unpacked size larger than `statvfs` available —
what an unprivileged writer may actually write, not capacity less
used — refuses before the transfer. An undeclared size under the
threshold is admitted, because the dedicated filesystem contains the
`ENOSPC` an unknown or lying size earns: the job could-not-run, the
host disk was never at risk. Warm starts refuse for none of this. No
projected-threshold arithmetic: a pull may cross the high threshold,
and the next pass is what that threshold is for.

## One authority per store

This collects a farmd-owned store only. A store a scheduler manages
with its own eviction — the HTCondor shape the container note
describes — must not also be collected here, or two policies delete
against each other's records and each one's last-used is a lie. The
bounded filesystem and pull admission still apply to such a store,
because a count-based LRU is still not bytes; which side evicts is
decided per store at wiring, recorded, and never both. The spike
check that observes scheduler LRU now also records which authority
that store ended up under.

## Wiring slices

1. Runtime adapter for the isolated Podman store: inventory of only
   digests farmd recorded (never a runtime-wide listing), last-used
   persisted beside the store and stamped on pull and start, in-use
   from live attempt containers and claims in flight, removal of
   exactly one digest and never a prune. Acceptance: an unrecorded
   image in the store is never named, let alone removed; a running
   attempt's image survives a pass at any pressure.
2. Worker pass and configuration: policy and quota in worker config,
   the filesystem proved at startup and on every pass, a throttled
   periodic pass plus one before a cold pull, the report and refusal
   in doctor and the worker log. Acceptance: an unmounted cache
   refuses claims that need a pull instead of filling the host disk;
   a wedged cache names its pins in doctor.
3. The pull path this presupposes, under the container note's rules
   (digest only, credentials in the runtime's auth store, cold cost
   measured), with `admit_pull` in front of it and a pull stamp
   behind it. Until it lands, collection has nothing farmd pulled to
   collect, which is why this contract is unwired rather than
   half-wired.
4. A live gate on a provisioned cache filesystem: fill it past the
   high threshold with recorded images sharing a base layer, watch
   one pass land at or under the low threshold by `statvfs`, and a
   pull that cannot fit fail inside the cache with the host
   filesystem untouched. A tmpfs sized to the quota is an honest
   stand-in for the bound and the meter; it proves nothing about a
   real runtime's layer sharing, which the gate must observe rather
   than assume.

Decisions needing the owner: the default quota and thresholds for a
donor box versus an owned one (85/80 of a dedicated filesystem is
safe anywhere, but the quota is the real promise to the box's owner);
whether a maximum age is set by default; and whether current profile
images are pinned by the operator's configuration or merely kept
young by use.
