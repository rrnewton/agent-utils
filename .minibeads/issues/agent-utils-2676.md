---
title: 'wrkslots-finish-journal-size-bound-reads-as-helper: a finish journal over 1 MiB no longer reads as "records a helper", so recover clears it'
status: open
priority: 0
issue_type: bug
assignee: cl-census
labels:
- wrkslots
created_at: 2026-12-01T09:13:00-05:00
updated_at: 2026-12-01T11:21:00-05:00
---

# Description

The #2392 barrier keeps a finish journal, and the slot's hold, while the journal file records a mutating helper (`x.removal_policy.abandoned`). Content that cannot be read counts as "recorded", which fails closed. `_journal_file_records_helpers` and `_carry_recorded_helpers` read the file with a 1 MiB bound, so a size failure also counted as "records a helper".

A consumer's completed finish journal was 3,869,770 bytes. It records no helper and carries no removal policy at all. It read as "records a helper", so every `recover` kept it ("helper-still-recorded"), and every registry write (handoffs, transfer-owner, adopt) then refused on the outstanding journal. All writes on that registry were jammed.

Why it was so large: almost all of it was one `salvage` entry's `ignored_files`, a list of 14,307 gitignored files discarded by a remove. Below writer level 3, the whole ignored-file list goes inline into the finish journal and the archive entry, because older readers need that form. Level 3 (#1772) keeps 64 entries inline and puts the rest in a manifest beside the journal. That registry's `writer_ceiling` is 2, and its archive file has grown to about 348 MB the same way.

# Design

- `_finish_journal_for_helpers` reads the finish journal at the general journal bound (`_JOURNAL_BYTES_LIMIT`, 16 MiB), like every other journal reader. It opens one descriptor; the file's size (fstat) chooses whether it is parsed whole or scanned, never the text of a refusal.
- Size alone never decides. A journal over that bound is scanned in chunks for the `"removal_policy"` key, under which every helper record lives:
  - absent: the journal records no helper;
  - present: the file is named ("journal-over-bound: ...") with the remedy, and never read as "recorded". A journal write refuses ("state: nothing was written"). At the end of a finish, remove or recover, `_clear_journal` does not raise, since that would hide completed work behind an error. It warns by name that the steps the command reported stand and that only clearing the record was withheld, so the journal and the slot's hold stay.
- The scan looks for the key unescaped, as every wrkslots writer emits it (Python's `json.dumps` and Rust's `serde_json` never escape ASCII key characters). A key spelled with a JSON escape is not found; the docstring says so and a test pins it.
- Unreadable or unparsable content still counts as recorded (fail closed), as before.
- Both `_journal_file_records_helpers`, which `_clear_journal` uses, and `_carry_recorded_helpers`, which `_write_journal` uses, read through it.
- The Rust edition implements no helper barrier, so it has nothing to change here.
- Below level 3, a remove that keeps more than 64 ignored-file entries inline now prints `ignored-evidence-inline` on stderr. The warning gives the count, the project's writer ceiling and the remedy: raise `reader_floor` and `writer_ceiling` to 3 with `wrkslots init --repair` once every reader that must keep working understands level 3. The persisted form below level 3 is unchanged (the reader-skew rule), so old readers keep reading every journal and archive entry.

# Acceptance Criteria

- `py/wrkslots/tests/test_finish_journal_bound.py` checks:
  - a completed finish journal over 1 MiB with no helper reads as no helper, and a write carries nothing;
  - a helper recorded in a journal over 1 MiB still counts and is carried;
  - unparsable content still counts as recorded;
  - over the journal bound, only the policy key decides: absent means no helper, present means the named refusal ("nothing was written" on a write);
  - the file's size alone chooses parse or scan: at the bound it is parsed, one byte over it is scanned;
  - over the bound with a policy, `_clear_journal` keeps only the record, says the reported steps stand, and never says "nothing was changed";
  - the scan assumes an unescaped key (pinned);
  - the key is found even when it straddles a read boundary;
  - `_clear_journal` removes a large completed finish journal, and keeps the same journal when it records a helper;
  - end to end through the CLI, at writer level 2: a remove of a slot with 4,500 discarded ignored files warns `ignored-evidence-inline` and keeps the list inline (no summary), and its completed finish journal is over 1 MiB with no removal policy. Stopped just after the operation is recorded as completed, that journal makes a registry write refuse. One `wrkslots recover` clears it, and the write then succeeds.
- On main, 9 of these 10 tests fail; on main the end-to-end remove itself keeps the journal as "helper-still-recorded". The unparsable-content test passes on main, because that behaviour is unchanged.

# Notes

[opus 5] Filed 2026-12-01 by cl-census at coordb's request (the lead's report from the consumer's side).

Related, not changed here: the scoped-journal roll-forward in `recover` (Python `_read_regular_file_identity(..., 1024 * 1024)`; Rust `recover_main_write.rs`) also reads scoped journals at 1 MiB, and skips a larger one silently. There a size failure means "not rolled forward", not "helper recorded". It may deserve the same bound as a follow-up.
