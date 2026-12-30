# The understanding export, pinned in both languages

`#3457 understanding-metric-report`. Rust's
`vibe-talk/src/understanding.rs` owns what Daily Discuss understood:
the denominators, every rate, and the question of which runs may
share either. `scripts/gate_stats.py` only formats the aggregate on
the daily page, because a formatter that recomputed a rate would
become a second definition of the metric.

These files are the boundary between them:

- `export.json` is one deterministic week. It holds a day no run
  ended on, a quiet-unproven day that only extracted a pending
  reply and an empty one, a busy truncated merge whose draft was too
  large to check, a capped and an unreported day, a recurring term
  that missed the warm-up beside one that reached it and still
  failed, citations that don't all stand, a mixed run beside a
  provider change, and presses that never reached a model standing
  where no model answered beside a hit the model discovered. Mixed
  runs pool by the summary's winner and the set of winners alone,
  whatever role or share a fallback held, and the caveats in the
  export say exactly that. The old series keeps its own extractor, record shape and
  reference shapes, reads as unattributed beside its configured
  model because nothing in it can name the winner, and the count it
  never measured reads unmeasured rather than as a zero. The Rust
  test builds the records and compares the export whole; channel ids,
  term names and message text mustn't appear in it.
- `no-data.json` is the same window with nothing in it, which isn't
  a week of zeros.
- `section.md` is exactly what the Python formatter draws from
  `export.json`. A second Python test hands the formatter a rate
  its counts contradict and expects the exported number back, which
  is the proof that nothing there divides anything.

Regenerate the JSON with `UPDATE_UNDERSTANDING_FIXTURE=1` on the
Rust test, then redraw `section.md` from it and read both diffs. A
fixture that moves without a reason in the commit is a metric that
moved without one.
