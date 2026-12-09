# Agent-history record: paged history for a tailing liaison

Date: 2026-12-08. Status: design and test plan only. No implementation is
proposed for this task, and no interface below exists yet.

This note answers three owner questions. First, what record do vibe-talk and
agentctl make today, and what do the first-party harness transcripts hold?
Second, should agentctl offer an optional history in absolute pages `1..n`, so a
tailing agent can read the newest pages it has not read and learn how many
remain? Third, how should a liaison keep up without a late owner message?

It may be cited by the Slice 0 design note for #2954 workstream-registry. That
work needs named record surfaces. It does not need this history to exist first.

## Short answer

We do make much of a history already, but not one durable history. The bridge
keeps admitted owner messages and captured replies for a short time. An optional
trace posts assistant prose outside reply fences to chat. Queues keep full
prompts, often for a long time. Vibe-talk keeps a chat-message copy. The harness
transcript is the only near-complete source, but agentctl reads only small parts
of it and keeps almost no text.

So "our own record minus tool use" is true for the live path and false as an
archive. Parts are short-lived, lossy, split by source, or held only in memory.
A tailer cannot ask for page 41, prove that page 40 came before it, or learn
whether text was skipped.

The recommended design is an optional, agentctl-owned, append-only record made
from named events. Seal events into fixed-target pages. Never rewrite a sealed
page. Give each tailer a cursor by absolute page number. Read the next unread
pages by default. Make a newest-pages read an explicit skip, with the skipped
range named. Keep thinking and tool arguments and output out by default. Add
only bounded tool summaries.

For keep-up, test all three owner options before choosing by taste. The likely
first build is (b), a timer that fetches a batch, because it uses a normal
harness and cuts turn count. Keep (a), one page as ordinary input, as the
low-delay control. Treat (c), a small direct-API harness, as a later choice if
measured cost or delay fails the bars. Tonight's journal shows that a simple
offset record can work well. It does not prove that a journal is complete.

One wording point matters. "Newest `k` unread pages" can lose the middle. If 20
pages are unread and `k` is 5, the newest five are pages 16 to 20. Pages 1 to
15 are not read, yet a cursor moved to 20 makes them look read. The safe default
is the next `k` unread pages. A newest-`k` snapshot is still useful after a long
absence, but only if it records the gap.

## 1. Rundown: the record we have today

Paths below are in this repository. Line numbers were read on 2026-12-08.

### 1.1 Vibe-talk chat copy and trace classes

The chat-message copy is now always on, though a troubled file side can make it
memory-only. Its message row is in `vibe-talk/src/cache/schema.rs:69`, with row
and model types in `vibe-talk/src/cache/rows.rs:107` and
`vibe-talk/src/model.rs:121`. It holds the current body, author id and name, bot
flag, channel, thread, reply pointer, creation and edit times, observed time,
hash, partial-copy flag, reaction counts, mention names, an operation key, and
trace sent references.

It covers only listed channels and material seen by eligible reads, the live
feed, or server posts. It has no tool use, thinking, earlier edits, full
attachment data, or reason for a reaction. A deletion leaves a tombstone with
the message and time. Search text has its own cap. The current body is whole.

Retention is set in `vibe-talk/src/config.rs:283` and
`vibe-talk/src/config.rs:332`. The plain defaults are 90 days and 256 MB. Full
backfill is the default mode, and under it an unset age limit means no age limit,
so size is the main bound. Size eviction removes oldest rows. Rows neither seen
nor checked again for seven days are deleted. Tombstones last seven days. Code
therefore does not prove what one deployment retained.

Trace-thread classes are separate. `vibe-talk/src/transcripts.rs:86` classes a
thread by metadata or exact title. The durable table in
`vibe-talk/src/store/sqlite.rs:590` keeps channel, thread, agent, team, day,
source, and decision time. No age or count prune was found. It holds no text.

This copy answers "what was posted in chat?" It cannot answer "what did the
coordinator read, decide, and do between posts?"

### 1.2 Bridge requests and replies

The chat bridge admits only configured channels and senders. A request is
`requests/<key>.json`. Its types are in `rs/agentctl/src/chat_runtime.rs:3061`.
It holds channel, message, thread, sender id, admitted text, creation time,
thread-reply flag, an optional opaque provider payload, reply nonce, phases,
counts, acknowledgement and delivery errors, admission and delivery times, target
agent, message number, reply mode, delivery stamp, turn timing, and settlement.

The stamp names agent, profile, harness, model, effort, adapter, role, and
protocol. Turn timing has prompt time and first tool time only. There is no
attachment record, reaction record, edit history, tool call, thinking, or general
decision record. Settlement is the main decision. It has kind, actor, time, and
reason.

A reply is `replies/<key>-<ordinal:06>.json`. See `ReplyRecord` in
`rs/agentctl/src/chat_runtime.rs:4132` and `reply_path` in
`rs/agentctl/src/chat_runtime.rs:16693`. It holds body, request key, internal
ordinal, operation ids, phase, provider message id, capture and send times,
attempts, failures, and a late-block flag.

A reply does not name its source, printed block id, author agent, session, model,
tool use, or thinking. Long text becomes several part records. A screen-table or
capture-miss warning may sit inside the body. Capture time is normally storage
time. A late transcript block keeps its written time.

Direct publishes are weaker. `publishes.json` holds request id, channel, thread,
body, provider id, and time. A new publish prunes work older than 30 minutes and
keeps at most 512 items. `pending-sent.json` holds at most 64 sent references
until the trace claims them. Event-sink queues hold posted text and reactions
only for delivery, by default at most 1,000 records and 15 minutes old. See
`rs/agentctl/src/chat_event_sink.rs:323`.

Request life is short. Defaults close answered work 24 hours after its last reply
and unanswered work 48 hours after admission. Capacity pressure can close work
sooner. Pending, uncertain, or unsent work stays open. See
`rs/agentctl/src/chat_runtime/reply_windows.rs:1`. Caps are 2,048 requests and
128 MB of request records. Retirement deletes request and reply bodies. It keeps
a 4,096-item audit ring and a 4,096-item route ring. Receipts keep ordinal,
operation id, and provider id. The audit also keeps small facts and a first line,
but no reply text or send time.

A bridge tail is therefore a good live feed and a poor history. By the time a
liaison asks about last week, the body may be gone by design.

### 1.3 Reply capture, transcript fallback, and duplicate removal

`BridgeState::capture_scanned_replies_locked` accepts complete reply-marker
blocks from screen, transcript, or both. `BridgeState::submit_reply` stores direct
`chat reply` text. Forced command-only mode captures neither screen nor transcript
blocks. See `rs/agentctl/src/chat_runtime.rs:15796`.

The transcript reader prefers exact assistant text when it pairs with a screen
block. It can also store transcript-only blocks. If a transcript is followed, an
unpaired screen block waits 60 seconds. Plain screen text is then stored as
rendered. A table gets a warning. See `TranscriptReplies` in
`rs/agentctl/src/chat_runtime.rs:6182`.

`CoordinatorTranscript::poll` in `rs/agentctl/src/chat_transcript.rs:719` keeps at
most 512 blocks and 4 MB in memory. It first reads the last 32 MB of a transcript.
It makes no durable transcript copy. Prompt, tool, and turn-end times support
timing. Tool names and arguments do not enter bridge records.

`StoredBodyIndex` in `rs/agentctl/src/chat_runtime.rs:21714` removes duplicates
within one request. It knows exact, rendered, label, and table forms. It also sees
parts, joins, paragraph windows, subsets, and warning prefixes. The printed block
ordinal does not identify a reply. So an honest identical repeat to one request is
lost. Reordered paragraphs or a short partial piece may be stored again.

Direct replies and publishes also refuse near duplicates in one thread over
30 minutes, unless allowed. A send breaker holds the third identical thread send
inside ten minutes.

These rules are right for posting once. They are not right for history, where a
repeat can be a fact. A history writer must use source event ids, not body shape,
when an id exists. Where no id exists, it must say so.

### 1.4 Optional trace: prose outside reply fences

`agentctl chat run --trace-thread` starts the driver in
`rs/agentctl/src/chat_service.rs:1126`. `Collector::feed` in
`rs/agentctl/src/chat_trace.rs:599` removes complete reply blocks from assistant
transcript text. It posts the rest to one thread per Eastern day. This is the
optional record for text outside reply fences.

A prompt adds only a trigger label, such as owner message, agent name, watcher,
timer, or reply id. Tool calls make no trace text. Thinking never becomes
assistant text in the shared event model in `rs/agent-harness/src/event.rs:12`.
Unclosed reply blocks are dropped.

Text is trimmed, joined, escaped for chat, and held, by default for 45 seconds or
until turn end. A flush over 14,000 bytes loses its tail and says how many bytes
were omitted. Posts split at 3,500 bytes and go at eight per minute. At most 64
held posts remain. Older posts drop with an omission note.

Entry data has agent, team, session, day, sequence, trigger, and at most eight
sent references. A sent reference has thread, message, time text, and character
count. It does not name the bridge request. Session and team are read once at
driver start.

Only text newer than the saved high-water mark and no older than process start is
posted. Downtime text is skipped. `trace/trace-thread.json` keeps current day,
thread, high-water mark, and sequence. `trace/metrics.jsonl` appends counts,
bytes, drops, and first-post latency, with no time or agent field and no prune
found. Text life then depends on the chat provider and the chat copy.

The trace is the closest current thing to the proposed record. It is also clear
why a chat thread is the wrong store. It caps, escapes, paces, drops, and skips
downtime. A liaison needs exact pages and gaps, not a readable thread.

### 1.5 Read, tail, status, queues, and inbox

Interactive `agentctl read` uses recent terminal rows, by default 500 lines. See
`ManagedAgents::read` and `snapshot` in `rs/agentctl/src/subagents.rs:16678`. It
overwrites one `output.json` with text, capture time, and pane id. Rendered tool
or thinking display may show, but it is collapsed, wrapped, incomplete, and not
structured.

`agentctl tail` reads only the headless event log. See
`rs/agentctl/src/headless/tail.rs:994` and the event type in
`rs/agentctl/src/headless/events.rs:56`. An event has sequence, time, agent,
generation, session, turn, causing queue id, type, and data. Assistant text is
whole. Input keeps a 600-byte excerpt, while the queue may keep full text. A tool
keeps a masked summary, id, status, duration, output counts, and at most eight
masked preview lines. File-read previews are cleared.

Headless approvals are the richest decision record. They hold tool, summary,
detail, completeness, reason, decision, actor, and wait. Detail can be cut or
masked. Thinking is absent. Pruning removes segments older than 90 days or above
2 GB at writer start or rotation, and keeps the current segment.

Status is not history. Agent status is metadata, queue ids and ages, goal, and a
live probe in `rs/agentctl/src/subagents.rs:13849`. Chat status is bridge health,
counts, phases and times, reply counts, alarms, and capacity, with no bodies, in
`rs/agentctl/src/chat_runtime.rs:10279`.

Prompt queues use `inbox/`, `inbox.v2/`, `inflight/`, `processed/`, `failed/`,
`cancelled/`, and cancel tombstones. See `rs/agent-queue/src/queue.rs:72` and
`rs/agent-queue/src/schema.rs:56`. An item holds full shown prompt text, optional
raw text and typed form, id, queue time, attempts, delivery times and errors,
expiry, supersede data, cancellation data, and sender extras.

A terminal prompt usually carries its sender in a text header. A headless item
also has structured sender, priority, and delivery fields. A bridge prompt includes
the owner message, header, reply command, and context command. The queue can thus
outlive the deleted bridge request. Direct terminal typing, tool calls, and
thinking do not enter the queue.

No age or count prune was found for processed, cancelled, failed, or
failed-archive queue work. It looks indefinite until the registry or agent archive
is removed. That is observed code behaviour, not a retention promise.

The coordinator inbox is separate. `Notice` in `rs/agentctl/src/inbox.rs:131`
holds id, times, kind, priority, agent, text, an optional transcript byte cursor,
key, and replacement count. One live state notice per worker replaces earlier
state. Working withdraws it. Message notices are not merged. Priority-three
notices expire after 24 hours by default. Delivered batches prune to 200. Claimed
and released batches have no prune found.

Queues give the best current prompt record. They do not give order against
replies and tools unless ids and times are joined with care.


### 1.6 First-party transcripts

Claude Code writes one JSONL transcript per conversation under its config
`projects` directory. Sub-agent sidecars sit beside it. Records hold prompts,
queued commands, queue operations, attachments, titles, modes, snapshots, API
requests, turn duration, model and usage fields, stop reasons, UUIDs, and parent
links. Assistant records hold text, thinking, and tool calls with inputs. User
records can hold tool results, a richer tool result, meta inputs, hook output, and
compaction summaries.

A separate history file holds submitted prompt text, pasted text, time, directory,
and sometimes session id. Code says Claude deletes transcripts after a cleanup
window, but does not give its length. The history file is never cleaned up. See
`rs/agent-harness/src/claude.rs:1`, `rs/agent-harness/src/history.rs:1`, and
`py/wrkviz/claude.py:494`.

Codex writes dated rollout JSONL files. They hold session data, directory, parent
thread, turn context, turn start and end, prompts, instruction messages, assistant
and inter-agent messages, goals, and sub-agent activity. They also hold reasoning
summaries or encrypted reasoning, tool calls and outputs, streamed deltas, token
counts and rate limits, patch bodies, file contents, command exit data,
instruction context, thread settings, and goal updates.

A child rollout can start with copied parent history. Compaction has a small
`context_compacted` event and a `compacted` replacement-history record. See
`rs/agent-harness/src/codex.rs:1` and the measured inventory in
`py/wrkviz/losslessness.py:164`.

Muse writes a dated, event-sourced `session.jsonl` journal. Lines are records or
transaction frames. Frames wrap records as JSON text. The journal holds accepted
user intent, provider requests, responses, reasoning, assistant text, tool calls
and results, tool effects, runtime notices given mid-turn, turn ends, and
sub-agent links. Most other records are hook runs, context checks, resource
samples, or task bookkeeping. Sub-agents have separate journals under
`subagent/`. See `rs/agent-harness/src/muse.rs:1` and `py/wrkviz/muse.py:1`.

The raw file is complete in a way no agentctl record is. It is also private,
large, harness-specific, and full of text a liaison should not need. Tailing it
raw would pay for thinking, tool output, patches, and bookkeeping.

### 1.7 What agentctl indexes from transcripts

Agentctl has no durable full-text transcript index. It keeps bounded activity,
reply, notice, and session-identity state.

The shared library decodes only prompts, exact assistant text, tool-call id and
name, and turn ends. It drops reasoning, tool arguments, tool output, usage,
patches, and bookkeeping. Claude queued prompts stay marked queued, and sidechains
are skipped. Codex prompts are always marked typed. Muse prompts are marked queued
only while its decoder has seen a running turn.

The shared Claude decoder does not filter meta or compaction-summary user records.
Such text can become a prompt event. See `rs/agent-harness/src/event.rs:12` and
`common/docs/agent-harness/README.md:36`. A history writer must fix or label that
case. It must not present a compaction summary as an owner message.

Agentctl has a second adapter for watcher activity. It stores path, last event,
last model output, last progress, open model request, prompt time, related
sub-agent change time, open-tool count, oldest foreground tool, turn error, and
read error. A tool keeps name, start time, limit, and at most 200 command
characters. It does not keep transcript text.

Claude API requests and tool results count as progress. Attachments and compaction
summaries do not. Codex streamed reasoning, messages, token counts, item
completion, and command deltas count as progress. Its compaction records are only
bookkeeping. Muse provider requests, responses, reasoning, messages, tool calls,
and tool effects count in the activity model. Runtime notices do not. See
`rs/agentctl/src/harness/transcript.rs:159`, `rs/agentctl/src/harness/claude.rs:497`,
`rs/agentctl/src/harness/codex.rs:805`, and `rs/agentctl/src/harness/muse.rs:323`.

Chat is the main text user. It follows shared events and keeps complete marked
reply blocks in memory. It keeps at most 512 blocks and 4 MiB of block body. It
also keeps 4,096 prompt times, 4,096 tool times, and 4,096 turn-end times. The
older inbox watcher reads only Claude transcripts. It stores a path and byte
offset, then puts the last assistant prose since that offset into an idle notice.
See `rs/agentctl/src/chat_transcript.rs:49` and
`rs/agentctl/src/inbox/watch.rs:718`.

The watcher runs every 60 seconds by default. It joins screen, process, queue, and
transcript evidence. Default limits are five minutes idle, 30 minutes stalled,
60 minutes for an untimed tool, and 120 minutes for a turn with queued input.
Child-done and blocked notices can fire at once. Other notices batch with a
300-second shortest interval.

Transcript evidence can name an open request, a silent stream, a blocked tool, an
untimed tool, or a turn that ended on an API error. Claude and Muse record that
error in the transcript. Codex does not. See `rs/agentctl/src/cli.rs:1567` and
`common/docs/agentctl/harness-support-matrix.md:949`.

A declared progress metric is separate. It is a file, matching lines in a file, or
a command. The watcher reports it when the value does not change for the declared
hours while the agent works. The inbox also has a priority-three `progress` state
notice. Newer state replaces it, and its transcript range can widen. The inbox
watcher does not make that kind by itself. It posts blocked, idle, still-idle,
exited, and working. See `rs/agentctl/src/progress_metric.rs:1` and
`rs/agentctl/src/inbox.rs:18`.

### 1.8 Session identity, compaction, restart, and size

Agentctl assigns Claude its session id before launch. Codex and Muse ids are found
after launch from files the pinned process holds open. Capture binds only one id.
Several ids give a warning and no guess. The watcher activity reader needs a
recorded Claude id.

For Codex, it prefers an open rollout for that id, then the newest main rollout,
then a dated store search. For Muse, it prefers the held session lock, then a dated
store search. Both dated searches stop after 60 day directories. The shared chat
reader is stricter for Codex and Muse because it uses the nearest process holding
the file. It can find Claude from the live process record, with process start time
checked. See `rs/agentctl/src/subagents/revive.rs:398`,
`rs/agent-harness/src/claude.rs:36`, and
`common/docs/agentctl/harness-support-matrix.md:700`.

Chat discovery first tries processes in the recorded pane. For Claude only, it can
then read the tails of eight recent transcripts in the same directory and choose
one that names an expected reply id. That content match is read but never bound.
Revive discovery by directory is stricter. It reads structured directory data from
file heads, accepts exactly one match, and refuses several matches. Report-only
candidates include id, directory, last activity, and a first prompt cut to 120
characters. See `rs/agentctl/src/chat_transcript.rs:1015` and
`rs/agentctl/src/subagents/revive.rs:685`.

Claude compaction summary records do not count as watcher progress. A resumed
Claude session can re-append old records with changed slug, parent, agent, prompt,
or sidechain fields. Agentctl activity has no UUID duplicate removal. Chat removes
only exact repeated reply blocks. Codex compaction does not end the watcher turn by
itself. Its replacement history is ignored.

A changed Codex session in the same pinned process can be rebound, but the watcher
calls that follow path only for opt-in auto-recovery agents. Muse can rotate to a
different journal after session compaction. Held-lock location and chat relocation
can follow the new file, but normal record capture does not replace an old recorded
id. See `py/wrkviz/claude.py:494`, `rs/agentctl/src/subagents/session_follow.rs:1`,
and `rs/agentctl/src/headless/muse.rs:1139`.

Restart replays the recorded conversation when one is known. Claude uses
`--resume`. Codex and Muse use their `resume` forms. A selector without an id is
refused. Muse cannot resume an id agentctl chose in advance, so a fresh start mints
a new session. An observed recorded Muse session can resume. Chat looks for a
changed transcript every 30 seconds. Its follower starts again after replacement or
truncation. Watcher episode memory is saved after each pass, so a watcher restart
should not repeat the same episode. See
`common/docs/agentctl/harness-support-matrix.md:741`,
`rs/agentctl/src/chat_transcript.rs:14`, and `rs/agent-harness/src/follow.rs:14`.

Code says Muse transcripts can pass 100 MB in a day. The watcher therefore reads at
most the last 4 MiB of a changed transcript. Unchanged length and change time reuse
the in-memory activity. A tool call that started before that tail is invisible.
Delivery proof reads an 8 MiB tail. Chat first reads 32 MiB, and one follower poll
reads at most 32 MiB. Model detection reads a 1 MiB head. Manifest discovery reads
at most 512 files and 64 KiB from each head. Revive can scan the whole store by
heads until it proves one match or ambiguity, so its worst cost is unknown. See
`rs/agentctl/src/harness/transcript.rs:12`, `rs/agentctl/src/subagents/revive.rs:505`,
and `rs/agentctl/src/subagents.rs:2644`.

One measured Codex corpus was 3.59 GB. It had 817,440 token-count rows, 132,817
reasoning rows, 38,571 patch rows, and 4,431 compaction replacement rows. One
measured set had 1,828 completed-command rows using 82.2 MiB. These are corpus
figures, not normal session sizes. Total Claude and Muse store size, CPU cost,
retention periods, and money cost are unknown in the cited code and docs. Agentctl
activity discards token values, apart from using a Codex token-count time as
progress. See `py/wrkviz/losslessness.py:1`.

### 1.9 Tonight's liaison data point

In tonight's liaison deployment, the coordinator kept an append-only journal. The
liaison read it by line offset and read outbox files for sent work. Agentctl sends
acted as a one-page-at-a-time feed. The result was cheap and gap-free in use.
Owner messages never stayed behind a long read.

That is one night and one coordinator. It proves three narrow things. An offset
cursor is easy to reason about. Small feeds protect owner delay. A named outbox is
easy to check. It does not prove completeness. The journal held only what the
coordinator chose to journal, at the time it chose to write it. A crash, a busy
turn, or a poor summary would leave a clean-looking gap.

Keep the journal as the control in tests. Do not mistake it for a record of what
happened.

## 2. Audit of an optional paged record

### 2.1 What the record is for

The record is for a tailing agent that must answer the owner while the coordinator
works. It needs current facts, order, and proof of gaps. It is not a backup, a
search index, a transcript viewer, or a way to replay thinking.

That scope drives each choice. If a field does not help the liaison answer "what
changed, what is blocked, what was promised, and how old is my view?", leave it
out until tests show a miss.

The feature must be optional per agent. A coordinator with a liaison can turn it
on. A worker with no tailer pays no writer cost and keeps no new text copy.

### 2.2 Page definition: sealed bytes, whole events

Do not define a page by turns alone. One turn can be one line or an hour of prose
and tools. Do not define it by events alone. One event can be a long reply. Do not
cut at a raw byte count in the middle of text if a whole event can be kept.

Recommended rule:

- A page holds whole events in record order.
- Seal it when the next event would pass 8 KiB of rendered page text, when a turn
  ends and the page holds at least 2 KiB, or when its oldest event is 60 seconds
  old, whichever comes first.
- A single event over 8 KiB is split into named parts. Each part is its own event
  with the same source id, part number, part count, and byte range. A part still
  fits one page. No text is cut without a part marker.
- The open page is not readable as history. A status read may name its age and
  byte count, but not return its text as a sealed page.
- Page numbers are absolute for one history id, from 1. They never restart at a
  new day, session, compaction, or process.

8 KiB is a starting point for tests, not a finding. At an assumed four characters
per token, it is about 2,048 tokens. 4 KiB halves owner delay per page but doubles
turns in option (a). 16 KiB halves turns but doubles the text behind one owner
message. 32 KiB is a batch, not a page.

Rendered bytes should govern, because the tailer pays for rendered text. The stored
form can be structured events. Each sealed page also stores its rendered byte count,
event count, first and last event time, seal time, previous page hash, and its own
hash. The hash chain makes a changed or missing page visible. It does not make the
text true.

Turn and time seals matter for lag. A size-only rule can hold a short blocked
notice for an hour. A time-only rule makes many tiny pages in a busy hour. The
mixed rule bounds both, at the cost of uneven pages. That is acceptable. A page is
a delivery unit, not a claim that each page holds equal work.

### 2.3 What goes in a page

Include, in this order of need:

| Event | Content | Why |
|---|---|---|
| Owner or agent prompt | Full shown text, sender, queue id, times | What was asked |
| Assistant prose | Exact text outside tool use | Reasoning the agent chose to print |
| Bridge reply | Body, request key, ordinal, send result | What the owner was told |
| Turn end | Session, turn, stop or error, time | Whether work is still running |
| Decision | Settlement, approval, goal or state change | What was chosen |
| Notice | Blocked, idle, child done, stall | What needs action |
| Tool summary | Name, id, status, duration, exit, counts | What was done, bounded |
| Life marker | Start, restart, compaction, session change | Why source identity changed |
| Gap marker | Source, range or time, reason | What the record does not know |

Prompts need care. A bridge prompt repeats the owner message, a header, a reply
command, and a context command. Store the shown prompt once, but label its parts if
the writer knows them. Do not store the same owner text again as a bridge request
and a queue item. Join them by request and queue ids. If the join fails, keep both
and mark the join as unknown. A duplicate is better than a silent loss, but tests
must count it.

Assistant prose should be exact. Do not summarise at write time. A summary made
before the liaison knows the owner's question will drop the wrong detail. The
tailer may keep its own notes. The record stays source text.

Tool summaries should be narrow by default. Keep tool name, call id, start and end,
status, duration, exit code when known, and counts such as bytes, lines, or files.
Do not keep arguments, command text, patches, file contents, or output. The watcher
already keeps at most 200 command characters for activity in
`rs/agentctl/src/harness/transcript.rs:159`. A history page is read by a model and
may be quoted, so its default should be stricter.

That choice has a cost. The liaison may know that a test ran and failed, but not
which test or why. If comprehension probes fail on tool facts, add a named field,
such as a masked target or first error line. Do not turn on full tool output to fix
one probe.

Exclude thinking, encrypted reasoning, screen rows, attachments, hook bookkeeping,
token-count deltas, and provider payloads. Exclude direct terminal typing unless a
harness prompt event proves it. Claude meta and compaction-summary records must be
labelled as such or excluded. They must never enter as owner prompts.

Decisions are the weak point. Settlement and headless approvals are structured.
Most coordinator decisions are prose. The record can preserve that prose, but it
cannot invent a decision table. A journal can name a decision more clearly because
the coordinator wrote it for that use. Tests should score this gap, not hide it.

### 2.4 Order, late events, and duplicate removal

Each event needs a record sequence, event time, observed time, source kind, source
id, agent, session id when known, and turn id when known. Order pages by record
sequence. Do not sort sealed pages again when a late event arrives.

A late event goes in the open page with its true event time and a late flag. A
correction is a new event that names the old event. Sealed text is never edited to
make the story neat.

Duplicate removal must use source identity first:

- Queue id for a prompt.
- Request key and reply ordinal for a bridge reply.
- Harness session id and record id or UUID when present.
- Tool call id for a tool summary.
- Notice id for a notice.

Body likeness may join a bridge reply to transcript prose only when ids or marker
data support it. The current bridge rules lose an honest identical repeat in
`rs/agentctl/src/chat_runtime.rs:21714`. A history writer that copies those rules
will lose it too. If a source has no stable id, store a source fingerprint and mark
duplicate removal as best effort.

Claude resume can re-append old records with changed fields. Codex child rollouts
can copy parent history. Muse can rotate journals. The writer needs a high-water
mark per source and a seen-id set that outlives one process. Where ids change on
re-append, the test plan must measure duplicates. Do not claim zero duplicates for
all harnesses before that test.

### 2.5 Stability under compaction and restart

A materialised record is stable under compaction because compaction changes the
harness context, not sealed pages. The writer adds a compaction marker when it can
see one. It does not import replacement history as new prompts.

Restart is a writer problem, not a page problem. On start, the writer reads the
last sealed page, the open page, and source high-water marks. It resumes the open
page only if its events were written with the same history id and page number.
Otherwise it seals or discards the open page by a stated rule and writes a gap
marker. Discard without a marker is not allowed.

Session change must not make a new history by default. The history belongs to the
registered agent role over time, with session ids on events. But an agent name can
be reused for a new registration. So the history id must include a registration
generation or its own minted id. A cursor names the history id. A read with the
wrong id fails. It never returns pages from a same-named new agent.

Writer downtime needs a marker. The trace skips downtime text in
`rs/agentctl/src/chat_trace.rs:599`. A history writer can often catch up from queues
and transcripts, because those sources remain. When it cannot, it writes the time
range and source it missed. Catch-up text keeps event time and observed time, so
the liaison can see that it arrived late.

Retention must not renumber. If pages 1 to 40 are pruned, the head still names the
true last page. A cursor at 12 gets a gap for 13 to 40 and then page 41. Pruning
by age or size is a policy choice. It should be off or long for an active liaison,
and it must be named at turn-on time.

### 2.6 Cursor semantics

A cursor is `(history_id, next_page, skipped ranges, updated time)`. It is held per
tailer, not per history. Two liaisons can read at different speeds.

A read should return:

- History id and head page.
- Pages returned, by absolute number.
- Count remaining after this read.
- Gaps in the range, with reasons.
- Oldest unread event time and seal time of the head page.
- Whether the open page holds newer text, and its age.

Default read: return the next `k` unread sealed pages. Advance only on an explicit
acknowledgement, or on a read flag that says advance. A crash after a read but
before acknowledgement gives the same pages again. That is at-least-once delivery.
The tailer must treat page number as the duplicate key.

Newest read: return the newest `k` sealed pages. If pages were skipped, record the
skipped range in the cursor and return it in the reply. Do not call those pages
read. A later read can fill the gap if the tailer asks for it.

Count remaining must say which count it is. After a next-`k` read, it is sealed
pages after the pages returned. After a newest-`k` read, there are two counts:
skipped pages and pages after the head. One number would hide the gap.

An empty read is a fact, not an error. It returns head, cursor, open-page age, and
writer health. A stale writer must look different from a quiet coordinator.

### 2.7 Privacy and redaction

Pages copy prompt and reply text into a new store. That is the main privacy cost.
Turn-on must be explicit per agent. Files should be owner-only. The store should
sit with agentctl state, not in a shared chat thread.

Record tokens must use the markers from #2743 agentctl-redact-tokens-by-default.
Default output shows a `sha256:<12 hex>` marker, not the token. See
`rs/agentctl/src/cli.rs:88` and the redactor in `rs/agentctl/src/cli.rs:4025`.
Classify by meaning, not by a short key list. A key whose normalised form ends in
`token`, a token list, a takeover nonce, stored error text, archive paths, and a
known token inside another string all need care.

A page must have no show-tokens path. The tailer does not need a compare-and-swap
guard. Launch arguments, provider payloads, and environment values stay out.

Known-token redaction is not secret removal. An owner can paste a secret into a
prompt. A reply can quote a file. The design must say this plainly. It should reuse
existing literal redaction where it can, and it needs an erasure rule before build.

Erasure and hash chains conflict. If text must be removed, do not rewrite history
in silence. Replace the page body with a redaction marker, keep page number and
times, break the old hash in a named way, and add a redaction event. Or encrypt each
page with its own key and destroy the key. Either way, a cursor still works and the
gap is visible.

Chat ids and agent names may be needed for order and sender. Host names and consumer
project names are not. Do not copy them from source records into pages.

### 2.8 Cost model, with assumptions named

No measured liaison-day token count was found in the code read. The numbers below
are a model to test, not a bill. Assumptions:

- One page is 8 KiB, about 2,000 tokens at four characters per token.
- The record for one active day is 120,000 tokens, or 60 pages.
- Each harness turn adds 500 uncached framing tokens.
- Each page or batch turn writes 80 output tokens of notes or acknowledgement.
- Cached input costs 0.1 unit, uncached input 1 unit, and output 5 units.
- A normal harness keeps all raw pages in context. No compaction or note-taking
  drops them during the day.

The last assumption is the one to watch. "Tokens burned twice" counts content once
for the coordinator and once for the tailer. A harness may resend the whole tailer
context each turn. Cached input is cheaper, but it is not free, and cache hits are
not promised.

| Keep-up shape | Turns | Uncached input | Cached reads | Output | Units | Units / record |
|---|---:|---:|---:|---:|---:|---:|
| (a) One page per turn | 60 | 150,000 | 3,540,000 | 4,800 | 528,000 | 4.40 |
| (b) Batch of 4 pages | 15 | 127,500 | 840,000 | 1,200 | 217,500 | 1.81 |
| (b) Batch of 10 pages | 6 | 123,000 | 300,000 | 480 | 155,400 | 1.30 |

Units are uncached input, plus 0.1 times cached reads, plus 5 times output. They
are not money. Real prices, cache rules, system prompts, tool lists, and compaction
will change them.

The shape is the finding. Content is the same in each row. Turn count changes the
cost because old pages are read again. Batching cuts cost and adds lag. One page at
a time cuts owner delay and pays for many context reads.

Coordinator cost is not the same as record size. Suppose the coordinator writes
80,000, 150,000, or 300,000 output tokens in a day. If prose and prompts that enter
the record equal 50 percent of output, the record is 40,000, 75,000, or 150,000
tokens. At 80 percent, it is 64,000, 120,000, or 240,000 tokens. Tool summaries add
a little. Thinking and tool output do not enter. These fractions are assumptions.

Input is cheaper than output, but the tailer also writes. If it writes long notes
each turn, output can pass the saved input. The protocol should ask for short notes
or none. A liaison that rewrites each page has built a second coordinator.

Page size and lag trade off in a second way. A larger page seals later under a
size-only rule. The 60-second and turn-end seals bound that lag, but they can make
small pages. In a quiet hour, lag is set by seal time. In a busy hour, lag is set by
how fast the tailer drains pages.

Option (c) can avoid raw-page growth. Suppose a direct-API tailer keeps an
8,000-token state, reads 60 pages, and writes 200 output tokens per page. With no
cache for the state, the model gives 690,000 units. With the state cached, it gives
258,000 units. That is not clearly cheaper than batched harness use. Its win is
control over state, not a promised low bill. If it batches and keeps state short,
cost falls. If it resends a long state each page, cost rises.

### 2.9 Alternatives

| Option | Complete? | Cursor | Tool use | Main failure |
|---|---|---|---|---|
| Journal by offset | Only what is journaled | Line or byte offset | Only if written | Clean-looking gaps |
| Bridge-record tail | Admitted chat only | Request and reply ids | None | Bodies deleted in hours |
| First-party transcript tail | Near-complete raw source | File and byte offset | Full, unless filtered | Large, private, unstable ids |
| Event-sourced paged record | Named events only | Absolute page | Bounded summaries | New writer to build and trust |

Journal by offset is the cheapest and, tonight, the most usable. It needs no new
writer. The coordinator can name decisions in plain words. But it taxes the busiest
agent, and its gaps are silent. It also has no fixed page size, so one read can be
a line or a day.

Bridge-record tail reuses live state. It has owner messages, replies, settlement,
and send results. It misses agent-to-agent prompts that never entered the bridge,
prose outside fences unless the trace is on, tools, and old bodies. Retention in
`rs/agentctl/src/chat_runtime/reply_windows.rs:1` makes it a feed, not a history.

First-party transcript tail has the best source truth. A filtered reader can use
the shared event model in `rs/agent-harness/src/event.rs:12` and add queue and
bridge ids. But a byte offset is not a page. Session rotation, re-append, copied
parent history, and truncation can move or repeat text. Raw reads also risk pulling
thinking and tool output into the liaison.

An event-sourced paged record pays the writer cost once. It gives stable pages,
gaps, and a small surface. Its risk is trust. If the writer drops an event, the page
looks clean. Gap markers, source high-water marks, and tests against raw sources
must carry that risk.

A hybrid is likely best. Use transcripts, queues, and bridge state as sources.
Materialise only named events into pages. Keep the journal as an event kind if the
coordinator writes one. Then a decision note is preserved, but the record does not
depend on it.

## 3. Keep-up mechanisms

### 3.1 (a) Pages as ordinary input, one at a time

A feeder sends one sealed page as a normal prompt. It waits for the harness to go
idle. Before it sends the next page, it checks for an owner message. An owner
message goes next. At most one page turn stands in front of it.

This bound holds only with one page in flight. If the feeder queues ten pages, the
owner waits behind ten turns. If the page turn calls tools or writes a long answer,
the bound is one long turn, not one short page. The page prompt should forbid tools
and ask for a short note or a bare acknowledgement.

Failure modes are queue order, a stuck turn, and cost. A normal harness may also
compact old pages. That can be good for cost and bad for recall. The cursor still
knows what was delivered, but the model may no longer hold it.

### 3.2 (b) Harness timer plus CLI fetch

A timer wakes the liaison. It runs a history read command, gets the next `k` pages,
and reads the count remaining. If many pages remain, it may fetch again in the same
turn or wait for the next timer.

Efficiency against (a) is unknown until measured. The model above says batching
should cut context reads and turn framing. But a timer turn may load a large system
prompt, call tools, or fetch too much at once. A CLI fetch also puts pages in a tool
result. Some harnesses may cut long tool results. The read command must cap `k` and
say if output was cut. A cut page must not advance the cursor.

Delay has two parts. The timer adds wait before a fetch. The fetch turn then stands
in front of an owner message. A short timer cuts lag and raises turns. A long timer
cuts cost and makes the liaison stale. An owner message should trigger a catch-up
fetch first only if unread pages are few. If many are unread, the liaison should say
how stale it is, then answer or fetch by a stated rule.

### 3.3 (c) Small custom harness on direct API calls

A small program calls a model API directly. It owns the state. It can keep a short
rolling brief, drop raw pages after notes, cache a fixed prefix, and stop a page
read when an owner message arrives.

Vibe-talk's discuss helper shows the shape and the limit. The first summary is one
tool-free call. A follow-up may use six read-only tools, for at most four tool
rounds, then one final tool-free step. See `vibe-talk/src/summarize/discuss.rs:1`.
That is a bounded helper, not a coding harness.

The risk is losing harness thinking. Here "thinking" means more than hidden
reasoning. A normal harness brings tools, files, skills, session memory, compaction,
and habits for checking facts. A liaison may need those when the owner asks a hard
question. A direct-API liaison can be fast for status and weak for investigation.

It also adds a new place for keys, retries, model choice, and prompt care. That may
be worth it later. It is a poor first test, because a bad result would not show
whether pages or the new harness failed.

### 3.4 Comparison

| Measure | (a) One page input | (b) Timer and fetch | (c) Direct API |
|---|---|---|---|
| Owner delay bound | One page turn | One fetch turn, plus stale view | Can stop between calls |
| Lag | Low if feeder is prompt | Timer interval plus drain | Low, if program is prompt |
| Token cost | Most turns, most rereads | Fewer turns, batch choice | State can stay short |
| Harness thinking | Full | Full | Only what is built |
| Tools and files | Full | Full | Read-only subset at first |
| Failure mode | Queue fills with pages | Timer or tool-result cut | New harness bugs and keys |
| Build cost | Feeder and priority rule | Timer and read command | Program, state, API care |

No row wins on all measures. (a) protects the owner. (b) protects the bill and keeps
the harness. (c) protects control and risks depth.

## 4. Recommendation

Build in stages, and stop if a stage meets the need.

Stage 0: keep the journal and outbox. Add page-like discipline by hand only for
tests. Name a cursor, a page target, and a gap note. This gives a control with no
new code.

Stage 1: add the optional event record and read command, but no feeder. Sources are
queues, shared transcript events, bridge requests and replies, notices, and life
markers. Pages seal at 8 KiB, turn end, or 60 seconds. Tool use is a bounded summary.
Thinking stays out.

Stage 2: test keep-up (a) and (b) on the same record. Use (b) as the likely default,
with a timer and a small batch. Use (a) when owner delay matters more than cost.
Do not build (c) unless (a) and (b) fail a named bar.

This order separates two questions. Is the record complete and cheap enough? Can a
liaison keep up with it? A direct-API harness built first would mix those answers.

Two rules should not be traded away. A sealed page never changes in silence. A read
never hides a gap. If those rules fall, the liaison will sound sure while standing
on missing text.

## 5. Test plan

### 5.1 Test data and ground truth

Use three sources of truth. First, fixture events with known ids, times, repeats,
late events, and gaps. Second, a recorded busy day replayed from queues, bridge
state, and transcripts, with private text kept local. Third, a live liaison day.

Ground truth for comprehension must be written before the tailer answers. Each
probe names the fact, the page or source that proves it, and the time it became
true. A probe with no source is dropped.

Test each harness that the record claims to support. Claude resume re-append, Codex
copied parent history and compaction, and Muse journal rotation are named cases, not
edge trivia.

### 5.2 Measurable bars

| Measure | How to measure | Bar to pass |
|---|---|---|
| Seal lag | Event time to sealed page | p50 at most 75 s; p95 at most 3 min |
| Tailer lag | Head event time to tailer cursor | p50 at most 2 min; p95 at most 5 min |
| Owner delay | Owner send to liaison turn start | p95 added delay at most 45 s; max 90 s |
| Pages in front | Pages queued before an owner turn | At most 1 in (a); 0 queued batches in (b) |
| Content ratio | Tailer uncached input / record tokens | At most 1.30 in (b); report (a) |
| Unit ratio | Model units / record tokens | At most 2.00 in (b), with prices named |
| Output discipline | Tailer output / record tokens | At most 0.10, prose notes only |
| Comprehension | 30 probes per checkpoint | At least 27 right; 0 invented facts |
| Stale honesty | Probes after a known gap | Gap or age named in every answer |
| Restart | Kill writer and tailer mid-page | 0 lost sealed pages; 0 silent gaps |
| Compaction | Compact coordinator and tailer | Page numbers and cursor unchanged |
| Duplicates | Known ids in sealed pages | 0 duplicate ids; repeats with new ids kept |
| Privacy | Token and secret fixtures | 0 raw record tokens in pages or reads |

Bars are starting bars for a first trial. They are not findings. If a bar is wrong,
change it before the trial and say why. Do not move it after a miss to make the
trial pass.

Lag needs a clock rule. Event time, seal time, fetch time, and turn start must use
the same clock or name their offset. A p95 over ten events is weak. Report the count
beside each percentile.

Token ratio needs real usage fields. Report uncached input, cached input, output,
turns, pages, and record tokens. Do not report only money. Prices change, and a
cache hit can hide turn count.

### 5.3 Comprehension probes

At each checkpoint, ask 30 questions. Use the same mix each time:

- 6 on owner asks and promises.
- 6 on current work and blockers.
- 5 on decisions and who owns the next step.
- 5 on sent replies and what the owner was told.
- 4 on tool facts, such as a test run, failure, or landed change.
- 4 on age, gaps, and what the liaison does not know.

Score right, wrong, stale, and invented. A stale answer was once right but is no
longer right. An invented answer has no source page. The bar is at least 27 right
of 30, no invented facts, and every gap named.

Compare journal-only, paged record with (a), and paged record with (b) on the same
replay. Use fresh tailer sessions. Do not let one tailer see another tailer's notes.
If (c) is built later, give it the same pages and probes.

### 5.4 Failure and survival cases

Run these cases by name:

1. Writer killed while a page is open.
2. Tailer killed after read and before acknowledgement.
3. Coordinator restart with a new session id.
4. Coordinator compaction mid-turn.
5. Tailer compaction with unread pages.
6. Claude resume that re-appends old records.
7. Codex child rollout with copied parent history.
8. Muse journal rotation after compaction.
9. Honest identical reply sent twice.
10. Late event with an old event time.
11. Oversize reply that needs parts.
12. Pruned pages under an old cursor.
13. Newest-`k` read with a skipped middle.
14. Record token in a key, a list, error text, and a path.
15. Owner message sent while a page or batch turn runs.

Each case checks page numbers, cursor, gap markers, and text. "It did not crash" is
not a pass.

### 5.5 What would change the recommendation

Keep the journal only if it meets the comprehension bar and the paged record does
not beat it enough to pay for a writer. That can happen if coordinators journal
well and tool facts rarely matter.

Choose (a) over (b) if owner delay or lag fails in (b) and cost in (a) is accepted
with real usage fields. Choose (b) if it meets lag and delay bars at lower cost.

Build (c) only if both harness options fail cost or delay, or if state control is
the proven miss. A direct-API trial must then score investigation probes, not only
status probes. Fast wrong answers are not a win.

Drop tool summaries if probes show no gain. Add one named tool field if probes fail
on that field. Do not add full tool output by default.

## 6. Open questions

- Who may turn the record on, and for which agents?
- How long are pages kept, and who may prune them?
- Is a journal event required, optional, or not part of the record?
- Which tool summary field, if any, earns its privacy cost?
- Does the liaison need worker histories, or only the coordinator?
- What model and price set will the first trial report?

These are owner and trial choices. The design does not need them settled to test
pages, cursors, and gaps.

## 7. Sources read

Bridge and trace: `rs/agentctl/src/chat_runtime.rs:3061`,
`rs/agentctl/src/chat_runtime.rs:4132`, `rs/agentctl/src/chat_runtime.rs:15796`,
`rs/agentctl/src/chat_runtime.rs:21714`, `rs/agentctl/src/chat_transcript.rs:719`,
`rs/agentctl/src/chat_trace.rs:599`, `rs/agentctl/src/chat_service.rs:1126`.

Queues, inbox, and headless events: `rs/agent-queue/src/queue.rs:72`,
`rs/agent-queue/src/schema.rs:56`, `rs/agentctl/src/inbox.rs:131`,
`rs/agentctl/src/headless/events.rs:56`, `rs/agentctl/src/headless/tail.rs:994`.

Transcripts and activity: `rs/agent-harness/src/event.rs:12`,
`rs/agent-harness/src/claude.rs:1`, `rs/agent-harness/src/codex.rs:1`,
`rs/agent-harness/src/muse.rs:1`, `rs/agentctl/src/harness/transcript.rs:159`,
`py/wrkviz/losslessness.py:164`.

Chat copy and discuss helper: `vibe-talk/src/cache/schema.rs:69`,
`vibe-talk/src/config.rs:283`, `vibe-talk/src/transcripts.rs:86`,
`vibe-talk/src/summarize/discuss.rs:1`.

Redaction: #2743 agentctl-redact-tokens-by-default, `rs/agentctl/src/cli.rs:88`,
`rs/agentctl/src/cli.rs:4025`.
