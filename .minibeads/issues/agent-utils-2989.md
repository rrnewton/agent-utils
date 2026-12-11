---
title: 'mb-wrapper-ids-and-messages: the tracker wrapper guesses ids from argument position and publishes whole bodies as commit subjects'
status: open
priority: 1
issue_type: bug
labels:
- minibeads
created_at: 2026-12-11T21:10:00+00:00
updated_at: 2026-12-11T21:10:00+00:00
---

# Description

Two defects, plus a named residual, in the external `mb` wrapper that agents
use for a minibeads tracker (the sync script beside it is
#2972 mb-sync-fqdn-sweep). The wrapper does not live in this repository or in
the pinned minibeads submodule, so the deliverable here is this record plus a
patch packet against the exact current bytes, for the tracker owner to apply.
The packet was cut after verifying the live files are byte-identical to the
applied #2972 round-2 copies.

First, the wrapper guesses which argument is the issue id. A comment add
takes the third argument, so a body given before the id prints a link for the
option name itself, while the real binary files the comment correctly. A show
treats every argument that does not start with a dash as an id, so a valued
global option's value becomes one. The claim re-check walks the raw arguments
the same way. Attribution is decided by substring over the whole command line,
so a body that merely mentions the actor option suppresses attribution, and
an actor given in `--actor=NAME` form is not recognised and can be duplicated.

Second, the write commit repeats the whole command line after the op. A
comment body of over two kilobytes was published entire as a commit subject,
beside the same body in the comment thread being committed. Titles,
descriptions, notes, reasons and search/replace text from every other write
op leak the same way. The real binary also records the whole argv, bodies
included, in a command-history log in the tracker directory; the sync scope
never commits that log, but the free text still accumulates there.

Residual, traced but not reproduced as reported: a comment author was noted
as reading as a bot rather than the actor name the code passes. Against the
current binary the wrapper form records the actor as the comment author, and
the sync commit names the actor as its author name with a tracker-local email
that no hosting account owns. How a hosting UI attributes such a commit, and
which route produced the original observation, were not established here; the
substring attribution bug above is a real route to losing the actor and is
fixed, but it is not claimed to be that observation.

# Design

- Parse each op's own grammar once, from the real binary's help: known valued
  options and flags per op and subcommand, plus the global options, in every
  spelling (separate, `--opt=value`, attached short, short clusters). Ids are
  the positional arguments left after skipping options and their values,
  interpreted per op: a label is the last positional and not an id, a comment
  delete names its issue first, and a create title or a new prefix is free
  text, never an id. `--` ends the options, so an id that looks like an option
  is an id there and nowhere else.
- An unknown option, a flag given a value, or a valued option with none makes
  the parse untrusted. The op still passes through unchanged, because the
  real binary is the authority and a newer binary may know an option the
  table does not, but no link is printed and the commit message names no id,
  rather than guessing one.
- A write commit message is the op, its known subcommand where it has one,
  and the ids it named, and nothing else. A create's id is the one it printed.
- Attribution and claim identity come from the parsed options, never a
  substring of the command line.
- The wrapper disables the real binary's command-history log; the tracker
  files and the commit are the audit trail. The sync log itself was audited
  and carries only refs, revisions and outcomes. The read-only sandbox
  redirection still echoes the caller's own command back to that caller on
  stderr, which is its purpose.
- The grammar table is a snapshot of the binary's help: a binary that grows
  an option degrades to no link and an id-less message for that form until the
  table is updated, never to a wrong link or leaked text.

# Acceptance Criteria

- A comment add links its issue in every option order and spelling, and no
  form links an option name, an option value, or a flag; an id after `--` is
  linked; an unknown option passes through with no link.
- Every write op's commit subject is op, known subcommand and ids only, with
  no body, title, description, notes, reason, search or replace text anywhere
  in the commit object, and no command-history log entry for wrapper ops.
- A body mentioning the actor option keeps attribution, an explicit
  `--actor=NAME` is not duplicated, and a claim duration is never an id.
- The suite is red on the current files and green patched, the existing
  wrapper suite still passes (its stand-in learns the no-logging flag), the
  scripts are shellcheck warning-clean, and one create plus comment through
  the patched wrapper against the real binary links, attributes and commits
  as above.
- Old history is untouched.
