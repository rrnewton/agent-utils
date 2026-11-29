---
title: 'systemd-run-expand-environment-lint: the agentctl restore wake timer argv lacks --expand-environment=no, and no repo-wide test makes every systemd-run construction pass it'
status: open
priority: 3
issue_type: bug
assignee: unassigned
labels:
- agentctl
- restore
- systemd
- lint
created_at: 2026-11-27T01:19:00-05:00
updated_at: 2026-11-29T00:17:00-05:00
---

# Description

Recent systemd expands `$X`, `${X}` and `$$` in the command a transient unit runs. It does this by default for services since systemd 254, and for `--scope` too since 258. Only `--expand-environment=no` stops it. #2316 (closed) added that flag, or the equivalent dollar-doubling, to the sites that hand `systemd-run` a caller's command:
- wrkslots' run and launcher fallback (f35fe5f0);
- herdr-run's systemd-run broker (d302cf63);
- dagrun's CPU-set allocator and cgroup re-exec (5eb2d864);
- the contained command in `scripts/gate.py` (180b6bb0).

One site the consumer's audit of tracked code found is still uncovered on main. `wake_argv` in `rs/agentctl/src/restore.rs` builds `systemd-run --user --on-active=Ns --unit <stem>` and then appends the wake request's argv unchanged. That argv is agentctl's own restore command and paths, so the risk is low: a path or argument containing `$` would be silently rewritten.

Nothing stops a new `systemd-run` construction from leaving the flag out again.

# Design

- Add `--expand-environment=no` to `wake_argv`, with the same probe-and-cache for systemd versions that lack the option that the other sites use, and pin it in the argv test.
- Add a repository-wide lint test, in Python and Rust sources alike. Every construction of a `systemd-run` command line that carries text it didn't write must pass `--expand-environment=no`, or double its dollars. Allowed exceptions are listed by file and reason in the test, and each must still match, so a stale exception fails.
- No behaviour change for commands without `$`.

# Acceptance Criteria

- `wake_argv`'s pinned test includes `--expand-environment=no` (or the documented fallback on an old systemd).
- The lint test fails on a new `systemd-run` construction without the flag, and passes on main once `wake_argv` is fixed.
- A test arms a wake whose argv contains a literal `$HOME`-like string and shows it reaches the unit unexpanded, using a fake `systemd-run` that records its argv.

# Notes

Reported by the consumer's lead on 2026-11-27, from an audit run on their side. Their three exposed sites were already fixed by #2316, and a pin at or past f35fe5f0 covers them. The consumer is adding the same lint on their side. Related: #2316.
