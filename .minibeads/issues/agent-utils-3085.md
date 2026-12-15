---
title: 'chat-bridge-deregister: silently archive a stale stopped duplicate without posting'
status: open
priority: 2
issue_type: feature
labels:
- agentctl
- chat
- watch
created_at: 2026-12-15T03:28:36-08:00
updated_at: 2026-12-15T03:28:36-08:00
---

# Description

[spacecraft-preview] A stopped duplicate bridge can stay in discovery with
two old held requests. The watcher from #3059 chat-bridge-down-alert
reports the requests from retained state. A bridge-down acknowledgement
silences due speech, but the row stays down and a kind or reason change
can speak again. Plain chat alarm ack can say that no messages are held,
because it reads only a saved in-bridge warning episode. A stopped
bridge may have no such episode.

The per-bridge watcher opt-out is a silent interim escape. It ends the
watcher episode, but the bridge stays in lookup, health, and team
verification. It also stops no unit and removes no claim.

Chat retire from #2809 chat-bridge-rename-strands-requests is not the
lifecycle tool. It decides one request. With outbound chat on, it stores
a "Not delivered" or "May have been delivered" reply for the next start.
A missing target still alerts after each request retires. The same
provider message in two bridges also has the same request key and queue
ID, so stale-state retire can set a successor prompt aside or refuse it
as typed.

No command deregisters a present bridge. Discovery claims stand in
REGISTRY/bridges and the per-user index. Index pruning removes only a
state path that is proved absent. A hand move proves no runner lease,
queue copy, successor key, claim, unit, or audit record.

# Design

Add agentctl chat deregister for one readable, stopped, discovered
bridge. A dry run is the default. Apply needs the expected bridge ID and
a reason. An optional successor state proves same-key records. Open work
that no successor record covers needs --write-off-open-work. The archive
default is REGISTRY/archive/bridges/BRIDGE_ID, with an explicit private
archive directory for another filesystem.

The plan proves the canonical state and inode, registry and index
claims, runner lease, target record state, request and reply counts,
open request keys and queue evidence, bindings, journals, gaps,
successor keys, destination, conventional restore unit, alert opt-out
words, and unproved references. It carries no message text, channel or
sender ID, token, raw error, or reply body.

Open work is unsettled pending, submitting, or uncertain work; an unsent
or held reply; delivered work that awaits a first reply; a pending
routing journal or unresolved gap; and typed, in-flight, possibly
submitted, unreadable, or unreadable-by-this-command queue evidence.
A successor same-key record covers that request only. Active bindings
and pending reactions are counted. Request records, replies, bindings,
and journals stay byte-for-byte in the archive. The deregistration
journal is the disposition record.

Queue evidence reuses the retire helper, not retire_request. If a named
successor or another discovered running bridge holds the same key, the
shared queue ID stays untouched. Discovery damage that could hide such
an owner refuses queue writes. Else each readable live queue-backed
queue gets a tombstone. Exact queue verdicts stand in the journal.

Apply inspects without recovery writes, holds the runner lease, and
re-proves the plan. It writes and syncs deregistration.json, writes the
allowed queue tombstones, renames the state with no replace on one
filesystem, removes only the exact recorded registry link and index
entries, and marks the journal complete. It leaves no link at the old
path. A crash after the journal resumes by bridge ID and destination.
A partial apply exits 75 and says where the state stands.

A valid journal fences discovery and mutations in new builds. An
unreadable journal is unchecked evidence, never silence by damage.
The fenced mutations are run, tick, reply, publish, open-thread, unbind,
rebind, repoint, grants, held send or drop, alarm writes, retire, settle,
close, jam, migrate-state, and init.
Read-only archive inspection still works. Status and health name the
deregistration without a new verdict word in the first version. The
command contacts no provider, helper, terminal backend, or service
manager. It refuses when restore settings list the conventional bridge
unit. It edits no unit, restore, or alert settings, and it names the
arbitrary-unit and index-off limits.

Plain alarm status and ack must say that no in-bridge warning episode
is saved. They must not say that no requests are held. Help and guides
must separate acknowledgement for speech, opt-out for the watcher check,
and deregister for lifecycle. A watcher notice may name the dry run. It
must not print an apply command with a write-off flag.

# Acceptance Criteria

- A dry run for a real registry state, a registry link, an index-only
  state, and both claims writes nothing and spawns no helper.
- A stopped duplicate with two old pending requests archives silently
  with the write-off flag. No owner reply is stored or posted. The next
  watcher pass has no row or episode for it in clean discovery.
- Missing and standing targets both work. A running bridge, wrong ID,
  conflict, unreadable requests, damaged discovery, a present
  destination, a listed restore unit, and open work with no flag refuse.
- A successor same-key prompt and an unnamed running same-key prompt
  stay untouched in the queue.
- Queue absent, pending, cancelled, processed, in-flight, failed,
  archived, unreadable, headless, cloud, and race cases keep exact
  journal verdicts.
- Crash tests after the journal, queue writes, rename, link removal, and
  index removal resume with the same command.
- Discovery, team verification, run, tick, reply, publish, and each
  listed mutation obey the fence. Archive reads still work.
- A recording fake helper and subscription prove no provider contact.
- Plain alarm wording, bridge-down acknowledgement, opt-out, help,
  guides, changelog, and the harness matrix stay true. The matrix
  changes only if a per-harness cell changes.
- Limits stay in help: readable state only, no undo, no arbitrary-unit
  proof, no out-of-scope index claim, and no old-build journal fence.

# Notes

Related work: #3059 chat-bridge-down-alert,
#3049 chat-lookup-state-failures,
#2809 chat-bridge-rename-strands-requests,
#830 chat-bridge-warning-backoff, and
#707 chat-prompt-anatomy.
