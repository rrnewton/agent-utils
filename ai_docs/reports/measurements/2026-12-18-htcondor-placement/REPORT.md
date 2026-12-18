# Governed placement in a disposable HTCondor pool

One governed node and one ungoverned node ran foreground and
background work together on loopback, and all twelve cases passed.
This earns the placement mechanism in a disposable pool. It doesn't
lift `governor-scheduler-unproven`, switch any default, or say
anything about load, fair share, or a standing pool.

The run pinned farmd `38e1840f1ba9532d766fb362fe06d6f7d672295a`,
with a clean-archive binary hashing to
`c4f52d9fc66a208638fa36d9dd30ca3fe9a283e98a867610dbd7910c9f3ff840`
and HTCondor 26.1.0 answering from the schedd's own tool. The driver's default Condor
image digest, which the log itself doesn't print and `CONDOR_IMAGE` could have
overridden (the operator's run script didn't set it), was
`sha256:b35bc44b8852dd1fc8187aaad4103b385fd392edeb05bf4b9bb509e03187e6cf`,
the guest's was
`sha256:dc41ff7312b415a780b8759c57e222037c9194784515015922085ef2e81a3f84`,
and the operator's records beside the log carry the clean archive,
the whole suite at 300/300 with clean clippy, the twenty-second disk pause guard, the earlier attempts'
three findings, and the hand-repeated checks. Load sampled 58.95 at the start and 26.33 at
the end on 316 threads, which is a busy shared box rather than a hot
machine; disk had 656,802,680,832 bytes free at the start and
663,793,995,776 at the finish. No case asserts a performance
duration, though negative cases wait on a 55-second collector-stamp
advance with deadlines around them.

## What ran

Template cases and 59 generated ClassAd cases in the pool image's own
`classad_eval` came before any daemon, because earlier attempts had
each found one thing suites couldn't see: a cgroup file this kernel
doesn't offer, background bookkeeping in the wrong unit, and ClassAd
elvis binding tighter than multiplication. The live pool then judged
readiness from both `pool-check` and the ads themselves, refused
background work at submit where the profile hadn't consented, so that
job never reached `START`, and ran
background work beside a full foreground band. That last case is the
one a backfill shadow can't pass. The driver read `cpu.idle` from the
cgroup and nice 19 from a finished guest's own output, with `family_hits=0` over the
`/proc` environs the guest could read.

The background cap refused on its own before concurrency could
explain anything. The band moved from the floor to the ceiling and
matching followed, then presence stopped new work past the floor
while the resident survived. A missing fact and an invalid fact each
closed both startds, with ungoverned work running beside the missing
fact and only readiness shown beside the invalid one. Those legs stop
the launcher and hand-refresh the other file, since a running governor
would heal its fact in a second, so no fact turned invalid under a
living governor; each stale and snapshot leg below stops the
launcher the same way, until the snapshot leg's restart. The ads
answered an older unknown directly: HTCondor drops vanished cron
attributes, since the band and cap attributes read absent rather than
stale. A stale fact fell back to the active band on both startds,
torn and absent and stale snapshots each closed admission, and a
launcher restart cleared a fresh full snapshot instead of advertising
it behind a new stamp.

Reclaim ran twice through disk config drift, with the smaller
background backfill chosen first and the survivor keeping its
container through both rounds. The victim returned under a new epoch
both times with `max_attempts=1`, so displacement consumed no
attempt, and the schedd held exactly one cluster per epoch. A
hand-submitted garbage transfer reached the launcher beside a
resident and refused by shape, and raw fit refused at submit past
each named envelope without reaching `START`, and a frozen node stayed visible and governed at zero
while background work ran. The veto closed both ads with declared
totals at zero. The background probe isolates it as a matching
refusal, while the foreground probe stays joint with the frozen band.

Teardown was clean inside the verdict, with final container listings,
scopes, mounts, ports, process ids, and the governor lock all checked
rather than assumed. I repeated the port and container checks by hand
afterward, and the answers matched.

## What it doesn't show

Guests slept under synthetic totals and a file probe, with external
CPU never allowed to hold the ramp, so the run proves the band moves
and matching follows rather than real load holding it anywhere.
Concurrency isn't isolated live, since the third background job was
refused jointly; its own evidence is the generated `START` text and
the evaluator cases. Cron disagreement stays unit-owned, and no job
was released under the fallback, so fallback is an ad observation
rather than a matching claim.

The accounted leg exists and stayed off. Factors sat at 1000, request
carving is still raw for foreground work, and a benchmark can't be
told from ordinary raw accounting in that shape. Governed Condor work mounts no ext4 image whatever
`disk_quota` says, so disk in every case is admission accounting
rather than enforced storage. Drift reclaim earns one-victim prefix
selection, victim order, and attempt-free resubmission; a
multi-victim prefix and the nothing-displaces-first counterfactual
stay unit-owned, and it doesn't earn steady-state or memory shared-base
reclaim, a binding reserve-grown prefix, or a write quota, and
editing `disk_bytes` under a running node isn't endorsed. An old job
on a new node, a new job on an old node, and a binding host reserve
still owe live evidence. Custody removal order is code reading. One late
collector update can jump the stamp 55 seconds, so zero starts
doesn't guarantee two updates or a counted negotiation cycle. Disk
and memory floors were checked at the start.

The checklist the driver names didn't come into the tree, so the
driver beside this report isn't a self-contained recipe. It's the rerun's driver, which carries the first run's cases plus 1b,
with one host suffix in its collector fixtures replaced by `host.example`
and a strict-typing edit after the runs — annotations, renames, and
respellings — which an AST comparison showed changing no case,
string it sends, or branch. Tokens,
the pool key, probe files, and raw ads aren't here.

## The isolation rerun

A second disposable run at `64046c8f1705715fb8e7823ff84b1227170b9bb3`,
binary `fd908dc941b59d56bd4ae5060edab6d1ec6c594357250fc601524e9f21ce7c83`,
guest `sha256:23ca67ea53c228e231c188b4e3566b09aa7f487b1bef76b80966dbfa38a491e4`,
passed case 1b and all twelve placement cases again. Load sampled
28.51 at the start and 26.06 at the end, disk 660,779,155,456 bytes
free down to 652,999,766,016, and teardown was clean from the pinned
store its positive control had shown holding all four daemons. The
background startd couldn't find the foreground token directory,
passwords, server, or sister node, while its own token file and
shared config existed as controls. Writes to shared, capacity, and
the launcher directory came back read-only in both governed startds,
and `/usr` did in the foreground one. One generated shim, entrypoint
swapped, couldn't see the server passwords or the governed node. A
planted default volume appeared without the pin and vanished under
it, and both probed masters showed `CapEff: 0` with `NoNewPrivs: 1`.

Four failed runs came first. One found a fresh pool's missing shim
mount source, whose mode then had to be 700; the next kept only one
`ExecStartPre` in the driver; the third lost the collector race and
may never have gained a CCB address; the fourth couldn't see the
pinned store through ambient Podman. Undefined-identity
reachability, a real systemd ExecStop, SELinux, memory and pids
enforcement, and host-environment absence still aren't proven. The
planted leg proves pin semantics beside the suite counting pins, not
every site exercised, and the proof's hybrid store isn't sandbox
custody evidence.
