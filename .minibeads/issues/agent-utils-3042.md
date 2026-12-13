---
title: 'status-request-state-failures: a status scan names what it cannot prove and keeps the state it did'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T20:53:39+00:00
updated_at: 2026-12-13T20:53:39+00:00
closed_at: 2026-12-13T20:53:39+00:00
---

# Description

[spacecraft-preview] `status_requests.rs` serves `agentctl requests`,
coordinator sends and the watcher from #862 watch-status-requests. It
is Rust-only; the Python edition names the `status_requests` duty and
reads no status file. The substance is that module, its watcher and
CLI callers, the integration test, the requests help, guide, changelog
and version copies. No new flag, configuration key, marker rule or
harness support, and no matrix cell moves. The audit probed every
case below on the base, and a static red probe named each shape again
before the fix. The held reset, restore, redaction and #3041
headless-turnover-state-failures lanes are excluded; the CLI overlap
with them is textual, so this lands after them or is rebased carefully.

Ordinary order was wrong with no damage at all. `scan` promised agents
first by their oldest request, with each agent oldest first, and then
sorted every request by truncated `age_minutes`. Requests 100, 50 and
10 minutes old interleaved two agents, and stamps 40 seconds apart
inside one displayed minute reversed, because a name tie-break stood
where the exact stamp had been thrown away. A future write time and a
request half a minute old were likewise both age zero.

Damaged evidence read as no request. One good file beside a mode-000
file, a directory and a corrupt record reported only the good request
and no error. A mode-000 `registry/agents` reported `0 waiting`. A
mode-000 status parent, a dangling status link, an array record, a
public record and a name in both registry layouts also vanished, and a
dangling configuration link read as unconfigured, which in the watcher
is the one answer that clears every page record and digest and
withdraws every pending page. Records were followed, unbounded
`fs::read_to_string` reads with no object check, and a status file's
metadata and bytes came from two path reads, so a replacement could
age one file's requests from another file's clock.

That was destructive in the watcher, not merely quiet. `due_pages`
dropped records absent from the false open list, and its caller
withdrew pending pages and dropped digest records on the same
absence. One unreadable file could therefore erase proved paging
state, then page the request again as new when it returned, with the
one-live-copy proof gone beside it. A known closure and an unknown
agent were the same absence.

Pipes hung callers. A configuration pipe, a status pipe and a pipe
standing where the skipped coordinator's record should be each needed
an outer two-second timeout in the audit. The skipped case matters
because records were read before `skip` was applied, so a scan hung on
a record it should never read; and a coordinator send scans before
delivery, so a status or configuration pipe could hang the send
itself rather than only its list.

The directory watch could wait forever or watch a replaced directory.
Its mask missed deletion and move-away, and the directory itself
going or moving. Replacing the directory left inotify on the old
inode while the caller replaced the watch only when the path text
changed, so the new directory was never watched. Continuous writes
every 50 ms made a 300 ms wait take 2.157 seconds, and a stop after
400 ms was ignored, because the settle loop had no deadline, no cap
and no stop check.

# Design

`scan` returns `Result<Scan, String>`, where `Scan { open, problems }`
and each `ScanProblem` names one agent and its error, in name order
and once. Registry enumeration is the outer error, because the agent
set is unknown; enumeration includes the record-entry inspection
`registry::names` already makes, so a sealed agents directory, or an
agent directory whose record entry cannot even be inspected, can still
error whole rather than per agent. Skipped names are removed after
enumeration and before directory resolution or record reads. A layout
conflict, a bad record or a bad status file makes only that agent
unknown, beside every agent that was read.

Records use `agent_queue::fsio::read_private_json` and must be
objects. That is the canonical no-follow, nonblocking, regular,
owned, private policy, so a public, linked, pipe, corrupt or array
record is unknown rather than placed or empty. No fuller validation
belongs in this reader: lifecycle and place are all it judges, a
missing lifecycle is still not stopped, and a pane or an existing
working directory still places an agent. Stopped and unplaced agents
stay known-empty, and their status files are not read.

Configuration and status files share one snapshot reader. It opens
with `O_CLOEXEC|O_NONBLOCK`, follows links, requires a regular file
through the descriptor, reads exactly the opened length and errors on
shrinkage; appends after the snapshot wait for the next scan, and the
status write time comes from the same descriptor. `NotFound` is
missing only when `symlink_metadata` also says missing, so a dangling
link errors and a missing status directory stays empty. A write time
the descriptor cannot give errors too. There is no cap, owner, mode
or no-link policy: these are user documents with no bounded writer,
and a linked status file probed valid in the audit. Configuration
bytes must still be UTF-8 before the same JSON and shape validation,
and a status file is still read lossily, so no parser semantic moves.

The exact stamp and section index stay internal, in no serialized
request. Requests are grouped by agent, groups sort by oldest stamp
then name, and one agent's requests sort by stamp then section index.
`age_minutes` stays display data, future stamps included, and the
heading future-slack rule is unchanged. `requests_in` returns the
same proved result for one file, and `scan_waiting_line` is the one
place a partial line is spelled: `incomplete:`, the known waiting
list, and each unknown agent by name.

`due_pages` takes the unknown-agent set and retains their records, by
the record's own agent. The watcher likewise retains unknown agents'
pending pages, by the page's agent, and digest records, by the agent
a request key names, while known agents still page and close
normally. Its report adds `errors` only when problems exist, and its
waiting line is the incomplete one. A configuration or enumeration
error returns before the report moves any status state; the directory
watch is still refreshed before a scan that then fails to list, so a
change during a scan is queued rather than missed, and owed digest
machinery is not frozen, as the residuals say.

`requests` prints known requests and failed-queue rows, names
problems in its first line and one `error:` line each, and exits 1 for
a partial scan, no configuration, a configuration error or a listing
error. JSON carries `errors` for a partial scan and `error` beside
`failed_queue` for a whole failure, the unconfigured answer included;
a complete scan carries neither. A coordinator send still delivers:
partial evidence becomes `{"requests": [...], "errors": [...]}` and
an incomplete line, a whole failure keeps the existing unreadable
error and line, and neither is plain `0 waiting`. The failed-queue
reader itself is unchanged, so a listing error has no failed rows to
keep and a layout-conflicted agent is named by the scan rather than
by its queue.

`DirectoryWatch` stores device and inode, checked on both sides of
adding the watch so a directory replaced while it was being added
claims no watch, and exposes `is_current()`. One refresh helper,
which the watcher calls, recreates it when the path or identity
changes and leaves none when the directory cannot be watched, for the
next refresh to retry. The mask adds delete, move-away, delete-self
and move-self. Settling keeps the 200 ms quiet rule in 100 ms slices,
but stops at the caller deadline, on stop, or one second after the
first event, whichever comes first; a stop answers `false` as it
always has, and a deadline or cap answers the change that came.

The guide, the `requests` help and the changelog name these terms.
Agentctl 0.3.27, the patch from this base, in every copy.

# Acceptance Criteria

- Exact grouped order for 100, 50 and 10 minutes, subminute stamps
  inside one displayed minute, agent and section ties, and a future
  write time behind a request half a minute old.
- Good and validly linked requests survive mode-000 status and record,
  directory, dangling, corrupt-record, public-record, array-record
  and both-layout neighbours. Each bad agent is named once, with a
  nonempty error, and the line is incomplete rather than clean.
- Configuration, status and skipped-record pipes return promptly on
  timed threads, the skipped, stopped and unplaced files unread.
  Missing configuration and status stay empty; dangling links error;
  valid configuration and status links still read; a sealed status
  parent is unknown; a snapshot reads the opened length, ignores an
  append and errors on shrinkage.
- Enumeration failure errors whole. Watcher tests prove a whole
  failure moves no status state in the report, unknown records,
  pending pages and digests survive a partial scan, a known page is
  owed and really goes on the flush, a known closure loses all three,
  and a complete scan carries no `errors`.
- CLI tests prove partial `requests` exits 1 in text and JSON without
  losing known or failed rows, a whole failure keeps the failed rows
  beside its error, and a coordinator send delivers in both cases,
  with an incomplete line for the partial one.
- Watch tests prove delete, move-away, the directory moving and the
  directory going all wake, a replaced directory is rewatched through
  the watcher's own refresh helper, continuous writes return by the
  settle cap, and stop or the caller deadline wins.

# Notes

[spacecraft-preview] Resolution: a scan proves its agents one by one
and names the rest, records and user documents are read under the
policies above, order is exact, unknown paging state stands, the CLI
says incomplete and still delivers, and the directory watch follows
identity with a bounded settle; agentctl 0.3.27 in every copy.

Residuals, named rather than hidden. Huge regular documents remain
uncapped, configuration and status file alike, so a scan or a
coordinator send can still spend its time and memory on one; a cap
wants a writer bound these documents do not have. Same-length
in-place rewrites can tear, and a file replaced after the snapshot is
simply the next scan's file. A `chmod` alone waits for the next pass,
because attribute events would wake the watcher for every touch.
Watcher-state corruption and status parser semantics are separate
slices: a damaged page record, pending page or digest key is judged
as it stands, and marker, answered-word, window and heading-time
rules did not move.

An owed pending page is not frozen by damage. The report drops and
withdraws nothing for an unknown agent, and nothing at all on a whole
failure, but the pass digest that follows can still flush or retry a
page that was proved due earlier, beside the episode notices in its
batch; holding it would want flush gating through batches, failed
batches and urgent lines, and a request answered while its file was
unreadable can therefore be told once. The unregistered-agent sweep
likewise still withdraws a page on a successful listing, which an
unknown but registered agent is on. A directory gone when the watch
refreshes leaves no watch until the next scan, and one replaced and
restored entirely between the identity looks around adding a watch is
the narrow race those looks cannot see. Enumeration can error whole
for a record entry it cannot inspect, a record removed between
enumeration and its read is unknown for that scan, and error text
names paths as the filesystem spells them. The public Rust reader
changed shape with the proof it now carries: `scan` and `requests_in`
answer results, `due_pages` takes the unknown set, and a complete
CLI list is otherwise the document it always was.
