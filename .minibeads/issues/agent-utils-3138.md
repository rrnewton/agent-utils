---
title: 'htcondor-submit-adoption: adopt a lost submit by FarmdJobId, batch the schedd query, fence uploads, keep timings'
status: closed
priority: 2
issue_type: bug
labels:
- farmd
created_at: 2026-12-16T21:09:23Z
updated_at: 2026-12-16T21:58:00Z
closed_at: 2026-12-16T21:37:00Z
---

# Description

[galaxy_preview_int] Four correctness defects in farmd's HTCondor backend
(`rs/farmd/src/htcondor.rs`), under #3008 job-farm-prototype. The sharpest
is the unconfirmed submit: the backend writes its durable record first and
calls the schedd second, deliberately, but the idempotency lookup never
looked at the recorded cluster, so a repeat after a failed, timed-out, or
unparsable `condor_submit` returned duplicate success for a job that might
not exist, or might exist and be running. Nothing adopted the job back by
`+FarmdJobId` even though every submit file already carries it, spool
errors left no recorded reason, and cancel could only refuse.

The other three are quieter. `queue` ran one serial `condor_q` per
non-terminal job under the transaction lock, each call able to spend the
whole command timeout, so concurrent verbs timed out on the lock exactly
when an operator wanted them. `promote_upload` built its fenced attempt
from the worker's own `intent.generation` and reported that same value as
current, which meant both quarantine checks compared the claim with
itself, against the contract's instruction to build the fence from the
lease record. And the execute wrapper discarded the materialisation
timings it had just measured, so HTCondor attempts carried no phase
accounting at all.

# Design

Every client verb fetches the ads it needs in one batched `condor_q`
before taking the lock. The constraint names the FarmdJobIds, which is
what makes adoption possible, and ORs in each recorded cluster.proc
besides, because by id alone an ad naming somebody else would simply
look gone. Each queried record carries a fingerprint of itself, so an ad
can only reconcile the record it was fetched for: a job that appeared or
changed in the window isn't terminalised or overwritten, and cancel
refuses to act on an ad it couldn't reconcile. A failed batch fails the
whole verb by the tool's own name, with nothing mutated and no serial
fallback to mask a schedd that won't answer.

One FarmdJobId match adopts, several refuse as
`scheduler-ambiguous-submission` without picking a winner, and none
refuses a repeat as `scheduler-submit-unconfirmed` with the stored
reason. Farmd doesn't resubmit on zero matches, because absence now isn't
proof the job never ran: it may have run and been purged, its transaction
may not have landed yet, or the config may now name another schedd, and an
intact spool distinguishes none of those from a clean refusal. The upload
fence comes from the coordinator's record, restored verified uploads
included, and wrapper timings ride the result file into the attempt in
the reference worker's shape.

# Acceptance Criteria

- [x] A landed job whose id was never recorded adopts on read, repeat, and cancel.
- [x] An unconfirmed repeat refuses with the stored reason and resubmits nothing.
- [x] Two FarmdJobId matches refuse by name on every verb.
- [x] Spool failures record their reason on the durable record.
- [x] `queue` asks the schedd once for several jobs, outside the lock.
- [x] A changed, new, or newly terminal record isn't overwritten by a stale ad.
- [x] An upload intent naming another generation refuses and spends nothing.
- [x] Wrapper setup, run, and collection timings reach the attempt record.
- [x] A result file without timings still parses.
- [x] The batched constraint and adoption are proven against a real pool.

# Notes

[galaxy_preview_int] The fake schedd in `rs/farmd/tests/htcondor.rs`
recognises the constraint narrowly and really applies it, filters both
query tools by `-attributes`, and counts invocations, so wiring drift
fails there. A disposable HTCondor 26.1.0 pool has since judged the
adoption paths, and the scripts and logs are in
`ai_docs/reports/research/2026-12-16-farmd-htcondor-adoption-pool/`
rather than in somebody's scratch. The case that mattered most is worth
stating plainly: `FarmdJobId` is undefined on a job that never carried
one, yet the recorded-cluster clause still surfaces that ad, so
`scheduler-protocol` survives contact with a real schedd instead of
degrading into "gone". Farmd's own submits supplied the unconfirmed
records through a shim that really submitted and then lost the answer,
and they adopted on read, on repeat with no read in between, inside the
one counted `condor_q` a mixed queue made, and on cancel. While two
jobs carried one id the record refused as
`scheduler-ambiguous-submission`, a zero-match repeat refused with
nothing resubmitted, and the adopted cross-host job ran to success on a
second host over direct IPv6 through CCB, with teardown leaving no
containers, units, or listeners on either box.

That's the cases those runs asked, not every case the code can
generate. Two ads at one cluster.proc stay fake-only because a real
schedd won't produce them, and nothing measured scale. One question
stays open besides, and closing this issue shouldn't lose it: nobody
killed `condor_submit` mid-transaction, so how a transaction settles
when its client dies before the reply is still unobserved. The report
and the guide say so where they claim the rest, and #3151
htcondor-mid-transaction-death tracks that question now, allocated
during assembly where the whole stack was visible.
