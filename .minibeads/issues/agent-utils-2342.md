---
title: 'agentctl-deleted-cwd-pane-identity: stop and read refuse (exit 75) an agent whose working directory was deleted, because the pane cwd reads "<path> (deleted)" and never matches the record'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- agentctl
created_at: 2026-11-26T21:05:00-05:00
updated_at: 2026-12-13T13:54:35.000000000+00:00
---

# Description

Reported by the consumer's lead on 2026-11-26. A finished agent seat's working directory was deleted from under it (a scratch-directory move). After that, `agentctl stop <agent>` and `agentctl read <agent>` both exited 75. They printed a recovery hint pointing at `agentctl doctor`, and the pane probe said:

    refusing pane <pane>: cwd is "<recorded cwd> (deleted)", expected "<recorded cwd>"

Cause, on main: before acting on a pane, agentctl checks that the pane belongs to the agent. `validate_target_with_runtime` in `rs/agentctl/src/agent.rs` compares agent, session, workspace and cwd with the record. For the cwd it compares `real_path(info.cwd)` with `real_path(expected)`. With the directory gone, Herdr reports the pane cwd as the kernel's `"<path> (deleted)"`. `fs::canonicalize` fails on it, and the lexical fallback keeps the ` (deleted)` suffix, so the comparison never matches and the check fails closed. Recreating the directory doesn't help, because the process's cwd link still reads "(deleted)".

Failing closed is right when the cwd is really different. Here it is the same directory, deleted, and the operator has no supported way to stop or read the agent.

Plain `agentctl doctor` is read-only, so it does not help. It writes only with its `--repair-*` flags.

# Design

- In the cwd part of the pane identity check, treat a pane cwd of exactly `<expected> (deleted)` as a match for the recorded `<expected>`, compared lexically after normalizing the recorded path (the deleted path can't be canonicalized). Add a note to the result, for example "cwd deleted", so `status` and the refusal text show it.
- Never strip any other suffix. Never match a deleted path against a different recorded path. The agent, session and workspace checks stay as they are, so a deleted cwd alone never makes a different agent's pane match.
- `stop` on such an agent then works as usual. `read` works too, since it only reads the pane.
- The refusal text, when a cwd mismatch still applies, should name the supported way out (close the pane, then `stop --retire-dead-native` with the record token) instead of pointing at `doctor`.

# Acceptance Criteria

- Test: a pane whose reported cwd is `<recorded cwd> (deleted)`, with every other identity field matching, passes the identity check with a "cwd deleted" note. `stop` and `read` succeed against a fake Herdr pane in that state.
- Test: a pane whose cwd is `<other path> (deleted)`, or `<recorded cwd> (deleted)` with a different session or workspace, is still refused.
- The refusal text for a real cwd mismatch no longer suggests `doctor` as the way out.

# Notes

Workaround given to the consumer on 2026-11-26: close the seat's pane yourself and check that it is gone, then archive the record with `agentctl stop --retire-dead-native` with the record's token and checksum, then check `status`. That came from the help text and the code, not from a test on a seat in this state. The consumer's lead asked to be told the commit when this lands.

## Progress: live seat

[spacecraft-preview] Both editions now recognise the live seat in the shared
target resolver only. The ordinary cwd match comes first, so a real directory
literally named `x (deleted)` is still itself. Otherwise one exact
` (deleted)` suffix is accepted only when `lstat` proves the suffixed path
not found. An existing literal directory or dangling link, ENOTDIR and every
other error fail closed, and the stripped path must still be the recorded
directory under the edition's existing real-path helper. Agent, session and
workspace checks and the `cwd is ...` refusal wording are unchanged. No note
field was added, because status already replaces the record cwd with Herdr's
verbatim live cwd: a deleted seat shows `<recorded> (deleted)` and no probe
error.

Coverage in each edition pins a removed directory, one recreated at the same
path, another deleted path, an existing and a recorded literal suffixed
directory, one stripped level for a double suffix, a dangling link, ENOTDIR,
a trailing space, an empty stripped path, and agent, session and workspace
mismatches. A fake live agent in each edition then shows the verbatim status
cwd, reads, refuses the native recipient check before typing, and stops by
closing its pane.

The rule lives in the shared resolver, so its other callers recognise the
same proved identity under their own remaining checks. In particular,
adoption into a recreated directory can now pass the resolver, because
adoption already requires that directory to exist, and shared transport is
not forked from the native rule. The native recipient check and the separate
cwd ownership proofs are unchanged: foreign unregister,
dead-pane, launch-failed shell or custom-process, native promote and custom
anchor proofs stay strict. This therefore does not claim every stop case.
Records are canonicalised at start and adoption. A legacy Rust record below
a symlinked prefix can still fail closed after deletion, because its missing
leaf falls back to lexical normalisation; no prefix resolver was built.

What remains is the last acceptance clause. A real cwd mismatch can still
point at `doctor`, because stop recovery is a generic `RecoveryAction::Doctor`
and a live pane cannot yet use the dead-native retirement command. Naming a
supported way out needs trusted refusal-site advice for that case. The issue
stays open for that clause only.

Evidence, focused only: the two new Python cases failed first on the deleted
cwd, then `test_herdr_agent.py` and `test_herdr_subagents.py` passed 288 and
strict mypy was clean on the three touched Python files. The two Rust lib
cases passed in release and rustfmt check was clean on the touched Rust
files. Issue-parse, issue-numbers, client-names and editions checks were
clean. Clippy and the broad gate were not run here.
