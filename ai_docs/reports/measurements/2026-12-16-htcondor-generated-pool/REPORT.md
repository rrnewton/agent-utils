# A generated farmd HTCondor pool, run once on loopback

[galaxy_preview_int] The disposable run behind #3139 htcondor-standing-pool,
recorded so a reader doesn't have to take a commit message's word for it.
It proves the generated whole on one host over loopback. It doesn't prove
cross-host routes, tunnels, clock skew between hosts, or load, and nothing
standing was started or switched.

## How it ran

`proof.py` beside this report generated the pool from a strict inventory,
split every config, unit, script, and backend file mechanically on the
templates' own file markers, and ran the units' `ExecStartPre` and
`ExecStart` itself rather than through systemd. The one hand adaptation was
a host fact rather than a template change: the tool shims got this host's
Podman storage environment, because farmd clears tool environments and the
pinned Condor image lives in agent storage here. Node names and the work
directory were fresh, ports were checked free first, and teardown killed
every process group the driver started and listed what remained.

The run that passed used farmd from the pool branch before the custody
fixes that followed it, HTCondor 26.1.0 in a digest-pinned image
(`sha256:b35bc44b…`), a scratch guest image the driver built, two execute
nodes of four CPUs each, and the templates' standing intervals. Later runs are recorded below with their commits; the first asserted run
used any non-empty listing and unchecked teardown calls, which the final
driver no longer does: both tiers
ready, the veto case clean, the primary job succeeding at one attempt with
custody proven (`gone: true`), no guest containers after it, and teardown
leaving none. One intervening run is worth naming, because it's what found
the custody cause: the starter had deleted the scratch under the wrapper,
Podman couldn't start, and the held envelope refused the primary job.
The pinned rerun below supersedes those runs as the record a reader
should trust.

## What it showed

- Both tiers reached ready through `pool-check`, with no reasons.
- Undecided work refused before anything was written. Internal work ran
  only on the internal node, and approved work pinned by label ran only on
  the approved-only node. The guest saw one pid, its own readable
  environment, and no family secret.
- A veto held a job idle with no attempts at all, and clearing it let the
  same job run.
- A long backfill job holding the internal node was evicted when a primary
  job needed the host. The launcher logged `launcher-evicted`, the primary
  job succeeded at exactly one attempt, and teardown left no guest
  containers.

## What it caught first

Three template defects failed earlier attempts of the same driver, and the
unit tests couldn't have seen any of them. Nothing created the Condor state
directories, so every daemon died on its log file. HTCondor suffixes the
real hostname onto the schedd name, so the generated backend couldn't name
it in advance. The coordinator spool sat outside the tree the server unit
mounts, so the schedd held every job for a missing working directory. All
three are fixed in the templates and the guide.

## The asserted reruns

The driver now asserts rather than logs: checked container listings with
the named backfill container as the control, exited guests counted, and a
teardown that records survivors, removes them, and then fails. The run
after the custody fixes listed `farmd-job-000004-227b0342255a61c8` during
backfill, saw the primary job succeed at one attempt, and left nothing.
The run after the nothing-spawned marker repeated that with
`farmd-job-000004-623e6ec0755bfd03`, an empty checked listing after the
primary job, and `teardown left [] []` before `PROOF OK`. The `gone: true`
in the primary record is the primary job's own custody; the backfill's
removal is what the empty listing proves.

Earlier asserted runs on 2026-12-16 used `e0d4d157`, which first
asserted containers, and `ae8a4bcd`, which added the named control and
checked teardown. Runs I didn't pin to a commit aren't evidence here,
however clean they looked at the time.

A separate exit-75 drill watched the spool every two seconds across three
profile-absent starts. Declared outputs never landed, which ruled out poll
windows and overwrite; naming the result and log as `+FailureFiles` then
brought each watched generation's reason onto its attempt. A poll that
misses two starts can still leave the earlier one `lease_expired`, since
ingest closes one generation from the spool.

## The pinned rerun

The run that counts used farmd at
`d14a0c7e624ad78c80e10ac8d2f15ae8d6d499f7`, on a clean tree, and it
ran whole on 2026-12-17 with HTCondor 26.1.0 in the same
digest-pinned image. Both tiers reached ready with no reasons. The
guest saw one pid and `family_hits=0`, a veto held its job queued with
no attempts and clearing the veto let that job run, and reclaim
recorded the backfill container by its full ID
(`1b82b6a20b716db8b0d05f70cf8addb678ad15c03d80973aad47e1d57a6dfb65`)
in a checked listing. The primary job then succeeded at exactly one
attempt, and the checked store afterward held neither that ID nor
anything else.

Exit-75 is asserted in the same run rather than in a drill beside it.
The driver removes `quick` from the worker config before submitting,
since profiles are static in the condor config, so the ad still
advertises a profile the wrapper can't find. It polls every two
seconds, and all three generations carry
`profile-absent: quick is not configured here` on their own attempt;
a `lease_expired` generation would have failed the run. That's the
watched-generations claim, not a promise about a poll that sleeps
past two starts. Checked teardown left `[] []`, and the log ended
`PROOF OK farmd d14a0c7e624ad78c80e10ac8d2f15ae8d6d499f7`.

The cross-host gate clears on this record. Cross-host routes,
tunnels, clock skew between hosts, and load still aren't proven by
anything here.
