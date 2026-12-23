---
title: 'check-cli-residue: a bad line does no work, and an unreadable file doesn''t pass'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T18:58:29+00:00
updated_at: 2026-12-24T02:40:03+00:00
---

# Description

[galaxy-preview mu-shadow] #3367 check-cli-help repaired the six
repository checks that couldn't explain themselves and recorded what
it left, the `--base` beside `--self-test` family among it. This slice
takes that residue where it stands alone: the two name checkers, the
issue-number checker, the signal-target checker and the rust-only
meter. Running the lines in fixture repositories, rather than reading
for them, found the sharper half. Three scanners answered clean for a
file they couldn't read, one bad byte exempted a whole file from the
confidential and signal scans, a tracked file replaced by a FIFO hung
the scan outright, filenames weren't judged at all, and an ambient
`GIT_DIR` pointed the signal and issue checkers at somebody else's
tree, where the empty one answered clean. The meter had the same shape
of hole: an absolute `$AGENT_UTILS_PYTHON` handed the Python edition
straight back through the PATH scrub, a dispatched tool the editions
model didn't name metered 0/0 clean, and `--functional --bin-dir
/nope` fell through to a skip.

A fresh survey picked this over the neighbours. Across 655 local
branches with a delta since Dec 18 the five scripts and the new test
file have no overlapping branch at all, while the interrupt survey and
the profile chart pull dagrun's selection in behind them, the
standalone check carries the package groups, and build-stamp still has
its dependents. Two shared lines ride along, the root changelog and
one registration line in the component manifest; the test file is new
rather than an addition to the cli-surface guard, because that file
belongs to #3367 check-cli-help and this slice shouldn't wait on it.
The number is surveyed rather than inherited, and surveyed again
before the commit, because two numbers moved while the neighbouring
slices were being written: issue files in reachable history run
through 3404 across 2,168 refs, no recent commit message cites 3405,
none of 613 worktrees carried a 3405 file, and 3406 is already taken
by an uncommitted worktree. That survey is local, so publication
wants the same recheck.

# Design

- The shape doesn't move. Other programs start these checks, so they
  keep their text, their exits and their caller lines, and each help
  screen now says what exits 0, 1 and 2 mean. A line that contradicts
  itself does no work: `--base` beside `--self-test` or
  `--drift-report`, `--extra-names` beside `--self-test`, and the
  meter's `--self-test --functional` and bare `--bin-dir` all exit 2
  with empty stdout, because ignoring an argument somebody named is
  how a person ends up trusting a range that was never judged.
- A file a checker can't read fails by name. Missing is a deletion and
  a directory is a submodule, so those stay skipped, while an
  unreadable file, a FIFO and anything else that isn't regular refuse
  through an open that doesn't block. Bad bytes decode as
  replacements, since every pattern here is distinctive ASCII. A link
  answers for the target text git would publish beside whatever it
  resolves to, and the two stay separate texts rather than one glued
  together. That judgment came back from review, and the review was
  right: a clean file outside the tree, ignored output present during
  the run, something under `.git/` and an empty directory all used to
  wave a scrubbed target through, so the same committed link changed
  verdicts with whatever existed on the machine. Only a regular file
  has contents beside the target, the drift report counts the target
  too, and a link can't exercise a path's exemption for it. Keeping
  the texts apart leaves the contents' line numbers true, while the
  signal checker still parses contents alone.
- Filenames carry names too. The client checker judges them beside
  contents, drift report included, and the confidential checker does
  the same with the matched token replaced in every line it shows,
  because printing the path back would publish the name in the log.
  The base gets the same treatment in the range and error lines,
  scrubbed before it's quoted and again as a finished line, because a
  branch name can arrive through `$VALIDATE_BASE` or a ticket that
  nobody typed beside the check. An unknown argument isn't scrubbed
  on top of that, since the caller's own argv is already in the calling
  log.
  A named private file has to earn its place: outside the repository,
  a readable regular UTF-8 file, at least one name, and every name the
  one alphanumeric token the scan can match, since a hyphen-joined
  line used to be hashed whole and could never fire. Errors name the
  line number and never the line, the path or a name.
- The signal checker judges its own tree whatever git variables the
  caller exported, and Python that mentions a send but doesn't parse
  is a violation of its own rather than a skip, since the syntax error
  was hiding exactly the send beside it. Its allowlist is judged for
  shape too, repeated entries included, because neither copy of a
  repeat can go stale on its own.
- A named base has to name a commit that shares history with HEAD,
  empty included, and the issue checker reports a number the base
  itself files twice instead of settling it by file order. Paths ride
  through `-z` whole, newline, tab and bytes that aren't UTF-8
  included, while a name that ends in `.md` only before a trailing
  newline isn't an issue file. Base blobs are read by the object name
  the listing gave rather than by typing the path into a
  newline-framed batch, so an odd filename can't hide an issue on
  either side or die on the encode. A directory at an issue path isn't
  the deletion it read as.
- The meter reads its model whole before anything runs and probes with
  no interpreter, engine override or interpreter variable in reach.
  Only the default binary directory may skip the functional smoke; a
  named one has to hold every executable release binary, and a smoke
  that runs answers with its own exit.

What's left stays recorded rather than absorbed. The standalone and
package checks still owe their exit codes, 75 included, and the
standalone one's contradictory `--list --subset --keep` line belongs
with a change already paying for the package groups. The schema and
spelling checks #3367 check-cli-help didn't touch for exits are the
same story where their selection is wider, and the unreadable
subdirectory the no-Any check still reads as clean is that slice's
file, not this one's.

# Acceptance Criteria

Fixture repositories drive the real scripts, with the ordinary form
beside every refusal: contradictory lines at exit 2 with empty stdout,
exit codes in every help screen, scrubbed and confidential filenames
with the token never shown, unreadable files and a FIFO, links
wherever they resolve, a deletion that still passes, private-name files that couldn't
ever fire, an ambient `GIT_DIR` over a dirty tree, a syntax error
beside a send, an empty and a tree base, a duplicate number on the
base, a poisoned interpreter environment, malformed editions, an
unnamed dispatcher, and a named binary directory that's missing,
partial, complete and then not executable. All six original cases
failed on the original code first. The review successor adds the
shapes a cold review drove through the first tip: scrubbed and
confidential link targets that resolve outside the tree, into ignored
output, under `.git/` and to empty directories, with clean and dirty
contents beside them, the drift count, a confidential base in the
range and both error lines, and newline, tab and non-UTF-8 issue names
on the base and in the change, the same slug passing beside each
refusal so the blob was really read. Those four cases failed on the
reviewed tip, while a fifth control for the signal checker passed
there and still passes. The real tree stays clean under the signal,
client, confidential and issue checkers, and strict mypy covers the
touched Python. The selected plan was only listed again for the
successor, and the farm is held until a delta review is ready at its
exact tip and the disk freeze lifts, so the meter itself still hasn't
run locally, because it probes every dispatcher; its fixture and
self-test carry that half until the farm. No tool version moves,
because repository infrastructure doesn't carry one.
