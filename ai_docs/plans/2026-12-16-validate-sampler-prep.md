# Sampler preparation: selection, drops, and adjudication

Design for #3153 validate-sampler-prep-design. No sampler exists after this
document, nothing submits, and no credit follows from it. The sampler is the
first piece that can spend somebody else's CPU, so its counting rules get
written while they're still cheap to argue with.

## One conflict to settle first

The plan treats a failure naming no step as a verdict-only stratum, a
candidate when the shadow comes back green. The receipt audit said an empty
`failed_steps` is unknown, and the comparator currently reads it that way
even when identity and `payload_started` are both present. Those can't both
stand.

The honest split is narrower than either. Identity plus a started payload
proves a command ran and failed without naming a step, which is the plan's
stratum. A missing marker never pairs, a spawn that raised has
`payload_started` false, and an older row has no marker at all. So the
comparator should read unknown only when it can't prove the payload ran, and
verdict-only when it can. The comparator and the
audit now carry that split together, because a cohort counted under two
definitions of red isn't one cohort. A local unknown is an exclusion that
doesn't consume its head, while a shadow unknown is a drop in the stratum
that sampled it; excluding it would let a worker that can't spawn validate
look perfect on the pairs that survive.

## State, and who owns it

The sampler owns one durable record per distinct head, keyed by head SHA and
cohort, with the first eligible request winning. Repeats stay as audit data
beside it rather than replacing it, since picking the favourable attempt
later is the bias the first-request rule exists to prevent.

```text
seen -> excluded(reason) | eligible -> sampled -> submitted
                                  |          -> held(pin-miss) -> submitted | dropped
                                  -> unsampled-green
submitted -> paired | dropped(cause) | adjudicating -> classified
```

A request counts as sampled when the sampler selects it and queues it. An
eligible green it never selected is volume the plan chose not to spend, and
no denominator may treat it as a pair or a drop. A request still giving back
or retrying isn't a drop either, whatever its start count says; it becomes
one when a deadline or the attempt budget ends it, and its cause comes from
the reason class in farmd's record. That's why the transfer ordering
contract isn't bookkeeping. Without the reason, the drop table collapses
into one column and a worker that loses every heavy gate looks perfect on
the pairs that survive.

Submission happens after the local verdict, at low priority, anchored to the
row's head and base SHAs with the gate date pinned. An old shadow is then a
budget question rather than a correctness one. Backlog expiry drops greens
first and reds last, by stratum, because dropping by age alone samples quiet
periods and expires exactly the incident clusters worth measuring.

## Selection without a coin flip

Every eligible non-green, every content-preflight refusal, and every broad
eligible green gets sampled. Narrow greens go by a stated fraction, chosen
by a deterministic hash of the head under the cohort's domain, so the sampler
can't prefer quiet trees and a rerun of the sampler selects the same heads.
The fraction is part of the frozen cohort.

Strata stay separate because their denominators aren't interchangeable:
named failure, failure naming no step, unmeasured, preflight refusal, broad
green, and narrow green, split by exact against verdict-only where that
applies. Exit-0 partials sit with the greens, since land-main counts them as
evidence, while exit-3 unmeasured steps act like NO_RESULT anywhere else.
Aborted and invalid local runs aren't sampled and enter no denominator,
though both rates print beside the pairs.

Counting assignment balances workers without letting warmth choose, and a
held snapshot digest is a preference only inside that balance. Warmth
correlates the worker with the tree and the previous commit, which is a fine
latency feature and a poor counting one.

## Adjudication runs by rule

A discordant pair triggers the fixed protocol rather than a judgement call:
the discordant steps rerun twice through the local exclusive path, the job
resubmits twice to the same worker and profile, and once to a different
candidate worker where one exists. The original and the two same-worker
resubmits are the scoring attempts, always. The different worker is
diagnostic, and its existence can't change the denominator a pair is judged
on — except in the loose direction, where zero isn't a rate and a pass there
over a local side that stayed non-green is also confirmed loose.

An attempt means a run that produced a verdict on the discordant step.
Givebacks and infrastructure retries fill no scoring slot in either
direction, and a resubmission whose budget runs out means the protocol
couldn't run, which counts against the shadow rather than shrinking the
sample to two. Raw discordance prints beside adjudicated discordance always,
and a human names the cause after the rule classifies. An adjudicator who
knows which side is on trial will explain away more than the evidence
supports, so the human doesn't get the first word.

Deterministic mismatches never enter adjudication. Rerunning a missing
browser three times only proves it stays missing, and an unexplained larger
inventory is a blocker for the same reason a shrunken one is: the two sides
didn't run the same thing for a reason the cohort hasn't priced.

## What the report owes a reader

Every exclusion and drop gets a counter by stratum, in two columns that
shouldn't blend. Ineligibility counts against coverage, drops against
honesty, and the credit decision should read the drop table before it reads
the agreement rate. Pairs, drops, and discordance break out per snapshot
digest, since several digests can count at once and a digest with four pairs
behind it shouldn't borrow the cohort's confidence.

Thresholds are numbers, because a rate that would change the conclusion
isn't pre-registered until somebody writes the rate. Breaching one doesn't
mean collecting more sample until the ratio improves. The cohort doesn't
pass, the cause gets fixed, and counting restarts, because the pairs that
survived a bad week stay a biased sample however many good weeks follow.

## Before anyone builds it

- The transfer ordering contract has to land first. Declared outputs on an
  exit-75 start aren't that gate, and a sampler built over collapsed reason
  classes would produce a drop table nobody can defend.
- Burn-in has to measure the eligible rate. Eligibility takes a real bite out
  of the natural red rate, so nobody should promise a date from gate counts.
- Somebody has to own the CPU budget and say where the sampler runs. The
  design doesn't need the answer, but the slice can't start without it.

- **Default-base identity and rerun identity come before submission.** Both
  gaps fail closed today, which is why the counting core can land without
  them, but a slice that submits work can't inherit either one. Without an
  explicit `--base`, the local receipt carries `base_ref_sha` and
  `merge_base_sha` as null while the translator fills both from the
  effective-base facts, so a shadow receipt that honestly names the pinned
  base declines on identity: the submission slice has to bind the receipt,
  the spool entry, and the translated request to one identity first, or it
  spends CPU on pairs that can only drop. A dagrun rerun has no validate
  facts and no explicit base, so the translator refuses it with
  `missing-identity:base_ref_sha` and the rerun stratum isn't reachable
  from real spool entries yet. The rerun expiry ordering is correct as code;
  it isn't evidence that reruns sample until the spool records an identity
  a rerun can travel under.
