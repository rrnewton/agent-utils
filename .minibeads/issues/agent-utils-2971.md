---
title: 'herdr-run-refusal-config: a policy refusal should name the config file that judged it'
status: closed
priority: 2
issue_type: task
labels:
- herdr-run
created_at: 2026-12-09T16:17:52+00:00
updated_at: 2026-12-09T16:17:52+00:00
---

# Description

herdr-run policy follows the caller's working directory by design: the
nearest `.herdr-run.yaml` at or above it governs, `--config` overrides that,
and no file anywhere in the ancestor chain means the built-in defaults. A
refusal says only which rule said no. A caller standing in a different tree
than they thought, or under a nearer file than they knew about, is left to
guess which file judged the command, and the obvious guess is often the
file they had just edited.

# Design

- Every policy refusal the CLI prints gains the config in effect, as a
  suffix so the existing message stays a prefix: the absolute path as
  loaded, shown through the same display escaping as every other path, or
  that the built-in defaults applied and no configuration file was found.
  No file is invented under the caller: the whole ancestor chain was
  searched.
- One helper at the CLI admission boundary per edition, used by `check`,
  `run` and `net-doctor`, so text, `check --json` reason and the audit
  detail all carry it and cannot drift apart. The allowlist itself is
  unchanged: a library config parsed from text has no source path, and
  calling that the built-in defaults would be false, besides rewriting the
  shared policy corpus. Configuration errors and usage refusals pass
  through unchanged; no file judged them, or the file is already named.
- Both editions, Rust and Python, with identical wording. Exit code, JSON
  keys and verdict are unchanged.

# Acceptance Criteria

- A refusal under a discovered file names that file's absolute path, from a
  subdirectory as well; an explicit `--config` names the file given, not the
  discovered one.
- A refusal with no configuration file says the built-in defaults applied
  and that none was found.
- `check --json` carries the same text in its reason, and a refused `run`
  carries it in stderr and the audit detail.
- Configuration errors are unchanged, and an unsafe path is escaped rather
  than printed raw.

[spacecraft-preview] Closed after verification on main. One admission
helper per edition serves `check`, `run`, and `net-doctor`. Tests cover a
discovered file from a subdirectory, an explicit file, built-in defaults,
JSON reason, run stderr and audit detail, an unchanged configuration
error, and an escaped unsafe path. Focused evidence: Python 3 passed,
Rust 1 passed; the differential also pins the wording.
