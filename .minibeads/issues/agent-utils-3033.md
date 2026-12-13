---
title: 'checkout-head-state-failures: the stale-binary guard never revives a packed commit or hangs on a Git file'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T18:32:27+00:00
updated_at: 2026-12-13T18:32:27+00:00
closed_at: 2026-12-13T18:32:27+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/build_info.rs` resolves a
checkout's `HEAD` from its files alone, for every command of a binary
that names its commit when `AGENT_UTILS_CHECKOUT` is set. A mismatch
warns, and a command that writes agents' state refuses unless
`AGENTCTL_ALLOW_STALE=1`. An error only warns and the command
proceeds, so the worst failures were the silent ones: a wrong commit
returned as good, with no warning at all.

A symbolic ref was ignored, because a loose file counted only when it
was forty lowercase hex characters, so an alias checkout fell through
to its older packed commit or was never compared at all. Every
present but unusable loose ref did the same: a corrupt, empty,
mode-000, non-UTF-8, dangling or uppercase loose `main` over a packed
copy returned the packed commit, although Git refuses most of those
and accepts uppercase. If that packed commit was the built one, a
stale binary wrote state with no warning.

A linked worktree read the wrong directories. Loose refs were tried
in the worktree directory first for every name, so a stray worktree
`refs/heads/` shadowed common, and a per-worktree name present only
in `packed-refs` resolved from it, although those refs are never
packed. Any `commondir` error, or an empty file, made common the
worktree directory itself. A ref name could leave the Git directory,
absolute or with `../../`, and an empty `gitdir:` joined the checkout
itself, so a stray `HEAD` in its root matched. The checkout is the
owner's, so none of that is a trust boundary; it was still a false
match with no warning.

A pipe hung every command: the small files and `packed-refs` were
plain whole-file reads with no bound. `packed-refs` was all-or-nothing
text, so a mode-000 or non-UTF-8 file became an empty one, one
non-UTF-8 other branch hid a sound target, a duplicate target
returned whichever came first, and uppercase packed hex was refused.
A detached uppercase `HEAD` errored, so writes proceeded unchecked.

Git was the oracle for the file meanings: four symbolic hops in all
resolve and a fifth or a cycle does not, `ref:` with no space, a
trailing space and a garbage second line resolve, `refs/heads` as a
regular file fails while a directory at the ref itself is absence, a
dangling loose ref never revives packed, and an empty or dangling
`commondir` is refused even behind a detached `HEAD`.

# Design

Change `rs/agentctl/src/build_info.rs` only, plus this issue, the
changelog and the version copies. `checkout_head` and `staleness`
keep their signatures, so the caller does not move, and no new flag,
config, environment variable, protocol, persisted field, schema or
Git process grows: reads files only is the stated contract, and the
guide repeats it. There is no Python twin.

- One checked first-line reader. Open once with
  `O_CLOEXEC|O_NONBLOCK`, following links, and judge the type through
  that descriptor, so a pipe, device or socket is an error by name
  and never waits. Only a path with nothing at it is missing, so a
  dangling link is present, and the caller decides what a directory
  and a missing file mean. Read only the first line, at most 8 KiB,
  twice the Linux `PATH_MAX`, so any `gitdir:`, `commondir` or ref
  name the system can open fits; trailing lines stay unread, and
  non-UTF-8, unreadable and I/O errors keep the path. This is a
  checkout, not private registry state, so links are followed and
  there is no owner or mode policy.
- Name the directories honestly, `commondir` before `HEAD`, as Git
  judges it even when `HEAD` is detached. `.git` by its followed
  type: a directory is the Git directory, a regular file must hold a
  nonempty `gitdir:` target, and anything else, or a missing `.git`,
  is an error by name. A missing `commondir` alone means an ordinary
  checkout; present, it must be a nonempty regular first line.
- Follow symbolic refs, in the directory that owns each name. `HEAD`
  and each loose ref hold either a commit or `ref: <name>`; a commit
  is forty hex characters in either case, returned lowercase. At
  most four hops in all, `HEAD` included, and never a repeated name.
  Each name is routed again, because a common symbolic ref can point
  at `refs/worktree/...`: `refs/bisect/`, `refs/rewritten/` and
  `refs/worktree/` read from the Git directory and never from
  `packed-refs`, and every other name reads loose from common, then
  packed. A present loose ref that cannot be read is an error and
  packed is not consulted; a missing loose ref, or a directory at
  the ref itself, is the only absence.
- Validate the ref name before joining it, by Git's
  `check-ref-format` rules: it starts `refs/` and has a further
  component, no component is empty, starts with a dot or ends
  `.lock`, and there is no `..`, `@{`, `//`, trailing slash or dot,
  backslash, control character, space, or `~ ^ : ? * [`. `refs/x`,
  `refs/heads/-x`, `refs/heads/@`, a dot inside a component and a
  unicode name stay valid, and a reftable checkout's
  `refs/heads/.invalid` is an invalid-name error.
- Stream `packed-refs` as bytes, with no total cap, because it grows
  with the refs. Missing is empty; present, it goes through the same
  checked open. Keep at most 16 KiB of one line and discard the rest
  of an overlong line to its newline; the target line always fits,
  because its name came through the 8 KiB reader, and the last word
  of an overlong line names nothing for certain. Skip comment and
  peeled lines and every other ref, non-UTF-8 included. A line that
  names the target as a whitespace-separated word must be forty hex
  characters, one space, then the exact name, with an optional
  carriage return; a malformed target line or a second one is an
  error by name, and the first target never ends the read.

# Acceptance Criteria

- Symbolic refs: an alias to `main` over a packed alias returns
  `main`, an alias with no packed copy resolves, four hops resolve
  and a fifth, a cycle and a self-reference error, `ref:` with no
  space, a trailing space and a garbage second line resolve, a
  detached uppercase commit is lowercase, a SHA-256 commit errors,
  a loose name that would escape is judged, and a common symbolic
  ref to a per-worktree ref reads the worktree copy.
- A present loose ref over a packed commit: corrupt, empty, blank,
  non-UTF-8, short, oversize, mode-000, pipe, dangling and device
  each error by name and never return packed, uppercase returns
  lowercase, a directory and a missing ref return packed, and
  `refs/heads` as a file errors. Pipes run on a thread with a receive
  timeout.
- Worktree: a stray worktree `refs/heads/` is ignored for common,
  each per-worktree namespace reads the worktree copy, a
  per-worktree name only in packed errors, and `commondir` empty,
  oversize, mode-000, pipe, directory and dangling error behind a
  detached `HEAD`, while missing still means an ordinary checkout.
- Names and directories: absolute, `../../`, empty, `refs//x`,
  `refs/heads/../x`, `.lock` in a component, a dotted component,
  `a..b`, `@{`, a trailing slash or dot, control characters and
  every forbidden character error; `refs/x`, `-x`, `@`, dotted,
  `.LOCK`, bracketed and unicode names resolve. An empty `gitdir:`
  errors beside a stray checkout `HEAD`, garbage and missing `.git`,
  a FIFO `.git` or `HEAD`, a directory `HEAD` and an unborn branch
  error, and a symlinked loose ref, a symlinked `.git` and a shared
  mode-644 checkout still resolve.
- Packed: a non-UTF-8 other ref, an overlong other line, a name that
  runs on past the kept bound, comments, peeled lines, look-alike
  names, CRLF and no final newline still resolve the target,
  uppercase is lowercase, a target past many other refs resolves, and
  a duplicate target, every malformed target shape, a mode-000 file,
  a pipe, a directory and a dangling link error by name. Exactly
  8 KiB of first line is read and one byte more errors, staged on a
  `gitdir:` line, trailing lines stay unread, and the four existing
  tests do not move.

# Notes

[spacecraft-preview] Resolution: the guard resolves a checkout's
`HEAD` the way Git's files mean it, through one checked bounded
first-line reader and a byte-streamed `packed-refs`, so no Git file
hangs a command and no older packed commit revives; agentctl 0.3.19
in every copy. No guide or harness-matrix change, because the guide
already states the files-only contract this now keeps, and no harness
support moves.

Residuals, named rather than hidden. An error still only warns, and a
writing command proceeds: that policy lives in the caller, and
changing it would brick every command on an unborn or briefly
unreadable checkout, so this slice removes the silent wrong answers
and the hangs and does not make the guard fail closed. Reftable and
SHA-256 checkouts stay unsupported and each errors, because the
embedded commit is only ever forty characters. A bare repository, a
non-UTF-8 `gitdir:`, `commondir` or ref name, and a `.git` file naming
a directory that has moved all error, as before; the environment
value is already a string, so byte paths want a caller change too.

The read is not a snapshot, because a checkout that moves between
`HEAD`, the loose ref and `packed-refs` can still give a commit that
was true at one of those moments, or an error, and Git takes no lock
for this either. Absence is judged at the named path, so a missing or
dangling ancestor reads as a missing loose ref, and links, hard links
and linked ancestors are followed as a checkout's own files. In
`packed-refs`, corruption that does not name the target as a word is
skipped where Git may refuse the file, a target word past the kept
16 KiB of an overlong line is invisible, and the written shape is
required, so a tab separator Git accepts is malformed here. `HEAD`
reflogs, `ORIG_HEAD`, other worktrees' `HEAD` files and `extensions.*`
are not read, and a commit that does not exist in the object store is
returned as written, because the guard compares names.

Evidence is recorded in the commit that closes this issue.
