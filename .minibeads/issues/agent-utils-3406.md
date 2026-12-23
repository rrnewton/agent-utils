---
title: 'embed-userguides-cli: --json names the refresh, and a bad tree writes nothing'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T18:52:00+00:00
updated_at: 2026-12-23T23:26:52+00:00
---

# Description

[galaxy-preview mu-shadow] `scripts/embed_userguides.py` is the CLI
slice that can run beside the check-residue and gh-identity work,
because a fresh survey found its script on no overlapping branch at
all and it shares no core file with either of them. The script was
already honest about sources — a bad template refused before anything
was written — so this slice doesn't move its documents, its rules, its
links or the text report callers read. What didn't conform was
everything around that: `--json` didn't parse, the help named no exit,
and the destinations weren't judged at all.

Probing the edges over a fixture repository found worse than a missing
flag. A rendered document that was a symlink got written through, so
the file it pointed at took the render and the check stayed red
however often the refresh ran. A document hard-linked to its own
template destroyed the template the same way, a FIFO in a document's
place hung generation outright, and a directory in the last link's
place left the other eighty paths refreshed behind one bare error that
named none of them. A missing `LICENSE` reported eighty-one paths
refreshed and then zero, never converging, a symlinked rendered
directory took the whole refresh outside the repository while the
check passed over that outside tree, and one render that wasn't UTF-8
aborted the whole report over an unnamed codec error. A closed stdout
traced back, and the help answered a closed pipe with exit 0.

The survey is the usual one. Across 655 local branches with a delta
since Dec 18 the script has no overlapping branch; its historical
blocker was a shared test file with 32 branches, and a test file of
its own removes that rather than working around it. Residue owns five
`check_*.py` scripts and identity owns the gh readers, and neither
touches this script. The profile chart and the interrupt survey still
belong to dagrun (126 branches), build-stamp still has its
dependents, the headless drill belongs to agentctl (120), and the
standalone check installs subsets, which wants a round of its own.
Two shared lines everyone touches ride along, the root changelog and
the scripts README, beside one registration line in the component
manifest, because the new test file has to be owned by somebody.

## What changes

- The text keeps its shape: the check's stale and violation lists, the
  current line and the refreshed list are byte-identical to the old
  code's across an ordinary sequence and a stale-plus-lint repair,
  with only the usage line gaining `[--json]`. `--json` prints one
  `embed-userguides/v1` document carrying the counts beside the stale
  paths and violations, or the paths a refresh wrote, and a refusal
  answers one `embed-userguides-error/v1` document with the same words
  stderr got, usage errors included. Only the exact flag before `--`
  earns that document for a line the parser refuses, while a finished
  parse keeps an abbreviated `--jso`. Exit 0 means current, or
  refreshed and self-checked; exit 1 means stale, a broken rule or a
  refused tree; exit 2 is a bad line or output that can't be written;
  an interrupt is 130.
- Generation judges the whole tree before it writes any of it. Every
  ancestor below the repository root has to be a plain directory where
  one exists, a link target this refresh won't produce has to be a
  regular file that already stands, a destination has to be absent, a
  regular file or a symlink, and the nearest existing parent of a path
  that needs a write has to take it. Sources that aren't UTF-8 refuse
  by name, and one long token in a document can't size the report.
- Writes land by rename from the destination's own directory. The
  symlink goes instead of the file it named, a hard-linked template
  keeps its inode, an existing document's permission bits ride through
  without setuid, setgid or sticky, a new one is 0644, and a link
  replaces a regular copy the same way. The run records each staging
  name before its open and writes through the descriptor that open
  returned, so a restrictive umask doesn't get a vote on an ordinary
  refresh. Each directory the run creates then gets an explicit 0755
  instead of a umask judgement in the preflight, because refusing
  there would reject environments the script can perfectly well work
  in, 0755 is what the ordinary tree already has, and a private
  directory around a document the script deliberately makes 0644
  wouldn't be privacy, just a surprise. That mode is the whole
  decision, so a setgid, group-writable parent doesn't pass either bit
  to a directory the run creates; directories that already stand keep
  the mode they stand with, another actor's included. The ancestors
  are judged before each directory is made, the directory itself is
  judged again before its chmod, and the whole destination is judged
  after the loop, so a symlink swapped in as a mkdir returns doesn't
  get its missing child created outside the repository or even take
  the chmod meant for the run's own directory. A refresh that still
  stops partway — a full disk, a
  permission that moved — names the paths it wrote, the directories it
  created and any destination it couldn't judge in both shapes, and a
  finished refresh runs its own check before it claims success, since
  a disagreement means the tree moved under the run or this script has
  a bug a success line would hide. Cleanup is best effort beside the
  original failure, so a staging file usually doesn't survive, but one
  in a directory that lost write permission rides along in the report
  by its relative name rather than replacing a disk-full error with
  its own permission error or turning a 130 into exit 1. Raw operating
  system errors don't carry absolute paths or staging names into
  either shape; the script names the relative path itself, a source
  behind a parent without execute permission included, since stripping
  a raw filename mustn't lose the name entirely. A name recorded
  before its syscall is a hedge for a signal alone: an ordinary
  refusal says the run didn't make the directory or the staging file,
  and the report keeps that knowledge however well a moved permission
  hides the name. A directory whose mkdir did return stays claimed
  even where an external actor deletes it afterwards.
- One guard around the whole run answers an interrupt wherever it
  lands: the parser, the help, the preflight, a publish, the
  accounting, the self-check and every reporting path are all inside
  it. The run records its current destination, staging name and each
  directory before the syscall that makes them matter, and every exit
  settles the state by judging the tree, so a signal after a rename
  names the path that landed and one before it doesn't. An output that
  may already have begun doesn't earn a second document glued to the
  first; the accounting goes to stderr instead, and the exit is 130.
  A full stdout doesn't demote that exit to 2, since the stderr
  accounting already landed, while a plain failure there still belongs
  to the output. The guard also restores the run it found, in the
  prologues of `main()` and `generate()` alike, so a signal before a
  run existed can't leave a later library refresh raising one nobody
  sent.
- The check reads destinations without following or blocking on them,
  so a FIFO or a socket is stale rather than a hang, bytes that aren't
  UTF-8 are stale while the rest of the report still prints, and a
  check creates nothing, missing directories included. A render the
  check can't read — mode 0000, or a parent without execute permission
  at either depth — counts as stale and is also named in an `unjudged`
  subset, with the rest of the report intact. Stale alone would imply a
  refresh simply repairs it, which isn't true, since generation
  refuses where it can't judge what it would replace; unjudged alone
  would move every caller's stale list for a path the check certainly
  can't call current, because current is a claim about bytes it read.
  Sources keep aborting the check, and abort it by name, since without
  them there's nothing to judge a destination against. A closed stdout
  is known before any work, and so is one whose access mode isn't a
  writable spelling, access mode 3 included; either refuses at exit 2,
  so a caller who can't receive the verdict doesn't get the mutation,
  while a broken pipe and a full disk can't be known in advance and
  keep the note after the fact.

## What deliberately didn't change

Sources still read through a symlink, and a link target that's a
symlink to a regular file still counts, because those are shapes a
repository may legitimately carry and the destination is where the
damage was. The root itself isn't judged either, since the script
resolves it and a checkout may be reached through a link. A
check-to-rename race remains — the ancestors are judged before each
directory is made and again after it, but a cooperating lane that
swaps a directory for a symlink in the instant before the rename can still redirect one
write, and closing that honestly wants directory descriptors
throughout, which is bigger than a CLI slice for a script the gate and
one lane at a time run. There's no lock against two refreshes at once
for the same reason; the self-check is what catches the ordinary
disagreement. Access lists aren't judged, and `os.access` is a
preflight rather than a proof, which is why the partial report exists.

## Evidence and what's owed

The tests drive a fixture repository the script's own tables describe,
counts included, so a new document or link joins it without a test
edit, beside a library harness for the partial and interrupted
refreshes; the successor's evidence came from fixtures alone. All nine
original cases failed on the original code first, and the ordinary text
matched the old code's in twin fixtures. The cold review then found the
run around the edges wanting: a restrictive umask broke an ordinary
refresh, an interrupt between syscalls lost what had landed or
tracebacked in the output, a failed cleanup replaced the real error,
and one unreadable render still aborted the check. The seven cases
that review added fail on the reviewed tip first, and the probes beside
them swept one interrupt across every executed line of the generate,
check, help, parser and failure paths, injected operating system
failures at the neighbouring publish syscalls, and reran the reviewer's
own probes. Two delta reviewers then converged on one class the guard
had missed: the run threw away knowledge it already had, claiming a
directory and a staging file a refused syscall never made, building
below a symlink swapped in mid-loop, answering an interrupt to a full
stdout with exit 2, writing the whole tree for a stdout in access mode
3, losing a source's name behind a closed parent, and leaking its run
where a signal landed in the prologue. The six cases those reviews
added fail on that tip first, and the reviewers' own probes, rerun
against the successor, show the outside directory empty and unchmodded,
every closed parent named, and no run leaked at any traced prologue
line. The ordinary text, JSON and help still match the reviewed tip's
byte for byte across a fresh check, a refresh, a current check, a no-op
refresh, a stale-plus-lint repair and a preflight refusal; against the
parent, only the usage line gains `[--json]`. A delta review comes
before any
farm run, the farm's selected validation is the real proof for the
neighbouring packaging and infrastructure tests and the whole-tree
types step, and a gate in position is owed after it.

The number was surveyed rather than inherited, and it's 3406 rather
than 3405 because the residue slice running beside this one was
picking its number in the same hour. Across 2,167 refs, issue files
run through 3404, no commit message cites 3405 or 3406, and none of
the 612 worktrees carried either file. That survey is local, so
publication wants the same recheck.
