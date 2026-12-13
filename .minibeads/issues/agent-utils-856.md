---
title: 'agent-teams-seq-backups: keep seq.json backups in a bounded subdirectory, not beside fixed state'
status: open
priority: 3
issue_type: bug
created_at: 2026-11-05T00:25:31.010411567+00:00
updated_at: 2026-11-05T00:25:31.010411567+00:00
---

# Description

Owner rule: no O(N) collections next to fixed state. agent-teams' state directory (`~/.local/state/agent-teams`) holds about 1,100 `seq.json.<timestamp>` backup files beside its fixed state files (1,094 on one host, a similar count on the other). Every sequence write leaves another one, and nothing bounds them.

# Design

- Keep sequence backups in a subdirectory (for example `backups/seq/`) with a retention bound: the newest N, or the last D days.
- Migrate existing `seq.json.*` files into it on first run, keeping only what the bound allows.
- Audit the state directory for other unbounded per-event files and apply the same rule.

# Acceptance Criteria

- Tests: a write keeps at most N backups in the subdirectory; the top level holds only fixed files; existing strays are migrated.
- Gate passes.

# Notes

P3, owner rule via the lead (2026-11-04). No lane yet.

[spacecraft-preview] Partial: explicit fixed-state set (seq, relay alarms/quarantine/peers/body-hash-warnings/unparseable-delivered, declaration) bounded in backups/<stem>, strays migrate, newest 20; link heartbeat state opts into bounded backups; ledger/outbox entry backups stay beside entries for pruning. Remainder: team-log.jsonl append is unbounded; rare notices/keys backups are unpruned, and a stuck non-terminal outbox entry rewritten every pump accumulates unbounded backups beside it (pruning only removes terminal entries).

[spacecraft-preview] Beside-entry remainder done (0.1.2): the writer itself bounds every backup set it makes, so outbox and ledger entries, notices, keys and `teams.json` keep at most 20 `<name>.<stamp>` regular files beside their file, where terminal pruning already finds entry backups; fixed files stay in `backups/<stem>/`. Stamps sort numerically, a directory or symlink of backup shape is neither counted nor removed, strays under an absent main file are bounded at the first write, and the backup a write just copied is always kept, so future stamps or a clock step backward cannot delete the only copy of the file being replaced. A copy error on the beside-entry arm still propagates, and pruning is best-effort. Entries were deliberately not moved into a subdirectory, so this does not claim #767 agent-teams-state-backups' subdirectory wording. Left open for `team-log.jsonl`, whose append is still unbounded. Only the backup sets are claimed: a stuck entry's own file still grows with its attempts (twenty backups is not a bounded entry), and notices as a collection and dead entries nobody prunes also remain.
