---
title: 'shepherd-state-failures: a corrupt recovery claim, state or stamp repeats or invents recovery instead of refusing'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T21:22:35+00:00
updated_at: 2026-12-13T21:22:35+00:00
closed_at: 2026-12-13T21:22:35+00:00
---

# Description

[spacecraft-preview] The recovery shepherd's incident files failed
open, each in the direction that repeats or invents recovery. An
unreadable or corrupt claim read as no claimant, so a live
supervisor claim was taken and overwritten through the atomic
rename its file mode cannot stop, and `{}` was taken too: the
one-supervisor rule broke, and judgement, acts and pages could
duplicate. The claim and heartbeat reads were unbounded and ran
under the claim flock, so a pipe could block every claim user;
heartbeat already answered transient for bad content, but it never
answered for a pipe. The dead `restore_running` claim reader did
the same quietly, answering false for damage.

Bad `state.json` became defaults, and the run then saved those
defaults over the evidence. Rounds, no-progress, wedged state,
delivered pages and the restore pid all reset, so a running restore
could be spawned again. Typed state needed no correct schema, boot
or incident: a bogus `restore_done` could suppress restore, and a
high foreign round could skip the loop and stamp give-up. A bad
stamp became absent, so terminal effects could repeat, while any
JSON was terminal, so `{"verdict":"YES"}` resumed and exited 0
without schema, boot or incident proof. The outer error reread also
used defaults, so it could page that no restore was running when
state was merely unreadable.

`recovery status` repeated the fault. A corrupt claim became null,
`no-stamp`, `unknown` and exit 0. A corrupt incident alarm silently
fell back to the one beside the claim or became null, state was
never proved at all, and a pipe hung status. The audit probed every
case on the base: corrupt state at round 0 with no restore or pages,
a bogus schema at round 999 with restore done, a corrupt stamp
absent, a two-megabyte schema-less `YES`, a live claim blocking
readable and taken unreadable, `{}` taken, and a pipe stamp needing
an outer timeout.

A reader cap alone still leaves accepted-but-unusable files. A
proved state close to its cap could pass its first save, spawn a
restore, and then refuse to record the child, which would keep
running while the failure page ruled it out and a rerun spawned a
second; a near-cap claim's pretty heartbeat resave could cross the
cap for ever; a stamp value inside the stamp cap, echoed in an
error, could cross the smaller alarm cap and leave no failure
alarm; and a proved count at the top of its type could panic past
the failure page or wrap its evidence away.

# Design

One bounded private regular-file JSON reader in `team_shepherd`
serves claim, state, stamp and alarm, and status calls the same
loaders. Only a truly absent file or directory is absent. No link
is followed, a dangling one included; `O_NONBLOCK` refuses a pipe
by type; the file must be regular, this account's, private and at
most one link, the private mode being the atomic writers' own
contract. The cap is refused from the opened length by size and
cap, a file that changes length while read is refused, duplicate
keys are refused instead of last-wins, the document must be an
object, and bad present bytes stay byte for byte.

Each loader validates its schema and the fields its decisions use.
State and stamp must match this boot and incident exactly, the
incident derived before the stamp is read. A claim must have a
twelve-hex incident, a boot, a pid that could own it and a finite,
non-negative heartbeat. The old claim shape without `epoch_key`,
`pid_start` or `supervisor_pending` still blocks, because it may be
live; a present one must be what its writer writes, an epoch key a
directory could be named for included, and registry spelling is
never judged, because callers spell one registry differently and
the directory names the team. State keeps its serde defaults for
the fields later builds added, and proves its hash, ticks, restore
start and delivered kinds, with no bound on the round and no rule
between fields. A stamp proves a stamped verdict, judge, rounds,
teams, epoch and registry string, with reason and escalation
optional for the stamp from before them and never held to today's
words. An alarm proves its strings, an incident empty only as a
start failure writes it, and its time. No loader error echoes an
unproved value, the serde error that can quote a mistyped state
field included: it names the path and the term alone, so a value
inside its own file's cap can never push the failure page past the
alarm cap.

Caps come from what the writers can make, and every writer refuses
its exact document past its reader's cap by name, leaving the
standing file. Claim and state hold fixed bookkeeping at 64 KiB.
The stamp, the one file that grows with judged teams, holds
thousands of summary rows at real path lengths at 16 MiB. The
alarm holds thousands of routes at their snippet bound at the
mebibyte the driver's report reader already takes. `judge` comes
from wrapper output, so an empty or over-256-byte token is no
identity and the harness answers, instead of a profile name
growing state or stamp past their caps. Before its first save a run
proves the whole run's headroom over the state as proved: every
field the loop can change at its longest, the recorded judge or a
whole wrapper token in its longest escaping, every page kind
beside the kinds recorded, and room for the restore time, so no
save in the loop can refuse for size after a page, an act or a
restore spawn. Status still shows a state no run may act on. A
claim this process would own, its own as it stands or one it is
about to write, must likewise have room for the exact pretty
heartbeat resave, unknown fields kept; a live foreign claim blocks
as it stands. Proved page and no-progress counts saturate, with a
high round still an operator's bound. The shared alarm writer
reaches the team driver too: its alarm effect propagates the cap,
so an undelivered detail past it fails and stays pending instead
of completing with an unreadable alarm.

A damaged claim errors under the flock and is never taken.
Heartbeat keeps transient for every bounded read failure, absent
and piped included, so the #2198
agentctl-shepherd-review7-followups retry rule does not change;
only a proved foreign owner is lost. Only absent state starts
fresh. The outer failure page rereads through the proved reader,
so damaged state pages the restore as unknown by path, from
bookkeeping it never saves, while a proved state alone names or
rules out its restore. Status proves and shows claim, state, stamp
and alarm, reads the incident alarm in the claim's epoch directory
whether or not the claim recorded an epoch key, and falls back
beside the claim only when that alarm is absent.
`restore_running` answers a result, so damage is an error by path
rather than false; that public library signature is a breaking
change, named as such in the changelog with the minor bump below
1.0 the changelog policy asks for. The synthetic previous-boot
claim in the drill gains the incident every real writer recorded. No schema, flag,
lock, directory, cadence or harness support grows, so no harness
matrix cell moves. Recovery is Rust-only, so the Python edition
moves only in version and guide.

# Acceptance Criteria

- Absent claim, state, stamp, alarm and directory stay absent, and
  every current shape, the first claim, state and stamp shapes, a
  null pid ticks, an incident-less start alarm and a claim at
  exactly its cap resume.
- Corrupt, duplicate-key, array and empty documents, wrong schema,
  boot and incident, and every damaged decision field refuse by
  path and stay byte for byte, a schema-less `YES` included.
- A pipe at every incident path refuses on a timed thread; links,
  a dangling link, a hard link, a public mode, a directory and
  every cap, named, refuse.
- A live legacy claim blocks under another registry spelling, the
  same claim unreadable errors and stays, `{}` and a pipe are never
  taken, a proved previous boot still never blocks, heartbeat is
  owned, lost or transient on the right evidence with unknown
  fields kept, and the recorded restore proves or errors.
- Every writer reads back, a stamp judging two thousand teams
  included; past each cap it refuses by name with the proved file
  standing; the judge bound answers exactly and falls to the
  harness past it or empty.
- Real status keeps absent at exit 0, shows proved state, errors
  above a proved fallback alarm and uses it only when the incident
  alarm is absent, and refuses a damaged fallback, schema-less
  stamp, damaged state, piped stamp and damaged claim without
  returning 0 or hanging.
- A real drill's stamp replaced by a schema-less `YES` refuses
  left alone, and its state damaged under a stale claim saves no
  defaults, writes no stamp, and pages the restore as unknown.
- At the exact headroom boundary the longest state save and a
  claim heartbeat still land, and one byte past it each refuses;
  a real drill's proved state at its reader's exact cap refuses
  byte for byte with no restore spawned and no stamp, and a
  compact claim at its exact cap is refused before it is owned.
- No loader error echoes an in-cap schema, boot, incident or
  mistyped field, a two-mebibyte stamp schema in a real drill
  still leaves its failure alarm inside the alarm cap, both
  proved counts saturate at `u32::MAX` beside round 999, and the
  team driver's over-cap alarm effect fails and stays pending
  with no alarm written.

# Notes

[spacecraft-preview] Filed and closed here as #3043
shepherd-state-failures, the number assigned at dispatch, free
across 1,282 refs and worktree heads and 964 unique tips and their
issue trees when checked on `45c531593`, the local `origin/main` at
dispatch, and rechecked before committing. agentctl 0.4.0, the
minor bump from this base for the breaking `restore_running`
signature, in every copy. This excludes held work and
#3042 status-request-state-failures.

Residuals, named not hidden. Adjacent profile, smoke,
subprocess-output and lock-file bounds stay out, so a piped lock or
a huge wrapper answer is its own slice, and the team driver's own
state and alarm readers were not re-audited here, although the
alarm writer's cap is shared and now fails its alarm effect, which
stays pending until a driver slice bounds the undelivered detail
itself. A claim rewritten past its heartbeat headroom under its
owner keeps the heartbeat's transient retry rule, because no
preflight can bind a later writer; it has no side effect, and the
loop stops on its retries. A deleted claim or state is truly
absent and history cannot be proved back; a same-length in-place
rewrite can tear, where the atomic writers rename a complete copy;
a file an operator made public or hard-linked now refuses under
the writers' private contract. A proved stamp resumes the shepherd
without reading state, because no effect can repeat, while status
still refuses damaged state beside it. A stamp past 16 MiB refuses
at its write, after the rounds, rather than by a teams preflight;
it pages the supervisor failure and writes no stamp. An overlong
profile name records its harness, not itself. The claim incident
is proved in shape, not re-derived from the registry, so a valid
live claim copied into this team's directory blocks safely; the
alarm incident is not matched to the claim, because a start
failure may record none and the fallback may be older; unknown
state fields still drop on a typed resave, and an epoch key is the
claim's word for status, as before. A restore recorded without
ticks still polls as dead, a future heartbeat still waits for its
stale interval, and `restore_running` changing to a result breaks
a public library signature with no caller in the tree, on the
minor bump above.

Verification is recorded in the commit body.
