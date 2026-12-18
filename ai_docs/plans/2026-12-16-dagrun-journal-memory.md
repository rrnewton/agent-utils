# Per-step memory in the dagrun journal

Design for #3150 dagrun-journal-memory-design. The first slice is built:
both journals emit the peak, read-back ceiling, counters, and
`cap_from_baseline`, and receipts validate those fields. Comparator sizing
readings, `memory_high_bytes`, and `thread_peak` remain open on #3150.

Dagrun already measures everything this design asks for. The profile row in
`py/dagrun/scheduler.py` carries `peak_bytes`, the applied memory ceiling,
and the step cgroup's `memory.events` counters, read once so the OOM count
and the counters can't disagree. Before this slice the journal's `step_end`, which is the evidence a receipt
actually binds, carried none of it, so a reader had to find a profile store
that might not exist on the host that ran it.

## What step_end gains

The journal keeps its existing `memory_peak_bytes` name, while receipts call
the value `peak_bytes`. The remaining fields are:

| Field | Source | Absent means |
|---|---|---|
| `memory_peak_bytes` | Step cgroup `memory.peak` | The cgroup wasn't there to read |
| `memory_max_bytes` | The ceiling actually applied | No ceiling was live |
| `memory_high_bytes` | The soft ceiling, when one was set | No soft ceiling |
| `cap_from_baseline` | Whether the hint derives its cap from a baseline | Never absent |
| `memory_events_low/high/max/oom/oom_kill/oom_group_kill` | Owned counters | The events file wasn't readable |
| `thread_peak` | The sampler beside the peak | It didn't sample |

Absent stays absent, on the journal's existing terms. A disabled budget
already leaves `cpu_limit_s` out rather than reading as zero, and a peak of
zero would be a measurement nobody made. Values ride as strings like the
neighbouring counts, since the journal's readers already parse that shape
and a mixed record helps nobody.

`cap_from_baseline` doesn't claim history chose the number, because the hint
can't prove that: an authored baseline and one history raised look alike. It
describes the hint alone, so `"true"` can honestly sit beside `"max"`, an
unboxed step, or an ancestor's tighter read-back ceiling. The profile store
keeps `cap_is_learned`, which #2339 widened to a baseline or a learned floor,
so it no longer means the same thing as this journal field.

## Both editions, one contract

Python and Rust write the same fields from the same readings, taken at the
same moment: after the step's process group is gone, before its cgroup is
removed, once. The cross differential's attribution step carries a baseline
hint and requires `cap_from_baseline: "true"` from both editions; boxed
counter keys still need a heavy-window scenario, since their values move
with the host.
Version bumps and changelogs ride in the same commit for both dagrun
components, since a journal field is user-visible evidence.

Delegated scheduler roots keep their existing rule. Their counters come from
`memory.events.local`, because the plain file attributes a descendant's
events to its outer scheduler, and the perflog comment already explains why
`memory_events_max == 0` isn't proof nothing clamped a descendant. The
journal inherits that caveat rather than restating it as a guarantee.

## How the comparator should read them (still owed)

Memory is distributional with hard edges, and the edges are the useful part:

- An OOM kill on one side beside a pass on the other is the loose or
  discordant case the step outcome already names. The counters explain it
  rather than replacing it.
- `memory_events_max` above zero with every OOM counter at zero is reclaim at
  the cap. That's a cap that's too small, which is a sizing finding rather
  than a verdict difference, so it belongs in a report beside the pair.
- Peaks compare in aggregate across a cohort, never pair by pair. One run's
  peak moves with load, and a per-pair threshold would mostly measure the
  host.
- A missing peak on a step that ran under a ceiling is an evidence gap worth
  counting. It isn't zero, and it isn't agreement.

## Tests

Fixture cgroups in both editions, on the terms the sizing tests already use:
a leaf with counters, a delegated root reading the local file, a step with
no cgroup, a baseline-derived flag beside a hard cap and an unboxed step, and reclaim at the cap
without an OOM. The cross differential proves the flag; boxed counter keys remain owed
with the heavy window. No test should need a real OOM, because a check that only passes
when the kernel kills something on schedule is the real-time sensitivity this
repository keeps removing.
