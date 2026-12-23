---
title: 'workstream-check-cli: --json is the whole of stdout when the checker refuses too'
status: open
priority: 2
issue_type: feature
assignee: mu-shadow
labels:
- validation
- cli
created_at: 2026-12-23T12:04:17+00:00
updated_at: 2026-12-23T16:18:33+00:00
---

# Description

[galaxy-preview mu-shadow] The CLI cleanup plan for the rest of the suite
puts `scripts/workstream_check.py` with setup and dispatch, among the
operator commands that ship nowhere, and the shared contract says
`--json` prints its record on stdout and nothing else, errors included.
This checker already had the successful half. A clean run and a run with
alarms both print a schema-1 report, and its help states the exits. The
failures printed nothing a caller could parse, though, which is awkward
for a tool whose whole job is to feed a nightly section: a bad line, a
missing tracker and a baseline that couldn't be read all left stdout
empty beside prose on stderr.

Probing it turned up sharper things than the missing document. An empty
`--tracker=` read the current directory, because that's what `Path("")`
means, so standing in a clean tracker turned a dropped argument into a
pass. An empty `--now=` fell through to the real clock, an empty
`--baseline=` quietly meant no diff, and an empty `--write-baseline=`
dropped the write somebody asked for while still reporting success. Bad
bytes in a capture or a baseline raised a traceback at exit 1, which is
the exit that means alarms here. A directory wearing an issue file's
name did the same, and so did odd frontmatter in a file that made no
workstream claim at all. A cold review then pushed the same promise
further, and it was right to: an instant at either end of the calendar
overflowed after it parsed, a 5000-digit integer beat the JSON loaders'
catch, `NaN` in a baseline's changed field came back out of `--json` as
something no strict caller can read, and an empty `--agents-json=` never
joined the empty-value answer. The claim rule was the sharper finding,
because it asked whether the raw frontmatter mentioned the word anywhere,
so an ordinary issue about this checker took the whole nightly down with
it while a record whose claim the parser had decoded from an escape was
dropped in silence. The delta review of that successor found the same two
promises unfinished, so the farm still hasn't run. A lone surrogate was
`NaN` wearing a string: both loaders handed one straight back out of
`--json`, a claimed record's quoted YAML did the same, and text mode
tracebacked on it at the exit that means alarms, while a name that wasn't
UTF-8 reached a source and an error path surrogateescaped. The claim rule
had two holes of its own, because a nonempty `issue_type` shadowed `type`
entirely -- a clean `type` claim was nobody's record, though malformed
labels beside it suddenly made the file this checker's -- and an escaped
claim inside a block that wouldn't parse still vanished, since the
fail-closed branch searched the raw text for the literal word. The next
delta review cleared all three and found two holes the earlier rounds
hadn't reached, beside a smaller collision. The gate's Python 3.12
decodes far deeper than its encoder can write back, so a baseline field
nested 990 deep loaded cleanly, replaced the write target and then died
in `json.dumps` at the exit that means alarms -- a window the
10,000-deep cases sat past on every interpreter, which is how a review
on a newer Python hadn't seen it. No write of a document was checked
either, so a full log disk or a broken pipe tracebacked the report and
both documents at exit 1, help exited 0 for text nobody received, and a
refusal whose stderr couldn't land lost its verdict even though its
document arrived whole. A shown-key collision, finally, only refused
where persistence noticed it, while the plain report published two
records under one key at exit 0. The nesting bound and the checked
writes held up in that round's delta review, but the collision fix
didn't, and it was a regression rather than a leftover. The new
load-time check asked only about stubs, reasoning that a collision
between owning records was the duplicate id already named, and the
premise isn't true: nothing keeps `::` out of an id or a file name, so
an owning `a` in `b::owning::c.md` beside an owning `a::owning::b` in
`c.md` spells one key through two splits, with no duplicate id
anywhere, and the mirror-image splits do it for a stub against an
owning record too. The reviewed head had at least refused the diff and
the write, because its persistence helper keyed every record. Removing
that helper traded a guard that worked for one with a hole in it, so
the plain report ran clean, a diff against an empty baseline lost a
record, and a write produced a baseline the checker's own loader
refused for a repeated key. The delimiter delta then held up, but
its review found an untouched hole beside it in tracker discovery,
which broke the same promise in two ways. `is_dir` doesn't give the
same answer on every interpreter -- the nesting trap again -- so a
chmod-000 or read-only tracker, a `.minibeads` at 000 beside a
clean root and a tracker name that's too long all tracebacked on
the gate's Python 3.12 at exit 1, the alarms exit, with empty
`--json` stdout and the other trackers' errors dropped with it.
Worse, `glob` swallows a permission error on both interpreters, so
an unreadable `issues/` or `.minibeads/issues/` holding a hidden
record looked empty: the checker read whatever fallback had
Markdown instead, reported only that record at exit 0 and wrote a
baseline from it, which is a nightly passing over records nobody
read. A plain `try`/`except OSError` around the old helper couldn't
have closed that second shape, because the glob never raises it. The
discovery delta held up, and its review found what the names discovery
now hands over without statting them ran into next: an ordinary
`read_text`, which assumes a regular file. A FIFO wearing an issue
name hung the nightly for ever, with a writer attached it read as a
stream, `/dev/null` counted as a file that said nothing, and
`/dev/zero` spent memory until it tracebacked at the alarms exit with
empty `--json` stdout. The same unguarded open sat behind the
captures, the baseline and the baseline write, where a target with no
reader hung before any report and `/dev/null` discarded a snapshot
the report then claimed existed, so the class closed in one amend
rather than only where the tracker showed it.

A fresh survey picked this as the next slice rather than the residue
list. Across 618 local branches with a commit since Dec 18, the checker
and its tests have no overlapping branch at all, and no caller in the
repository spells its flags. Agent-usage still drags a version copy into
a busy manifest and lock, the planner and wrkviz overlap the gh-identity
work, and gate and validate, local-ci-hub, wrkslots and vibe-talk are
all crowded. Farmd, identity and agentctl aren't touched. Repository
infrastructure as a component is busy, because it owns most of
`scripts/`, but this slice moves two files in it, and the root changelog
is shared the way it is for every slice.

The number is surveyed rather than inherited. Across 2,104 refs, issue
files that have ever existed in reachable history run through 3387, no
commit message cites 3388, and none of the 561 worktrees carries a 3388
file. That survey is local, so publication wants the same recheck.

# Design

- One document, `workstream-check-error/v1`, carries every problem as a
  `path`, a `field` and a `message`, beside the `exit_code`, and the
  same words still go to stderr at exit 2. It covers a bad command line
  argparse raises itself, a bad or empty instant, tracker and capture
  errors in the order stderr prints them, an unreadable baseline, and a
  baseline write that can't land. Keeping the whole list matters here:
  the loaders already collect every problem in a tracker rather than
  stopping at the first, and a document that kept only one would lose
  exactly that.
- Alarms keep the schema-1 report exactly, because they're the answer
  rather than a failure of the checker, and a clean run, text mode, the
  baseline format and every exit code for a line that meant something
  don't move. Help stays text, and it now names both documents beside
  the exits it already stated.
- Only the exact `--json` before `--` earns an error document. Argparse
  never swallows a bare flag as another flag's value — it refuses that
  flag its argument instead — so the flag behind a bad word counts,
  while `--tracker=--json` stays an inline path and `--json=1` stays a
  usage error rather than a request. An abbreviation argparse accepts
  still works on a line that parses; it just doesn't earn a document for
  a line that doesn't, which is the line the other Python tools took.
- A value somebody named must not be empty, and every empty flag is
  named in one answer before any work runs, so nothing writes a baseline
  on the way to a refusal. A whitespace path is still a path, though:
  only the empty string has the special meaning that caused the trouble.
  Inputs that can't be decoded or read refuse by file and field instead
  of raising, and so do the ones that decode to something unusable. An
  injected instant is validated once, for its Eastern day, that day minus
  two, its UTC form and its epoch reading, rather than at each later use;
  progress that leaves the calendar in Eastern refuses by file and field;
  and both JSON loaders reject non-finite constants and numbers beside
  the plain error an over-long integer raises, since a diff shouldn't be
  able to put `NaN` on stdout. A lone surrogate refuses with them. The
  loaders scan for one before decoding, in the shape of the agentctl
  profiles loader, so a discarded duplicate key and an ignored capture
  field refuse just as `NaN` in one already did, while a valid pair and a
  literal escape keep working. The same string-aware scan bounds nesting
  at 128 levels, the line the suite's strict JSON reader draws too, so
  brackets inside a string never count, an ignored or discarded deep
  field refuses like `NaN` in one, and every interpreter gives the same
  answer, which catching the encoder wouldn't have; a claimed file's parsed frontmatter and
  record fields are checked whole by field, unknown and shadowed ones
  included, because which field reaches the report depends on the rest of
  the record. A name that isn't UTF-8 isn't the file's fault, so it's
  shown byte-escaped wherever the checker shows a source, a tracker, a
  host label, a baseline or an error, with matching left on the raw
  spelling. The shown key is also the persisted one, which lets a
  baseline for such a file read back as no change. A collision between
  shown keys refuses when the trackers load, before any baseline is
  read or written: that key is the identity the report publishes, so a
  caller keying the plain report shouldn't lose a record just because
  nobody asked for persistence, and the checker still won't write a
  baseline its own loader would refuse. Every record is asked, since
  no kind is safe: byte-escaping can make the collision, two stubs can
  simply share an id and a file name, and the key's own delimiter can
  do it in plain ASCII, because an id isn't validated beyond
  nonemptiness and a file name may carry `::`, so different splits of
  one key collide owning against owning included. The one pairing left
  alone is an owning id already seen under that same key, whose key
  repeats only because the id does and which the duplicate check has
  already named. Every other record past the first under a key draws
  the key error, so a colliding key is always named, though a
  duplicate that was already represented under it isn't the record
  that draws it. Validating the id's charset would
  have been a bigger, breaking decision than this slice needs, and it
  couldn't have stopped at ids anyway. Every product goes out through a checked descriptor write in the
  shape the memory-floor slice settled -- the report in both modes, both
  documents and the help the parser prints itself -- refusing at exit 2
  with the reason where it can still be written, and the parser owns its
  usage refusal too, so that refusal keeps its ordinary form even when
  its document couldn't land. Stderr is best effort throughout, since
  commentary that couldn't land shouldn't move a verdict the document
  already earned. The writer uses UTF-8 with backslashreplace whatever
  the locale claims, which keeps a word that isn't UTF-8 in the same
  escaped spelling on both streams and lets a text report carry words an
  ASCII stdout couldn't print. A file that makes no workstream claim isn't this checker's to
  refuse, surrogate included, and the fields decide that claim once the
  frontmatter has parsed: either kind field or the labels, each read on
  its own and a list holding the word counting too, with selection and
  refusal asking the same question, so a title about workstreams claims
  nothing and an escaped claim the raw text never spells still owns its
  file. A block that won't parse can't say who claimed what, so the
  mention alone fails closed there and nowhere else, beside an issue
  file nobody could read; the mention test decodes the escapes first,
  which keeps it as crude as it always was, since an escaped title or
  comment counts exactly as the literal one did, while a doubled
  backslash stays a backslash and doesn't spell the word. Discovery
  lists each candidate explicitly for the same reason. The tracker
  itself is only statted, which names a too-long name or a symlink
  loop by the path somebody gave and leaves an execute-only tracker
  whose issues can be listed still running; then `os.scandir` lists
  `.minibeads/issues`, `issues` and the root in the order the checker
  always used. Missing, not a directory and genuinely without
  Markdown keep falling through, since an empty directory is what
  the fallback exists for, and any other `OSError` becomes an input
  error on field `tracker` carrying the real error, so the other
  trackers still join the same document. Discovery returns the
  listed paths for the loader to reuse, because a second listing
  there would re-open the same question if access changed between
  the two calls, and matching names by their suffix keeps exactly
  what the glob matched, hidden files included, without statting an
  entry a read-only directory won't let anybody open -- that refusal
  stays the file's own when the loader reads it. Every file position
  then goes through one shared open, because the refusal discovery
  rightly left to the file still has to be picked up somewhere. The
  open is nonblocking and the descriptor answers for itself with
  `fstat`, in the shape the rest of the suite uses, since statting a
  name first would let a swap between the look and the open re-open
  the hang. A FIFO refuses without consuming whatever a writer put
  there, a device refuses by name, and what the kernel refuses keeps
  its real error -- a socket's `ENXIO`, a denied directory's
  `EACCES`, and the `EISDIR` a directory always had, which the helper
  says itself because a descriptor open of a directory succeeds.
  Links aren't refused, so a link to a regular file stays the ordinary
  spelling in every position and a capture's age still comes from the
  descriptor that's already open. Writing creates with the mode an
  ordinary create used and opens without truncation, so regularity
  comes before anything is cut: a FIFO with a reader standing by
  receives no baseline, one with nobody attached refuses as `ENXIO`,
  and an existing target keeps its permissions and its inode. The
  snapshot is encoded before the target opens, as `write_text` encoded
  it before opening anything.

What's left stays left, and it's worth naming. The checker still has no
`-C`, no discovery and no `adv`, and it doesn't need them: its inputs are
named files rather than a project, and one command doesn't hide a daily
one. A baseline write isn't atomic, so a crash mid-write can leave a
truncated snapshot the next run refuses by name; that's a durability
question rather than a command-line one, and it belongs with whoever
gives the nightly a real timer. A genuinely huge regular file has no
size cap either, since choosing that bound is a different decision
from refusing a special file. Repeated singleton flags keep argparse's
last value, as they do in the sibling tools.

# Acceptance Criteria

The tests drive the script as a subprocess, the way the existing file
does. They pin the error document's exact keys over a usage error behind
a bad word, two input errors in order, a bad instant and a write that
can't land, with text mode asserted empty beside them and an alarming
run asserted not to move. They cover the scan (`--`, `--json=1`, an
abbreviation, an inline path that spells the flag, and a flag argparse
refused to swallow), each empty value by name, an empty tracker standing
in a clean tracker with no baseline written, undecodable captures and
baselines, a refused diff that leaves the write target alone, a
directory wearing an issue name, frontmatter that claims a workstream
beside frontmatter that doesn't, and the help screen. Eight of the new
cases failed on the old code first. The review round pins a title mention
beside each malformed field and a mention inside a longer name, claimed
files whose claim never appears literally beside the claim inside the
malformed list itself, an unparseable block with and without the mention,
instants and progress at both ends of the calendar beside the last ones
that still run, big integers and every non-finite spelling in both
loaders with the write target left alone, deeply nested JSON, and every
empty flag in one answer. Most of those failed on the reviewed code
first. The delta round reads every report and error document back as a
strict caller would, since Python's loader won't say no to a lone
surrogate on its own. It pins a surrogate wherever one can sit in a
capture or a baseline, in JSON and in text with the write target left
alone, beside the valid pair and literal escape that still run; a claimed
record's front and record titles, next step, unknown field, lanes and id
by field, with an unclaimed surrogate left alone; a non-UTF-8 tracker,
issue, baseline, host label and bad word shown escaped, a baseline that
round-trips, and the collision byte-escaping can make; and both claim
holes, from the shadowed clean record that now joins the report to the
escaped mentions that fail closed and the escapes that never spell the
word. Twenty-two of its 27 cases failed on the reviewed code first. The next
round pins a changed baseline field nested 990 deep as lists and as
objects, in both modes with the write target asserted untouched, because
990 is the depth that actually kills the gate's Python rather than one
that's merely large; an ignored and a discarded deep capture field beside
the exact 127/128 bound and the brackets inside a string that still run;
`/dev/full` and a broken pipe for the clean, alarming and text reports,
both documents and help, with each refusal still in its ordinary form on
stderr and stderr full beside a refusal and a usage error; and the
collision in the plain report before a missing baseline is even read,
from byte-escaping and from two stubs that simply share a name. The four
cases that round added or changed failed on the reviewed code first. The
delimiter round sits its three cases beside the stub ones -- owning
against owning, owning against stub and the mirror-image split, each in
the plain report in both modes, in a diff against an empty baseline and
beside a missing baseline with the write target asserted untouched --
with the controls that keep the suppression exact: delimiters that
don't collide still run, a duplicate owning id in two same-named files
is still named by id alone, three stubs under one key draw two key
errors, and a colliding key is always named even where the
duplicate itself was already represented under it, in every tracker
order. Its four cases failed on the reviewed code first. The
discovery round puts an unreadable or execute-only preferred
directory beside each fallback it used to get read in its place, in
both modes with the write target asserted untouched, and a
`.minibeads` nobody can enter beside a clean root; the too-long name
pins the real error without depending on permission bits, with
looped trackers and preferred directories beside it, and an
unreadable tracker at 000, 444 and 111 joins the other tracker's
error in either order. The controls matter as much: an empty
preferred directory still falls through, as do one without Markdown,
a candidate that's a file and a broken symlink, an execute-only
tracker whose issues can be listed still runs, and a directory that
lists but won't let its files be opened refuses by the file.
Permission cases skip themselves where the process can still read a
chmod-000 directory, root included. Six of its seven cases failed on
the reviewed code first, the empty-directory control passing as it
should. The special-file round puts a FIFO in each of the four
positions, every run carrying a timeout of its own so a regression
fails the gate instead of hanging it: an issue FIFO beside a clean
record, a clean root and a bad neighbouring tracker, in both modes
with the write target asserted untouched, a link to a FIFO, a pipe
whose writer's bytes are still there afterwards, and `/dev/null` as
an issue, a capture, a baseline and a write target, with a reader
standing by the write target to show it receives nothing. The
controls are a link to a regular record, capture and baseline, a
baseline written through a link into a longer file whose permissions
survive, a dangling link and a new file's mode under a stated umask,
CRLF endings and a genuinely empty issue file, a directory keeping
its Errno 21 in each position, and the read-only directory above still
refusing by the file with Errno 13. Its three special cases hung and
failed on the reviewed code first, the controls passing, the file
passes 108 locally on the gate's Python 3.12, strict mypy is clean
over the whole tree, and the earlier 242-check probe still passes,
closed stdout and a file-size limit included, beside extra probes on
Python 3.12 and 3.14 over sockets and devices in every position, a
hundred FIFOs under a low descriptor limit, injected `fstat` and
truncation failures that don't leak a descriptor, hard links, a
file-size limit on the baseline write itself and ordinary output that hasn't moved a
byte.

No tool version moves, because repository infrastructure doesn't carry
one. Another delta review comes before any farm run, and the farm still owes
the selected validation, which is where the Python types step reads the
whole tree and where the neighbouring infrastructure tests run. A gate
in landing position comes after that, and this slice doesn't claim it.
