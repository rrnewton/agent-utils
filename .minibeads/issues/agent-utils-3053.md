---
title: 'lineage-state-failures: a repeated change is new again, a token can run two sessions, and unreadable is not absent'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T03:35:47+00:00
updated_at: 2026-12-14T03:35:47+00:00
closed_at: 2026-12-14T03:35:47+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/lineage.rs` is session lineage (#686
agent-turnover): the observation around a lifecycle command, the append-only
entries file, history with its archive and live fill and rename walk, and who
ran a session. Rust only; the Python edition has no history, so there is no
mirror. The substance is that module and its tests, the guide's lineage
section, changelog and version copies. `append`, `read`, `history`,
`session_owners` and `Observation` keep their signatures, so restore, turnover
and session transfer need no edit; `cli.rs`, the session-selector census and
the turnover journal are out, and no harness cell moves. The audit traced every
case below on cached `origin/main` `71679fb53` with no build; this branch is
the local `origin/main` at dispatch, `6fb998b7f`, which leaves lineage
untouched. The number was free across 910 refs and 410 worktree heads when
checked (992 unique tips, 636 unique issue trees), with #3051
kill-pid-state-failures and #3052 lean-hook-shell-escapes in flight. Held work
is excluded apart from the guide, changelog and version copies.

Lineage is advisory for routing, and that is not the complaint. It is the
operator's only answer to which conversation a name ran, where it went and who
ran a session, and ordinary repeats, a turnover whose append failed, an
unreadable record and a boot clock each broke a promise, usually silently.

A change recorded once could never happen again. The repeat search read the
whole file, so a rename there, back and there again wrote nothing the second
time in either file, one token bound A, B, A, B ended history at A, and a
token and session that ended, ran again in place and ended again kept only the
first end. A concurrent `stopped` and `died` kept whichever writer won the
lock with no rule saying so, and a matching entry with no usable `seq` stopped
the search and let a real repeat in beside it.

A token was not a generation, so the live session could vanish. History said a
generation is its token and session and then keyed recorded, derived and
statuses by token alone, a rename suppressing a generation too. Turnover keeps
the token and changes the session, and its two appends are warnings only, so a
lock held past five seconds, a foreign schema or a full disk lost the live
session from history for good; a session changed by a build without lineage
was the same. A derived entry took the record's `created_at` as its time, so
an unrecorded turnover could be dated before its own line began and leave the
default view. The other direction invented generations: a failed adoption
archived as a diagnostic was derived as one, and two archive entries for one
token and session derived twice in directory order.

Unreadable read as absent, and any change fit any command. A record read was
two `ok()?`s, so absent, both layouts, unsearchable, corrupt, tokenless and
another name's record were one value, a failed registry listing was an empty
registry, and an unbounded read put a FIFO or a link to `/dev/zero` in front of
every lifecycle command. A record readable before and unreadable after a stop
was `ended stopped`; one unreadable before and readable after a start was a
new line for an agent already there. Token and session changes were planned
for every action, so a stop racing a fresh start ran two unrelated agents
together on the old line and a takeover on a changed session recorded
`rebound` and lost the takeover. Rename checked neither token nor the target
it saw before, and a named `revive --archived` recorded nothing.

The clock chose the current line, and a rename cut could miss. Entries sorted
by time alone, missing and untyped times as zero, so a boot clock set back
between a stop and a fresh start showed the old line only, and a foreign entry
carrying a `line` or a record's creation competed on the same axis. A rename
`from` was any text joined into a path, `../elsewhere` included, `to` was
trusted the same way, the cut was the last rename to a name whatever token it
carried, a missing away entry took the whole former file and a reused name's
later agent, and depth eight truncated a ninth rename with no problem.

State reads were unbounded, and no answer could be partial. History hung on
the FIFO the writer refused, a link had no bound, append and the archive scans
read whole files with no cap and dropped directory errors by `flatten`. `{}` was
an entry, a missing or other-family schema was one a writer appended beside, a
known kind needed no seq, time, line or token and its text carried terminal
controls into the render, a planted maximum seq wrapped or panicked the next
append, and a first append synced the file and not its directory. A session
search dropped an unlistable lineage or archive, an unreadable or torn file, a
corrupt archive record and a failed registry listing, then said no agent ran
the session and exited 1.

# Design

A repeat is a statement about the latest state, not about history, and no time
window decides it: a restore and a manual revive can be minutes apart and a
rename back and forth seconds. A generation repeats only while the same
relation, token and session stands with no later generation of that token on a
different session. An end repeats only while no later generation of that token
and session ran again, and the first end's reason stands, now as a rule. A
rename repeats only while it is still that token's newest rename in that file.
Takeover and handback stay exempt, damaged entries prove no repeat, and both
interleavings of a concurrent end and resume, restore's direct
`fresh-after-restore` beside its observation and a turnover rerun are each
written once.

Recorded, derived and status keys are all token and session, and only a usable
generation suppresses a derived one. Derived entries dedupe by that key in
archive entry order, this name over a former one and live outranking archived;
a `-adopt-failed` suffix or `adopt_failed` lifecycle is not a generation or a
session owner. A derived live generation is current by construction and kept
in the default view whatever the record's clock says. Its time stands as
`record_created_at`, in text as when the record was created, and never as `at`
or a session start; an undated one is a problem, an archived one placed at the
end and claimed by no default view. A status is by place too, so an end ends
the generation before it and not one that ran again afterwards, and a live or
archived record is consumed by the latest occurrence no end closed: a live
revival, under its own or a renamed name, leaves the ended occurrence ended.

A snapshot entry is absent, present or unreadable with a reason. Only
`agent.json` not found is absent; both layouts, a name mismatch, corruption, a
missing token, a link, a pipe, a directory and an over-cap file are unreadable.
Records are read as regular files with no link below the registry and no
blocking, under the one named 16 MiB cap. An unreadable name plans nothing for
itself and warns beside the lanes that did change, and an unlistable registry
plans nothing at all. Then one transition table: start and adopt take absent
to present; stop and retire present to absent; bind a session change on one
token; takeover and handback the same token and session on success; revive and
restore the token and session changes they already took, and a named revive
also absent to present as `revived`, since no predecessor is proved; new names
in `revive --all` and restore stay another process's. Rename requires the
target absent before, the source gone and the same token after. There is no
blanket success gate, because restore and `revive --all` record the lanes they
did revive on a nonzero exit and a failed start can leave a real record. The
guide names `bind-profile` and `rebind-slot`, which the code observed all
along; the held `cli.rs` help list is not this slice.

The current line is the last usable entry of the name's own file, in file
order. Recorded files keep their relative order, a proved former segment is
spliced in before the rename that names it so a cycle reads causally, and
derived archived records are placed by record time around the usable entries,
the live one last. Only a usable generation counts a session. A rename source
or target must be an agent name, the cut matches the rename's token and
occurrence as well as its target, and a missing away entry is named in
`problems` instead of taking the whole former file or its archive. Entries are
taken once, so a cycle needs no depth; at most 256 names are loaded, a ninth
rename is followed, and the bound is reported when it bites. The name bound
alone does not bound nesting, since two files can alternate distinct-token
rename pairs so each segment exposes another, so the walk is iterative with
rename cuts indexed at load and a file's taken entries a prefix: each loaded
entry is indexed once, each taken entry cloned and emitted once, no segment
rescans a file, and work and heap grow only with the loaded entries,
themselves bounded by the name bound and
file cap, however deep a planted two-name chain runs.

One bounded regular-file reader serves entries and records: parents below the
registry the caller named are directories and no link, the file itself is
opened with no link followed and no blocking, and the cap is named in the
error. Sixteen MiB of entries is tens of thousands of lifecycle changes, and a
file past it is a problem to report, not a file to truncate; an append that
would cross it refuses too. Directory listings are in name order and every
error is a problem. Parse keeps foreign and unknown lines for display, as the
design promises, but only a usable `agentctl-lineage/v1` entry of a known kind
decides repeats, lines, ends, derived gaps or session owners: this file's name,
a positive seq, a readable time, a line, a token, a session that is text when
it stands, and a relation, reason or one agent-named rename end. `{}`; a
missing, untyped or other-family schema; and a known kind that is not usable
count unreadable and stand raw beside the warning. A v1 unknown kind is ignored
by the compatibility rule and keeps its sequence, so no number is reused; a
line of no schema this file owns gives none. Sequence addition is checked, a
writer writes no entry a reader would call damaged, append-only stands with a
torn line appended past, and the directory is synced so a crash cannot lose
the name of a synced first entry. Terminal and direction controls are exact in
JSON and escapes in text, and token-bearing paths are masked.

Session owners refuse a partial census by name rather than answer nobody: an
unlistable lineage, archive or registry, a lineage entry that is no agent name,
an unreadable, torn, damaged or foreign file, a corrupt archive record and an
unreadable live record. A torn line is damage there too, and a recordless
archive directory is not; a diagnostic and a v1 unknown kind own nothing.
History keeps showing what it can, with the damage in `problems`, archive and
live damage included, and no unreadable lineage fails a lifecycle command.

# Acceptance Criteria

- Rename there, back and there again in both files; rebound A, B, A, B on one
  token; end, run in place, end again, with a concurrent end keeping the first
  reason. Beside them, both interleavings of a concurrent end and resume,
  restore's direct entry plus its observation and a turnover rerun, each
  written once, and a matching entry with no usable seq proving no repeat.
- A turnover with no appends shows the live session in the default view, dated
  as a record and not a session; a rename with no start shows the generation; an
  adopt-failed diagnostic by suffix or lifecycle shows none; two archive entries
  for one token and session show one, live outranking archived; and statuses
  follow token, session and place, a live revival under its own or a renamed
  name leaving the ended occurrence before it ended.
- Corrupt, tokenless, both-layouts, name-mismatched, linked, directory,
  over-cap and FIFO records, before and after, plan nothing and warn, and none
  of them blocks. The transition table by action, including a stop racing a
  fresh start, a takeover on a changed session, a rename onto a standing target
  and onto a different token, a named archived revive, a new name in `revive
  --all` still skipped, and a nonzero restore still recording its lanes beside
  an unreadable one.
- A new line dated before the old one is still current and a cycle reads
  causally with every clock backwards; missing and untyped times are problems; a
  foreign or unknown line decides no line; an invalid and a traversing rename
  end are problems; a token-matched cut and a missing away entry do not take a
  reused name's later agent; a ninth rename is followed, a bound is named and
  a deep two-name chain needs no call depth; and an undated archived record is
  not zero.
- FIFO, link, linked parent, directory and over-cap entries and records; `{}`
  and a known kind with no seq, time, line or token; a missing and an
  other-family schema; a maximum seq; terminal controls in a session; a torn
  line still reported and appended past; and a created file syncing its
  directory. Session owners refuse each partial census by name, a recordless
  archive entry standing, and history shows the same damage in `problems`.
- The guide says a repeated rename or rebind is recorded again, a token that
  changed session without an entry is filled in live, an unreadable record is
  not an absent one, the current line follows append order and not the clock,
  and a session search that cannot read everything says so instead of naming
  nobody.

# Notes

[spacecraft-preview] Resolution: repeats are judged against the latest state,
a generation is its token and session, one proved transition table writes what
an action can cause, append order chooses the current line, state reads are
bounded and only a usable entry decides, history names its damage and a session
search refuses a partial census; agentctl 0.6.1, the patch above 0.6.0 at
assembly, in every copy.

Residuals, to name rather than fix here. Observation is still two snapshots
around a command, not the command's own journal: a concurrent change of a shape
the action could have caused, above all inside restore and `revive --all`, can
still be attributed to it, and a late duplicate generation after an end is the
one the latest-state rule deliberately keeps once. Commands with no
observation, reset, repair, migrate, restart and handover among them, still rely
on the derived fill and show `unknown` or `revived` rather than their own
relation; adding actions is a `cli.rs` slice, and its help list still omits
`bind-profile` and `rebind-slot`. A session selector census that conflicts is
the held native session work, and this module takes the one session
`session_of` names. The archive fill of a proved former name is still by name,
so an unrecorded later reuse of that name can stand beside the segment; no
record time proves which side of a rename a clock set back put it on. A parent
proved a directory can be replaced before the file is opened, as advisory state
reads elsewhere accept; every standing link is refused. One torn or foreign
lineage file refuses a session search until it is repaired or the build is
upgraded, because the alternative is naming nobody. Advisory stays advisory:
nothing makes routing, liveness or a lock read lineage, and no append failure
changes a command's outcome.
