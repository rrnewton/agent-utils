---
title: 'agy-harness-support: remaining TUI classification, delivery read-back and matrix column'
status: open
priority: 2
issue_type: feature
external_ref: gh-376
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Rescoped 2026-12-08. Filed from GitHub gh-376 (open), which asked for first-class Antigravity (agy) TUI support in agentctl at the level of the other harnesses. The basic harness has since landed in commit 4f5bbe56099e3e0f8a9994f3c154475c0fa52a55 (agentctl: basic interactive harness for Antigravity CLI), including launch, brief delivery, send, stop, session capture, resume, restart and revive, folder-trust handling, and effort carried in the model id with a separate effort flag refused. Do not rebuild those parts.

Remaining work only: TUI status and blocked classification from the banner and prompts, delivery read-back equivalent to the other harnesses, and an agy column in the harness support matrix recording every capability.

Disposition 2026-12-08: open, rescoped to that remainder. It must not wait on #2915 typed-model-effort-enums, which is blocked on an owner decision; effort in the model id already works.

# Design

Add the remaining TUI surfaces to the landed harness: status and blocked classification, composer and delivery read-back, and harness-support matrix entries per capability in the same commit, as the matrix rule requires.

# Acceptance Criteria

- An agy lane completes start, send with delivery read-back, stop, restart and revive in a pane, with classification shown correctly for working, idle and blocked states.
- The landed trust handling and effort-in-model-id behaviour keep passing their tests.
- The harness support matrix records agy per capability.
- Tests cover classification and delivery read-back, including an unverifiable screen refusing to claim delivery.

# Notes

GitHub gh-376 (2026-12-07).
