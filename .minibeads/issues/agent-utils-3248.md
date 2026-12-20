---
title: 'validate-pinned-tooling: one pin file for Python tools, and cargo refuses lock drift'
status: open
priority: 2
issue_type: task
assignee: mu-debloat
labels:
- validate
created_at: 2026-12-20T22:15:00+00:00
updated_at: 2026-12-20T22:15:00+00:00
---

# Description

[galaxy-preview mu-debloat] CI pinned mypy and Playwright inline, twice,
while pytest, PyYAML, setuptools and websockets floated and nothing named
the versions a local run should use. Lanes spelled a host interpreter path
because nothing said which packages validate needs. The graph's Cargo steps
also ran unlocked, so a gate could rewrite Cargo.lock and prove a
dependency graph nobody committed; that half landed first, citing #3246 by
mistake in its commit messages, and this issue is the right home for both.

# Design

`validation/python-tools.txt` holds exact versions as pip constraints.
Each workflow lane names only what it needs and passes the constraints, so
the plan job doesn't buy mypy and the Python 3.10 lane doesn't buy
Playwright. The same file is the local answer, and the pin set hashes it,
because a run that inherits different tooling isn't the same validation.
Cargo steps pass `--locked`, pinned by a contract test that fails closed
on any subcommand it doesn't exempt by name.

# Acceptance Criteria

- No workflow names a Python tool version inline, pinned by a test.
- The pin set moves when the tooling file does, and its schema says so.
- Every cargo step that resolves dependencies runs locked.
