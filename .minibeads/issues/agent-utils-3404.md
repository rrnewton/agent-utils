---
title: 'pty-stdout-deadlock: the terminal test helper drains both streams while the child runs'
status: open
priority: 1
issue_type: bug
assignee: mu-debloat
labels:
- agentctl
created_at: 2026-12-23T18:05:07+00:00
updated_at: 2026-12-23T18:05:07+00:00
---

# Description

[galaxy-preview mu-debloat] `run_with_terminal_stderr` in
`rs/agentctl/tests/chdir_help_json.rs` read the pty to end of file
before it touched the child's piped standard output. That held only
while every command run through it printed well under a pipe buffer,
and its own comment said so. The guide doesn't: `agentctl userguide`
prints 455,611 bytes against a pipe buffer of at most 65,536, so the
child stops inside its write, the terminal never ends because the
child never exits, and each side waits on the other. I watched the
new case hang against the old helper until an outside timeout killed
it at 15 seconds, with nothing left running afterwards.

The helper is test code, so no user met this. The cost lands on the
suite instead: a later case that innocently asked the terminal helper
for a guide, or for any document that grew past a pipe, would hang
the whole binary rather than fail by name, and a farm or gate would
pay for the hang before anybody read a line explaining it.

The number is surveyed rather than assumed. Across 2,161 refs and
1,682 distinct tips, issue files run through 3403 with nothing at
3404, no refname carries it, no commit body in any ref cites it, and
none of the 608 worktrees holds the file. Searches of the local
issues, GitHub issues and pull requests, and branch diffs touching
this test file found no owner for the helper either; the neighbouring
diffs change status and listing cases and don't touch the drain.

# Design

- Both streams drain on their own threads while the child runs. The
  terminal thread keeps the old reading exactly, including Linux
  reporting the slave's end as EIO rather than a clean zero, and the
  output thread reads the pipe to its end. Neither stream can fill
  while the helper waits on the other, whatever a command prints to
  either one.
- The wait is bounded at sixty seconds, which is the hang
  backstop the other binary-driving suites already use rather than a
  latency claim. Past it the helper kills the child and fails by
  name, and the same deadline covers the streams' end of file after
  the child exits, since a descendant that inherited one could
  otherwise hold it open past the exit. Every command run through
  the helper answers at once, so the bound only turns a hang into a
  named failure.
- The returned shape doesn't move. Standard output carries the piped
  bytes whole, standard error stays empty because the terminal text
  rides beside the output as it always did, and the status is the
  child's own.

# Acceptance Criteria

- A regression case runs the guide through the terminal helper and
  gets it back byte for byte against a plain run, with an empty
  terminal. The case measures a fresh pipe's capacity on the host
  and asserts the guide exceeds it, so a guide that shrank under a
  pipe would fail by name instead of quietly covering nothing.
- The old-spelling terminal case passes beside it, since the notes a
  terminal sees are what the helper exists to prove, and the whole
  test file passes.
- A cold delta review reads the exact commit, and the farm's selected
  validation is the real proof for the neighbouring suite. This rides
  as its own small slice, and no gate credit is claimed from focused
  tests.

# Notes

[galaxy-preview mu-debloat] Nothing outside the test file changes, so
no tool version moves. The bound doesn't prove any command is fast,
and no case spawns a descendant or a hanging child, so the kill and
the stream-naming rest on the code rather than on a case. The bound
limits waiting rather than memory or a descendant's lifetime, too:
the drains accumulate what a command prints, as the suite's plain
captured runs do, and only the child gets killed. The guide case
is the deadlock itself, though, watched hanging on the old helper before the fix.
