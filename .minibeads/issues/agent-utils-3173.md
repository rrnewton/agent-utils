---
title: 'farmd-readonly-input-mount: a declared read-only input beyond the two binds'
status: open
priority: 2
issue_type: feature
labels:
- farmd
created_at: 2026-12-17T21:00:00Z
updated_at: 2026-12-17T21:00:00Z
---

# Description

A container attempt gets exactly two host bind mounts, the work directory
writable and the verified checkout read-only, beside tmpfs farmd names
itself. The lane behind #3172 farmd-controllers-missing also needs a
declared read-only input the job can read where it already lives: a tree
too large or too slow to ship in the bundle on every attempt, which the
operator would name in the profile rather than a submitter asking for a
path.

This is filed as design rather than shipped beside #3172, and the reason
is content identity rather than the mount flag. A read-only bind of a
host path is a few lines of argv. What those lines would quietly do is
hand a job bytes no declaration pins, so two runs with one fingerprint
could read different inputs, a cache entry could be earned against a tree
somebody later edited, and neither the reason nor the manifest could say
which input ran. The manifest already has the honest shape for this:
`InputRef` mounts content at `/checkout` or under `/inputs/`, keyed by
content hash and size, with the bundle bytes keyed beside the commit
because history is observable. A host path doesn't arrive with any of
that, so the field has to decide what it hashes before it decides what
it mounts.

## The decision to make first

There are two coherent shapes, and a third that looks easier than it is.

1. **Content-addressed input, materialised by farmd.** The job declares
   an input by content, farmd fetches or finds it in a store it owns,
   verifies it, and mounts it read-only under `/inputs/<name>`. This is
   the manifest's own design and it keeps fingerprints truthful. It's
   also the largest of the three: a store, a fetch path with its own
   bounds and custody, retention, and an answer for a tree that only
   exists on one box.
2. **Operator-pinned host tree, fingerprinted by declaration.** The
   profile names an absolute host path plus a digest the operator
   supplies, and farmd verifies that digest before admission or refuses.
   Verification is the expensive part, since hashing a large tree per
   attempt gives back the cost the mount was meant to save, so the
   design needs a bounded cache keyed by something stronger than mtimes
   and a named answer for a tree that changes mid-job. A digest farmd
   trusts without checking is worse than none, because it reads as
   proof.
3. **A trusted, unkeyed mount.** The profile names a path, the manifest
   records that the profile is uncacheable and can't claim a
   verification replica (the host profile's own terms), and the reason
   says an undeclared tree was readable. This is honest and small, and
   it may be all the reporting lane needs. It still needs somebody to
   choose it out loud, because it gives up cache and quorum for every
   profile that takes it, and the next lane will want the keyed version.

Whichever shape wins, the mount itself needs the treatment the other
grants got. The in-container path comes from a closed rule rather than
config, so nobody names `/etc`, `/work`, or a nested spelling that
normalises into one. The source is absolute, resolved through its
symlinks, and refused where it overlaps the state directory, the bundle
cache, an image store, a token, or another mount, with a refusal for a
source that moves between the check and the spawn. Read-only has to mean
the bind is read-only and the job can't remount it, which dropped
capabilities should already give and a disposable container should prove
rather than assume. Devices, an identity, widening grants, a service,
governed profiles, and HTCondor each need an answer, since a subordinate
mapping changes who the tree's modes admit and a scheduler wrapper can't
promise the same host tree at all. Trusted submitters look likely,
because a host tree is operator bytes handed to job code and its contents
can travel back in declared outputs.

# Acceptance Criteria

- [ ] The operator picks one of the three shapes above, with the cache
  and quorum consequence stated. Nothing ships a path field before that,
  since removing an unkeyed mount later is harder than waiting.
- [ ] The chosen field refuses by name at config load, admission, plan,
  doctor, manifest validation, reaping, and both HTCondor surfaces, on
  the terms the empty mounts and devices already set.
- [ ] A disposable container proves the tree is readable, isn't writable,
  can't be remounted writable, and doesn't alias anything under `/work`.
  A default profile's argv and record don't move, and the bind count a
  test pins says which profiles get three.
- [ ] The guide says what the mount does to reproducibility in the same
  words the manifest uses, so a coordinator can't read a warm tree as a
  hermetic input.

Until then the workarounds are the ones that exist, and they're worth
naming because neither is good: put the input in the bundle and pay the
transfer per attempt, or bake it into the digest-pinned image, which
pins the bytes properly and makes every input change an image build.
