---
title: 'keyboard-settings-return-flake-dup: duplicate of #2478 (keyboard_browser Settings-return offset, 4059 against 4171)'
status: closed
priority: 2
issue_type: bug
assignee: unassigned
labels:
- vibe-talk
- tests
- duplicate
created_at: 2026-11-28T03:09:00-05:00
updated_at: 2026-11-29T00:20:00-05:00
closed_at: 2026-11-29T00:20:00-05:00
---

# Description

`vibe-talk.check.keyboard-browser` failed in the full gate on 04516726 (2026-11-28, 2:19-3:06 AM ET), a head that touched no vibe-talk code:

    vibe-talk/tests/keyboard_browser.py settings_keys:
    AssertionError: back from Settings the list was at 4059, not where the reader left it (4171)

The liaison asked for it to be filed as a flake (1146), alongside #2432, where the same check had failed once on the side. This number was allocated for it, but no file was written. The same failure was filed again later the same day as #2478, from the frequent-red gate audit, with the full analysis.

# Design

None here; see #2478.

# Acceptance Criteria

None here; #2478 carries the criteria.

# Notes

Allocated 2026-11-28 at about 3:09 AM ET; never filed until this pointer.

## Resolution

Duplicate of #2478 (keyboard-settings-return-offset), which describes the same assertion and offsets, the cause (a one-shot offset read right after Escape leaves Settings), and the condition-wait fix. Closed as a pointer so the number resolves.
