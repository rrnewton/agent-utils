---
title: 'wrkslots-identity-shared-config: a create with an identity writes extensions.worktreeConfig into a shared repository common config; refuse with a named remedy instead'
status: closed
priority: 2
issue_type: bug
assignee: mu-wshooks
labels:
- wrkslots
created_at: 2026-11-30T17:05:00-05:00
updated_at: 2026-12-01T22:28:31-05:00
closed_at: 2026-12-01T22:28:31-05:00
---

# Description

A create that sets a slot-private Git identity needs `extensions.worktreeConfig` enabled. Wrinkles: enabling it writes the repository's common (shared) config, which every linked worktree of that repository shares.

Where wrkslots does it: `_ensure_worktree_config_enabled` in the Python edition runs `git config --file <common>/config extensions.worktreeConfig true` whenever the extension is off, and the Rust edition's `ensure_worktree_config` does the same. The identity caller passes the move-disabled form, so today it only refuses when the shared config also holds `core.bare=true` or `core.worktree`; a plain shared repository gets the switch flipped silently by a slot create.

Measured Git facts (a throwaway two-worktree probe, not read from docs):

- Plain `git config extensions.worktreeConfig true`, run in a linked worktree, writes `[extensions] worktreeConfig = true` into the main repository's common config. It does not write a per-worktree file.
- `git config --worktree user.name ...` refuses while the extension is off: it exits 128, saying `--worktree` cannot be used with multiple working trees unless the config extension is enabled.
- Writing the per-worktree `config.worktree` file directly while the extension is off succeeds as a file write, but Git ignores that file until the extension is on in the common config.

So a per-worktree-only fix is not possible: the switch itself can only live in the common config. A consumer's own post-provision hook was reported doing the same plain-`git config` write against a shared superproject repository during slot creation; that hook is the consumer's code to change (drop the write; check the extension and fail with the remedy below), and this issue covers the identical write inside wrkslots.

# Design

Refuse with a named remedy, never write a shared repository's common config from a linked worktree:

- In the identity path, write `extensions.worktreeConfig` only when this checkout owns its common directory (its git directory is the common directory, i.e. it is the main worktree). This keeps the explicit shared-submodule preparation working, because that preparation runs from the owning source checkout and is logged.
- When the checkout is a linked worktree of a shared repository and the extension is already on, proceed exactly as today.
- When the checkout is a linked worktree and the extension is off, refuse before writing anything. The refusal names the remedy: the exact one-time command for the repository owner to run in the main checkout (`git config extensions.worktreeConfig true` there), or removing the identity from the configuration.
- Keep the existing refusals for `core.bare=true` and `core.worktree` in the shared config, unchanged.
- Apply the same change in the Python edition and the Rust mirror, with the same refusal wording shape.

No persisted field, file or event kind changes: only whether a write happens or a refusal is raised.

# Acceptance Criteria

- A create with an identity, in a linked worktree whose shared repository has the extension off, refuses and writes nothing to the common config; the refusal names the one-time owner command and the remove-the-identity alternative.
- The same create succeeds once the extension is on in the common config, and the identity lands per-worktree only.
- A create with an identity is refused when the extension is off, including at the repository that owns its common directory; only the explicit shared-submodule preparation from the owning source checkout enables it there. (This corrects the criterion as first filed, which had a plain identity create doing that enabling.)
- The shared-submodule preparation from the owning source checkout still prepares the repository (extension on, `core.worktree` held per-worktree) and logs it.
- Negative: the common config of the shared repository is byte-identical before and after the refused create.
- Python and Rust editions refuse and proceed in the same cases, with the same cases covered by tests in both.
- An old pinned reader still reads every journal and row written by the fixed writer (no new persisted shape).

# Notes

Number allocated by the lead coordinator on 2026-11-30, from a consumer report through its coordinator the same day. The consumer-side hook change is reported back separately and is not part of this issue's fix. Related: the worktree-config safety work that refuses while `core.worktree` sits in the shared config, and the shared-submodule preparation that moves that value per-worktree.

## Resolution

Implemented in cfd38205e, test contracts in 80a7003b1, landed on main in a2de35e6e, gate-ad6732d65 re-gate pass. Python and Rust refuse before create writes when configuration.identity is set and extensions.worktreeConfig is off, naming the repository owner's exact one-time `git config extensions.worktreeConfig true` command in the main checkout or removing identity. _ensure_worktree_config_enabled additionally refuses to write from a linked checkout that does not own common, while the explicit owning-source shared-submodule preparation still enables and logs it. Focused native selections: lifecycle/shared-submodule 116 passed on final SHA under setpriv with exclusion/census/privileged/image/root deselected; Rust identity parity 4 passed; strict mypy, fmt, clippy, issue-parse, client-names, embedded guides and graph contract passed. Final validation gate GREEN: 79 selected steps, nothing failed, incomplete, or known-red. Deployment heads-up deferred: consumers whose new repositories set identity but leave this extension off will now receive the named refusal instead of a silent flip.
