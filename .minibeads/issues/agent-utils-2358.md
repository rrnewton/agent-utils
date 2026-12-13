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
updated_at: 2026-12-13T05:39:59-08:00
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

Wake-timer site done 2026-12-13 ([spacecraft-preview]), and this issue stays open for the repo-wide lint. Amendment to the Design's first bullet: `wake_argv` doubles every `$` in the wake command's arguments instead of passing `--expand-environment=no` behind a probe and cache. The timer starts a transient service, and the manager expands a service command on every systemd version (`${NAME}` anywhere, a whole-word `$NAME`, and `$$` to `$`, an unknown name becoming the empty string), while the flag needs systemd 254, so a probe fallback would leave an old manager expanding the wake command. Doubling is how #2316 systemd-run-expands-environment-in-args (d302cf63) settled its service-mode site, and this issue's lint design already accepts it: a construction must pass the flag, or double its dollars. The wake site is that doubling case, so the lint slice must not re-open it. No flag, probe, cache, `--` separator, stderr note, or `%` escaping was added; a specifier in a path is a different question, which the flag would not have answered either. The executable word is deliberately exact, because it names the program to execute and is not an environment-substitution site, so a `$` in the agentctl path itself is neither fixed nor broken by this slice. The timer options stay exact too (the delay is numeric and `arm_wake` refuses a team key outside alphanumerics and `-`), an empty wake argv stays the bare timer options, and a `$`-free argv is byte-identical. Proof is `wake_argv_doubles_dollars_in_wake_arguments_only`, which asserts the whole vec exactly for an executable under `$bin`, a registry path holding `${HOME}`, a state path holding `$$`, and `$PROBE`, `A:${PROBE}`, `B:$$`, `C:${x%% *}`, and `D:$PROBE`, beside the plain control. That is the fake-`systemd-run` acceptance in substance, because `arm_wake` runs this vec with only argv[0] replaced; no fake and no live timer ran, and a drill would only record the same vec.

Still open: the repo-wide lint itself, in Rust and Python alike, with its exception list by file and reason failing when stale, and the classifications it must make: the services replay and its check and rollback units, the relay's unconditional flag, scopes, probes, and fakes. The replay's answer is already settled by #2316 systemd-run-expands-environment-in-args and is not wake work: `services refresh` replays a unit's own ExecStart and stays unchanged on purpose, because a flag there would change what a replayed unit runs.
