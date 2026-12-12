---
title: 'herdr-run-pane-readiness-zero-window: a fresh pane can fail readiness with a zero-length window'
status: closed
priority: 2
issue_type: bug
created_at: 2026-11-29T08:10:00+00:00
updated_at: 2026-11-29T08:10:00+00:00
---

# Description

A fresh pane can fail readiness with "looked idle but not for 2 consecutive checks within 0s" (a zero-length window; no rendered output yet) and exit 75. A daily timer hit this on 2026-11-29; a rerun succeeded.

# Design

- To be designed: the readiness window should not be zero length, and "no rendered output yet" should not read as idle.

# Acceptance Criteria

- A fresh pane with no rendered output yet does not fail readiness spuriously.
- The existing herdr-run test suite passes.

# Notes

Unassigned.

[spacecraft-preview] Closed: both editions let a started confirmation
streak finish after the deadline. A not-ready reading then ends it, so at
most one poll is added. The exact fresh-pane shape was red first; Python
runner 41 passed and Rust runner 13 passed.
