---
title: 'agentctl-query-reply-draft: drain clears terminal answers from an idle composer'
status: open
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-15T18:00:00+00:00
updated_at: 2026-12-15T18:00:00+00:00
---

# Description

[pluto_preview_int] A leaked OSC 4 colour answer in an idle Claude
composer blocked every queued delivery as `foreign_draft`. The chat
bridge stale guard could not help because no chat request waited.

The verified delivery path should reuse #900's exact terminal-answer
recognizer. It may clear a composer only when the screen proves no turn
runs and the whole draft is colour, cursor, status or device-attribute
answers. One typed character, a running or unproved turn, and a stranded
retry all keep the foreign-draft refusal and get no key.

Muse and unknown TUIs remain separate until their idle and editing-key
proof matches this path.

Real Claude ignored one ctrl+e/ctrl+u pair. `clear_composer` already
falls back to one backspace whenever a pair changes nothing, then reads
again, so a 24-character answer clears character by character. A manual
route must not stop at one pair.
