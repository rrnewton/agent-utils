---
title: 'agentctl-restore-replaces-dead-named-tabs: restore sees and replaces identically named dead tabs before launching'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-07T13:40:00-05:00
updated_at: 2026-12-08T10:23:28-05:00
closed_at: 2026-12-08T10:23:28-05:00
---

# Description

Owner, 2026-12-07 1:40 PM ET: "The restore process should SEE and replace those identical named tabs the first time they are created", instead of duplicating each session beside Herdr's dead shell panes.

# Design

A shared dead-named-tab classification (live, composer-text, reusable, dead pane, dead tab, unproven) with close-time re-checks serves revive and restore alike. Restore runs the replacement before any revive, recover or fresh-start launch: in the proven own workspace it leaves the chosen reusable shell for revive, closes dead panes, dead tabs and non-chosen duplicates with no grace under fresh re-checks, follows the tab_hygiene and close_bare_shells switches, previews under dry run, and only reports foreign same-named tabs. Reuse is confined to the record's workspace and directory, and the post-launch tidy stays as the backstop.

# Acceptance Criteria

- Restore replaces dead named tabs and panes before launching, so a session is not duplicated beside its dead shell.
- Live, composer-text and unproven tabs are kept; foreign same-named tabs are reported, never closed.
- Dry run previews the same gates and counts nothing as replaced.

# Notes

Restored in tracker bookkeeping: the work shipped under this number but no issue file ever reached main, so this file is written from the shipping commits and the changelog, not from a recovered original. 'created_at' is the owner's ask where that's known and 'closed_at' the last shipping commit. Shipped means code on main; no deploy is claimed here. Shipped 2026-12-08 in 4522ad6085, 36215e5c7e, d04f029b43, 04c3562f33 and 568db7c377, all titled with this number and slug. The later ab36fe6bb2 (#2733 split 2) keeps an explicit #2882 carve-out: a protected coordinator tab may close only as a fresh-re-checked dead pane or dead tab, and the root CHANGELOG cites that.

This closure is only the restore-replaces-dead-tabs work. #2898 revive-exited-harness-in-pane and the idle-pane identity part of #2913 wsl-host-recovery-gaps were fenced from, or routed to, the then-absent #2882, and neither is shown done by these commits. Their routing needs its own issue rather than a pointer at this closed one.
