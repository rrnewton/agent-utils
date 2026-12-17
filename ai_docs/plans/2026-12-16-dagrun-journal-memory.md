# Per-step memory in the dagrun journal

Design for #3150 dagrun-journal-memory-design. Nothing here is built: the
gate keeps the heavy work, and this slice needs a Rust build in both
editions before anyone should call it done.

Dagrun already measures everything this design asks for. The profile row in
`py/dagrun/scheduler.py` carries `peak_bytes`, the applied memory ceiling,
and the step cgroup's `memory.events` counters, read once so the OOM count
and the counters can't disagree. The journal's `step_end`, which is the
evidence a receipt actually binds, carries none of it. A reader who wants to
know whether a step OOMed at its cap therefore has to find a profile store
that may not exist on the host that ran it, under a history that resets.

## What step_end gains

The fields keep the profile row's names, because a second vocabulary for one
measurement is how `memory_peak_bytes` happened in `analyze.py`:

| Field | Source | Absent means |
|---|---|---|
| `peak_bytes` | Step cgroup `memory.peak` | The cgroup wasn't there to read |
| `memory_max_bytes` | The ceiling actually applied | No ceiling was live |
| `memory_high_bytes` | The soft ceiling, when one was set | No soft ceiling |
| `cap_is_learned` | Whether history raised the baseline | Never absent |
| `memory_events_low/high/max/oom/oom_kill/oom_group_kill` | Owned counters | The events file wasn't readable |
| `thread_peak` | The sampler beside the peak | It didn't sample |

Absent stays absent, on the journal's existing terms. A disabled budget
already leaves `cpu_limit_s` out rather than reading as zero, and a peak of
zero would be a measurement nobody made. Values ride as strings like the
neighbouring counts, since the journal's readers already parse that shape
and a mixed record helps nobody.

`cap_is_learned` is the field that makes the rest comparable. A lane host's
learned history can raise a cap a worker's reset history leaves at its
baseline, so two runs of one step can OOM at different ceilings without
either venue being wrong. A receipt that didn't name it would leave a reader
guessing about exactly the case the shadow exists to surface.

## Both editions, one contract

Python and Rust write the same fields from the same readings, taken at the
same moment: after the step's process group is gone, before its cgroup is
removed, once. The cross differential covers the field set, so an edition
that quietly drops a counter turns a check red rather than a receipt thin.
Version bumps and changelogs ride in the same commit for both dagrun
components, since a journal field is user-visible evidence.

Delegated scheduler roots keep their existing rule. Their counters come from
`memory.events.local`, because the plain file attributes a descendant's
events to its outer scheduler, and the perflog comment already explains why
`memory_events_max == 0` isn't proof nothing clamped a descendant. The
journal inherits that caveat rather than restating it as a guarantee.

## How the comparator should read them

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
no cgroup, a learned cap beside a baseline one, and reclaim at the cap
without an OOM. The cross differential then proves the editions agree on the
field set. No test should need a real OOM, because a check that only passes
when the kernel kills something on schedule is the real-time sensitivity this
repository keeps removing.
