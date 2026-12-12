---
title: 'misroute-notice-flood: watch-agents posts one probable-misroute notice per stale filing into the coordinator composer'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-09T16:30:00-08:00
updated_at: 2026-12-09T16:30:00-08:00
---

# Description

Since the definite-state turnover (e2c25d12a), `watch-agents` on a
registry with old queued mail posts one probable-misroute notice
per October filing for retired workers into the coordinator's
composer. Each notice is correct in isolation; the flood is the
defect.

Diagnosis (code cites at filing time):

- `report_quarantines` (`rs/agentctl/src/agent_watch.rs`) calls
  `probe.quarantined_misroutes(0.0)`: #2874 removed the six-hour
  lookback on purpose, so every `probable_misroute` filing
  however old is owed a notice, and its ledger key is kept while
  the filing exists.
- `quarantined_misroutes` scans live queues and archived queues
  (#2874: a stopped recipient's filing still owes its notice),
  sorted by `failed_at`.
- The report loop sends one `tell_about` per unreported filing
  with no per-pass batching, no age grouping, and no
  retired-recipient distinction. The sibling sender-state report
  (`report_sender_states`) already batches one notice per sender
  per pass; the quarantine report does not.
- First post-turnover passes therefore convert a registry's whole
  stale backlog into individual coordinator messages. The ledger
  prevents repeats after a successful tell, so the flood is a
  first-pass volume problem, not a repeat problem.

# Design

- Batch quarantine notices per pass, mirroring
  `report_sender_states`: group new filings by recipient agent
  into one notice each (count, ids, per-filing reach verdict and
  resend guidance, receipt pointers), so a backlog arrives as a
  digest the coordinator can act on once.
- Filings whose recipient is archived/retired go into the same
  per-recipient digest; the digest is the owed notice #2874
  requires — owed-ness is preserved, per-filing messages are not.
- Keep the ledger rule unchanged (keys kept while filings exist;
  a filing counts as reported only when its digest was queued).
- Bound nothing by age: batching, not a lookback, is the fix, so
  no filing loses its notice to a watcher gap.

# Acceptance Criteria

- A pass with N unreported filings for one recipient queues one
  notice naming all N (ids, reach verdicts, resend guidance).
- Filings across M recipients queue at most M notices per pass.
- Every filing still appears in its recipient's digest exactly
  once across passes (ledger semantics unchanged); a filing that
  arrives later joins the next pass's digest for its recipient.
- Owner chat requests keep their distinct resend wording inside
  the digest; check-only passes report due rows without sending.
- Both editions behave alike (Python mirror of the watch report).

Verified on main: digest landed in 9f9fbbe6e; misroute tests pass. Python has no watcher.
