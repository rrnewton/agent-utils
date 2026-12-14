---
title: 'chat-lookup-state-failures: bridge discovery proves its pool and a reply ID outranks liveness'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T01:02:58+00:00
updated_at: 2026-12-14T01:02:58+00:00
closed_at: 2026-12-14T01:02:58+00:00
---

# Description

[spacecraft-preview] `rs/agentctl/src/chat_lookup.rs` is bridge discovery:
`REGISTRY/bridges/` plus the per-user index `chat run` writes, the short
`chat reply`, `thread`, `sent` and `help` commands, the rename binding
guard's and `chat bindings` unchecked evidence, list ordering and `!who`,
`chat health`'s registry, the plain-`agentctl` `PATH` probe,
`chat migrate-state`, and registry discovery itself. Python mirrors
discovery and registry location; Python has no resolve, register, probe or
migrate. The substance is that module, its Python mirror, small caller and
runner-lease proofs, tests, guides, changelog and version copies. No harness
cell moves, so the matrix is unchanged; the bridge index schema, the public
unchecked path shape, prompt forms and caps' numbers are unchanged, and no
flag or configuration is added. The audit probed every case below on
`c3cb1b867`; this branch is the local `origin/main` at dispatch, `5f444af5e`,
which adds #3046 turn-state-state-failures. Held #3047
chat-event-sink-state-failures and #3048 work-state-state-failures are
excluded apart from guide, changelog and version copies, so this lands after
them or is rebased carefully. Number 3049 was checked free in the checkout,
every branch and worktree, the GitHub issues and pull requests, and the
registration home.

Damage was an empty pool. In Rust a sealed `bridges/` over a valid bridge, a
file, a dangling link, a sealed or file index and corrupt, wrong-schema,
sealed, pipe, linked and relative entries all read no candidates and nothing
unchecked, so rename warned about nothing and `chat bindings` said none. A
symlinked public index and a public entry were read, although the writer
makes both private and refuses a linked index. A valid entry padded to the
16,384-byte bound with garbage after it was accepted, because only the bound
was read; an oversize entry and a time past u64 vanished silently. Python
raised `PermissionError` out of discovery for a sealed `bridges/` or index,
the list and rename paths included. Discovery did return its skipped
bridges, but `resolve` never consumed them: a valid bridge beside a corrupt
one, both targeting the caller, resolved silently, the one answer a partial
pool cannot give.

Both caps were exact-looking. The index took 256 directory entries before
the `.json` filter or any sort, so 5,000 temporary files hid the one valid
entry, 600 corrupt JSON names could crowd it out, and neither said so;
Python stopped counting at 256 suffixes in directory order. `bridges/` had
no cap and inspected every entry, a `README` included, however a corrupt
neighbour's answer was then dropped by the lookup. Registration never read
itself back: into a flooded index it returned success, so prompts printed
short commands that could not find the bridge, and a regular file could be
registered. Threads of one process collided on a PID-only temporary and
removed each other's. Duplicate index entries for one state chose a registry
by filename, a `bridges/` link beat an index claim for another registry by
read order, and `chat health` took the first duplicate and missed a state
recorded through a link. Pruning deleted a proved entry whose `bridge.json`
was momentarily absent or a pipe. Identity was canonical spelling, so
bind-mount spellings of one state were two bridges and of one registry two
registries, and two dangling links to one gone state plus its index entry
were three unchecked paths.

The lookup put liveness before the reply ID. Any flock holder counted, so a
shared probe lock or a `.run.lock` link to an unrelated locked file made a
stopped bridge live and uniquely chosen, while a runner in another PID
namespace was invisible to `/proc/locks` although the lease probe exists for
exactly that. A stopped bridge that gave `001` beside a running one with
`501` answered no bridge gave `001`, corrupt aliases were no such ID beside
a good bridge and alone, and a corrupt request or tombstone took the same
silent path. `AGENTCTL_AGENT` was consulted only when the caller was known
nowhere, so a stranger in another registry lost the working bridge, caller
construction and record errors read nobody there, caller keys were canonical
spelling, and a named or environment state was attributed to the working
registry unconditionally, the guess `chat help` could decide a reply mode
from.

Prompts could stall and lie about `PATH`. The version probe waited for the
child before reading, so a wrapper filling the pipe was killed at the
timeout, a descendant holding stdout after the child exited hung the read
past it, a background sleep survived a timeout, and the cache mutex was
held across the probe. Relative and empty `PATH` entries were skipped
although a shell reads them in the agent's working directory, any execute
bit counted rather than this user's, and a hard link to this build was not
this file.

`migrate-state` could leave a broken old path. A relative registry and a
state elsewhere left a relative link read from the wrong directory and
reported success. A link to a file or a broken directory in `bridges/` was
already migrated, the real state there already existed, and a dangling link
was said to link to itself. An existing `bridges/` was never proved: a link
to a public directory elsewhere, a public directory and a file each planned
or moved, and the filesystem was the registry's rather than the
destination's. A dry run created `.run.lock`, the runner lease was dropped
before the index update, a target created in the race could be replaced, a
failed rollback still said nothing moved, an index failure exited 0, and
the index turned off was not named. At the edges a deleted working directory
lost an environment registry, a relative or empty `HOME` derived a relative
index, a nearer `.agentctl` link joined the home plugin home, and a nearer
file and the bare `.agentctl` spelling were undocumented.

# Design

One discovery in both editions, and absence alone is empty. A `bridges/` or
index directory that cannot be inspected or listed, an entry the listing
cannot read, a link, a file and a dangling link are unchecked with their
path and, where a lookup refuses, their reason; the index must also be this
user's own private real directory, the shape its writer makes, while each
state in `bridges/` proves its own privacy. Names are enumerated and sorted
first. Every `bridges/` entry is evidence, a `README` included, because no
name policy may hide a state a direct `--bridge-state` can name; index
`.json` names are evidence and other names, a writer's temporaries included,
are noise however many stand. At most 256 of either are read and a
truncation names its directory and total. An index entry is this user's
private regular file through no link and no pipe, the whole file at most
16,384 bytes and unchanged in length while read, one strict JSON contract in
both editions (no duplicate key at any depth, non-standard constant, lone
surrogate, out-of-range number or nesting past serde's limit), this schema,
absolute paths with no NUL and a u64 time; neither the hash
filename nor a fresh time is required, because neither is documented and a
copy would break. Unattributable evidence is every registry's, a proved
claim's is its registries', and the public shape stays each unchecked path
once.

Claims group by physical state. A present path is its device and inode, so
bind-mount, link and hard-link spellings of one state, registry, caller
registry, home or executable are one thing; an absent path is its longest
present ancestor's identity and the rest below it after links resolve
lexically, so dangling spellings of one gone state are one. Two registries
for one state are a named conflict in discovery, health and registration,
never filename or placement order; a state proved absent under every
spelling is gone, and an uninspectable state is unchecked with the
inspection's reason. `registry_for_state` answers only the one registry
every proved entry names, and nothing through damaged index evidence.
Registration requires an inspected bridge and a registry that is no file,
prunes only proved entries whose state path is proved absent, writes one
temporary per attempt, syncs the file and directory, and reads itself back
through discovery under bounded second looks while a concurrent registration
can explain a torn read: its entry proved, its state one candidate, and
nothing unchecked that could make the pool partial, a proved-gone state
excepted. The entry stays written when the pool cannot be proved, and
`chat run` logs why and prints explicit commands. Ordering and `!who` still
read proved candidates alone, so display never fails on damage; rename and
`chat bindings` name it.

A lookup asks who the caller is in the working registry, every candidate's
and every registry unchecked evidence is attributed to, over every record:
the agentcloud session, a relay proof for that registry's exact record or
the nearest pinned ancestor, with an uninspectable, corrupt or public
registry, a session two records answer to and an ambiguous pin named
errors, never nobody there. `AGENTCTL_AGENT` names the
working registry when ancestry names nobody there, however well known the
caller is elsewhere. It refuses on unchecked evidence that could target the
caller, unattributable always and attributed when the caller is known
nowhere or named in one of its registries, naming the evidence, reasons and
`--bridge-state DIR`; a proved-gone state alone cannot serve anyone and
does not block it, and another registry's proved broken bridge cannot
target a caller who is nobody there. The reply ID is asked first, a corrupt
alias, request or tombstone record is that bridge's error with the explicit
remedy, and liveness only narrows several that fit. Liveness is exclusive
contention on a proved private regular `.run.lock` through no link and no
pipe, which sees a runner in another PID namespace; the runner PID is asked
from `/proc/locks` only after that proof, and an absent or damaged lock is
stopped because no runner could have taken its lease through it. A named or
environment state is attributed by placement under `bridges/` or `--bridge
NAME`, the proved index, or not at all when neither stands or they conflict.

Plain `agentctl` needs the program a shell would certainly run: no relative
or empty `PATH` entry before the first absolute regular file this user can
execute, and that file itself by identity or a wrapper at this build's
version. The probe drains stdout while the child runs, bounded at 64 KiB,
in its own process group inside one deadline, answers what the child wrote
when a descendant holds the pipe, and ends the whole group on every way
out. No cache lock is held across it, and a later probe's answer is never
overwritten by an older one.

`migrate-state` canonicalises the registry for the link and proves one plan
in a dry run and a move: an inspected state and valid name, a registry
directory, an absent or own private real `bridges/`, an absent target, the
destination's filesystem and a stopped runner, creating nothing for a plan
and taking an absent runner lock for nobody. Already migrated is an
inspected bridge under the valid name asked for, by an own link or in place;
a dangling link names its recorded target. An applied move re-proves
`bridges/` and the inspected directory's identity, renames with
`RENAME_NOREPLACE`, leaves the absolute canonical link, syncs both
directories, and holds the runner lease through the index update. A failed
link is put back or reported partial where the state stands, a sync or index
failure is exit 1 with the standing place, and the index off is named in the
plan and report.

Registry location stays infallible and lexical, with its edges deliberate.
A deleted working directory keeps an explicit or environment registry and
the bare default; a derived index needs an absolute `XDG_STATE_HOME` or
`HOME`. Home and its plugin home compare by physical identity, so a
bind-mount home stops the walk and a nearer plugin-home link never joins it.
A nearer `.agentctl` that is a file or cannot be inspected does not stop the
walk, a sealed `.agentctl` directory is the registry whose commands name
the refusal, and the bare spelling is the unset default however it was
given, with `./.agentctl` for this directory's own. The guides, chat help,
changelog and version copies name this. Agentctl 0.4.7, the patch from this
base, in every copy.

# Acceptance Criteria

- In both editions absence is empty and sealed, file, dangling and linked
  `bridges/`, a sealed, file, linked or public index, and corrupt,
  wrong-schema, relative, NUL, past-u64, trailing, oversize, public,
  sealed, pipe and linked entries are unchecked, never empty or raised.
- Temporary flood finds the one valid entry; JSON and `bridges/` floods read
  a sorted proved part with the directory named, registration into a flooded
  or corrupt pool errors with its entry written, a regular file is refused,
  sixteen threads register one state, and pruning removes only a proved-gone
  state.
- Duplicate and placement conflicts choose nobody in discovery, health and
  registration; link spellings of one state and registry are one bridge, hard
  links are the bind-mount identity seam, and dangling spellings of one gone
  state are one unchecked path.
- A stopped bridge's reply ID answers beside a running one, liveness narrows
  several that fit, shared and linked runner locks stay ambiguous, corrupt
  aliases beside a good bridge and alone are their own error, a partial pool
  and an unproved caller refuse with the explicit remedy, a gone state and
  another registry's broken bridge do not block a known caller,
  `AGENTCTL_AGENT` names the working registry beside a stranger elsewhere,
  and named states are attributed by evidence or not at all.
- Relative and empty `PATH` entries and a mode only others can execute
  disqualify plain spelling; real wrappers prove a descendant holding
  stdout, output past the pipe and bound, and a timeout ending its whole
  group, each inside its deadline.
- `migrate-state` with a relative registry leaves a working absolute link,
  a dry run creates no lock or `bridges/`, already migrated by link and in
  place, a file, broken directory and dangling link refused naming the
  target, linked, public and file `bridges/` refused in plan and move,
  no-replace itself, an index failure partial at exit 1 with the old link
  working, the index off named, and another filesystem's copy remedy where
  one stands.
- A deleted working directory, relative and empty homes, a plugin-home link,
  a nearer file and the bare and `./.agentctl` spellings read as designed in
  both editions. The existing reply, migrate, ordering, NUL and rename
  fixtures stand with private index and registry fixtures.

# Notes

[spacecraft-preview] Resolution: bridge discovery proves its pool in both
editions, a lookup refuses a partial answer and asks the reply ID before
liveness, the `PATH` probe is bounded in time, output and process group, and
`migrate-state` proves its plan and leaves a working link; agentctl 0.4.7 in
every copy.

Residuals, named rather than hidden. Unchecked stays the public path shape,
so rename and `chat bindings` name a path without the reason a lookup
refusal carries, and a truncation names its directory rather than every
crowded name. A valid bridge past either sorted 256 cap is not found, every
`bridges/` entry including a `README` can make a pool partial, and one
broken bridge that could target the caller disables short commands until it
is repaired or an explicit state is passed; display facts still read the
proved part. `bridges/` itself need only be a real directory for discovery,
because each state proves its own privacy, although a move requires it
private. An index entry's unknown fields stand for a newer build, its hash
name and time are not proofs, and a state or registry replaced between
discovery and use is the command's own read to refuse. Registration's
bounded second looks can inspect a large damaged pool several times at
`chat run` start.

`AGENTCTL_AGENT` is still not proved registered: it is the stated remedy
where ancestry names nobody, and a stale name refuses for no bridge
targeting it rather than rerouting. Ancestry that cannot be read at all is
nobody, as the sender proof reads it, and an uninspectable, public or
corrupt registry asked for a caller now refuses a lookup whose bridges may
stand elsewhere. A
damaged runner lock reads stopped, a runner that stops between liveness and
use is the command's own answer, and the runner PID can still vanish between
exclusive proof and `/proc/locks`. The version probe cannot know a `noexec`
mount or a shell hash, concurrent cold probes can duplicate one bounded
probe rather than wait on a lock, and a descendant that leaves the probe's
process group is outside it. `RENAME_NOREPLACE` needs a filesystem that
takes it, a dry run cannot hold an absent runner lock, and a move's index
entry can stand written but unproved when the pool is damaged. The registry
walk is infallible: a nearer file or uninspectable `.agentctl` is passed, an
explicit relative index is still read in each working directory, and only an
absolute base derives one.

