---
title: 'herdr-run-capture-byte-faithful: herdr-run returns an ESC byte as the two characters ^[, although its guide says output is passed straight through'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- herdr-run
created_at: 2026-11-27T02:22:00-05:00
updated_at: 2026-11-29T00:17:00-05:00
---

# Description

Reported by the consumer's lead on 2026-11-27, from a lane on another host. CI logs fetched with `gh` through `herdr-run run` contained the two printable characters `^[` where the original had a single ESC byte (0x1b). `od -c` of the capture showed `^ [ [ 1 m` instead of `033 [ 1 m`. herdr-run's user guide promises that a command's stdout and stderr "are passed straight through", so this breaks a documented contract.

The likely cause is the capture path. The command runs in a Herdr pane, and its output is read back from the pane's rendered text, which shows control bytes in caret notation. This is not confirmed in code.

Effect: anything that treats a herdr-run capture as the command's exact bytes can silently mismatch. That includes colour stripping, hashes compared with the original, and `cmp` read-backs of output that contains control bytes. Plain text output is unaffected.

# Design

- Capture the child's stdout and stderr byte-faithfully. For example, redirect them inside the pane to files in herdr-run's own run directory, and return those files' bytes, instead of the pane's rendered text. Keep the pane view for humans.
- If some path must stay pane-based, document the caveat in the user guide: the output is text, and control bytes appear in caret notation.
- Both editions (Python and Rust herdr-run) behave the same.

# Acceptance Criteria

- A round-trip test: a command printing ESC, other C0 control bytes and bytes that are not valid UTF-8 returns exactly those bytes from `herdr-run run`, in both editions.
- The user guide states what is byte-exact and what is not.
- Existing herdr-run tests pass.

# Notes

Workaround given to the consumer: treat herdr-run captures as text only. For byte-exact data, write to a file inside the command (`gh ... > file`) and read the file.
