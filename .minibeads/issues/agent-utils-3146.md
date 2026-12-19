---
title: 'validate-spool-typed-request-design: argv stays home, enumerated fields travel'
status: open
priority: 2
issue_type: task
assignee: mu-shadow
labels:
- gate
created_at: 2026-12-17T01:27:17.385233574+00:00
updated_at: 2026-12-17T01:27:17.387835428+00:00
---

# Description

[galaxy mu-shadow] Design only, in ai_docs/plans/2026-12-16-validate-spool-typed-request.md. The evidence slices are done, and what is missing is the request: the ledger carries no argv, so nobody can rebuild a gate invocation after the fact, while farmd deliberately has no place to put one.

Gate.py spools what it ran on the lane host, a translator turns that into enumerated fields or refuses it by name, and SubmitBody.validate gets validated at submit, in the envelope, and again in the wrapper. Credited kinds are not in the first schema at all, so a submitter cannot upgrade a shadow by editing a label.

# Design

- The spool is bounded with its drops counted, argv never leaves the host, and environment travels as named fields in four buckets: modelled, recorded by hash, unsupported, and settled by the profile.
- The request names a profile and a pin set. It does not name an image, a snapshot digest, or a worker, because those are the worker facts to advertise and the receipt facts to record.
- ProfileManifest already hashes the image digest and the sandbox recipe, but ProfileAd carries only a name, classes, and a network mode. The advertisement gains the fingerprint, image digest, snapshot channel and held digests, and a cohort may pin a fingerprint.
- The snapshot digest stays outside the fingerprint, so a dependency bump does not throw away every warm pair. The channel holds immutable snapshots keyed by pin set, and the wrapper verifies every pin by hash before the lease.
- Build order keeps each step useful alone: spool with no reader, translator in report-only mode, advertisement fields, the typed request landed dark, and the sampler last because it is the first piece that can spend somebody else CPU.

# Acceptance Criteria

- A reviewer can staff the spool slice and the farmd request slice from this document without re-arguing the boundary.
- Open questions name what spool data has to answer, including the plan size cap and whether an engine override deserves an enumerated field.
- No code, no live submission, no credit.

# Notes

[galaxy mu-shadow] Design committed on the evidence stack, not landed. Document checks only; no broad validation ran.


[galaxy mu-shadow] Real spool evidence is in the design now. All
fourteen ordinary gates carried live-scope, and the coordinator's
direction is a venue that runs it: a disposable machine per attempt
with its own systemd and delegated root, proved by a no-skip drill
before sampling. The translator keeps refusing until then. Receipts
need compressed, hash-named retention under their own 512 MiB bound,
because they consumed nearly the whole spool bound.

[galaxy mu-pool] The HTCondor launcher fact is built on top of the
hermetic producer and the reference advertisement, as advertisement
only. A slow launcher thread publishes `capacity/manifests.json`
through `manifest::manifest_claim` alone, meeting HTCondor's
scheduler refusals on every reload and rotating its starting
profile. Every successful capacity-cron run emits `FarmManifests`
with its time, config digest, and current static identity (empty
where the fact doesn't judge whole, and never a veto on ordinary
work), and the parser fills `ProfileAd.manifest` from the
foreground partitionable ad alone, only where that identity still
equals the installed static ad. What remains is everything that would act on
a claim: the disposable proof with a real cron beside both startds
and wrapper re-derivation, a submit requirement, the lease itself,
and the cached and machine modes no configuration expresses yet.

[galaxy mu-pool] The giveback accounting is built dark, ahead of
matching. The wrapper result carries a typed, closed giveback
kind rather than a reason prefix, and the wrapper exits 0 for one
so Condor can't rematch it inside the cluster before the
coordinator sees it. The coordinator keeps the attempt, counts
givebacks job-wide with a ceiling of sixteen, and resubmits under
a per-node hold that a newer manifest publication or a capped
backoff releases, while an ordinary could-not-run still spends
its attempt and the background reclaim keeps its proved path.
Nothing emits a giveback yet, because the envelope carries no
expected claim; the claim itself, the matching requirement, and
the disposable proof (reuse and leftovers included) are still the
work that remains.

[galaxy mu-pool] Two gates on the matching slice, from the giveback
review, so they don't get lost between slices. Nothing may emit a
giveback in the standing pool until the manifest requirement rides
along with it, since a pinned job with no token or freshness term
would give back every mismatch it meets and the hold's early
release doesn't bound `FarmManifestsObserved` against `time()` on
its own. The disposable proof likewise still owes claim reuse and
partitionable leftovers, timed against both staleness bounds,
before anyone says the hold works there.

[galaxy mu-pool] The re-derivation is built dark, ahead of matching.
The envelope and the coordinator record carry the whole expected
claim in one typed field, copied into every spool so a giveback
can't return unpinned, and no submit path sets it. The launcher
judges it before the admission wait, through the manifest thread's
own resolver, so background work isn't reclaimed for a job the box
can't prove; the wrapper is the authority and derives it again
from its single config load just before the executor plan, with a
deleted image or profile and an unloadable config taking the typed
giveback while a veto, custody in doubt, an eviction, and a broken
pin keep their ordinary refusals. The coordinator only accounts a
giveback its record pinned. What remains is the matching
requirement itself and the disposable proof -- a real cron beside
both startds, drift in every term, reuse and leftovers timed
against both staleness bounds -- and the two gates above still
bind: no pin in a standing pool until that requirement rides along
with it.
