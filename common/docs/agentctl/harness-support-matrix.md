# Harness support matrix

What `agentctl` actually does for each coding-agent harness, from the code.

agentctl drives harnesses it does not control through their terminal
screens, their command lines, and the files they write. Almost every such
fact is specific to one harness: the glyph in front of its composer, the
key that submits a staged prompt, where it writes its transcript, whether
a follow-up typed mid-turn steers, queues, or is refused. Those facts live
behind one adapter per harness (#574 harness-adapters), and the support
levels diverge — in places nobody intended. The owner asked for one table
that says, honestly, what each harness gets (owner 082, 2026-11-15;
#1561 harness-support-matrix).

This document is that table. It records the code's truth on the day it was
written, not what any guide or skill claims. Where a guide or skill claims
more than the code does, the claim is listed under
[Claims the code does not back](#claims-the-code-does-not-back) at the end.

## The rule

**Any change that adds or removes support for one harness updates this
matrix in the same commit.** A new per-harness branch, a new adapter
method, a harness added to or dropped from a list, a fix that works on
one harness first — each changes a cell here, and the commit that changes
the code changes the cell. The same rule is stated in this repository's
`AGENTS.md` and in the agentctl skill; a change that lands without the
matrix update is incomplete.

## How to read this

Command names below use the 0.45.0 tiers (`agentctl adv ...` for delivery
evidence, naming internals, operations, recovery and chat administration).
That's a spelling change, not a capability one: no cell moved when the
commands did, and the old spellings remain hidden aliases.

| Mark | Meaning |
| --- | --- |
| supported | the capability works for this harness today |
| partial | it works with a named limitation |
| none | agentctl does not do this for this harness |
| in progress | a named lane is changing this cell now |

Columns:

- **Claude Code**, **Codex**, **Muse**: the interactive TUIs, driven in a
  terminal pane (Herdr or tmux) by the Rust edition, which is the edition
  the tracked launchers run. Per-cell differences in the Python edition
  are called out in [The Python edition](#the-python-edition).
- **Unknown TUI**: any other TUI, driven by harness-neutral screen rules
  (`--harness unknown`, #850 unknown-harness-mode). It knows no phrase,
  glyph, launch argument, or transcript of the program it drives.
- **Headless**: a harness driven over its structured protocol instead of
  a terminal (#565 headless-coordinator). Today this build runs Claude
  Code, Codex, Muse, Pi and Antigravity headless; the cell says so wherever it
  matters. Codex rests on fake conformance, with no live completed turn
  behind it yet (#1233 headless-codex; see the headless-mode row), so its
  cells describe what the code does, not what a live run has proved.
- **Pi**: a terminal harness Herdr knows by that kind, plus a headless
  RPC adapter and an agentcloud driver. It has its own section below
  rather than a seventh column, because most of its rows were written
  against fixtures and short live probes and the section says, row by
  row, which ones a live pane or a live wrapper still owes.

Every cell names its code path. Paths are relative to this repository;
`rs/` is the Rust edition, `py/` the Python edition.

## The matrix

| Capability | Claude Code | Codex | Muse | Unknown TUI | Headless |
| --- | --- | --- | --- | --- | --- |
| Send: typing + submit | supported | supported | supported | partial | supported (all five) |
| Second Enter after delivery (#1691) | supported | supported | supported (delayed re-check, #1732) | none | n/a (no composer) |
| Send: prompt text with control or direction characters (#2804) | supported | supported | supported | supported | supported (all five) |
| Send: delivery receipts | supported | supported | supported | partial | supported (all five) |
| Cancel a queued prompt (#1312) | supported | supported | supported | supported | supported (durable queue) |
| Send: relationship addressing (#1904: `--to-manager`, `--to-children`, skip-level header) | supported | supported | supported | partial | supported (all five) |
| Follow-up while working | partial | supported | supported | none | n/a (queued turns) |
| Stuck-paste / Enter backstop | supported | partial | supported | partial | n/a (no composer) |
| Composer / draft detection | supported | supported | supported | none | n/a |
| Busy / idle detection | supported | supported | supported | partial | supported (event log) |
| Interrupt a running turn | supported | supported | supported | partial | partial (Antigravity none) |
| Approvals relay to chat | none | none | none | none | partial (Claude and Muse; Codex, Antigravity and Pi none) |
| Permission prompts refused, never approved (#2421) | supported | none (report only) | partial (command approvals; peer dialog reported) | none | partial (Claude; Codex and Antigravity need their bypass) |
| Blocked-pane phrase scan ignores the transcript above the input box (#3474) | supported (framed input box) | none (scan unchanged: banner above the composer) | supported (verified editor) | partial (an unnamed pane takes either proof) | n/a |
| Forms / questions (`prompts`, `answer`) | supported | supported | none (detect only) | none | n/a |
| Trust dialogs | supported | supported | partial | none | n/a (Codex trust flags refused) |
| Headless mode itself | supported | partial (`codex exec` + resume; no live completed turn) | supported | none | — |
| Transcript reading | supported | supported | supported | none | supported (typed events) |
| `--trace-thread` harvesting | supported | supported | supported | none | supported (typed events) |
| `tail` / `console` / `read` | partial | partial | partial | partial | supported |
| Session identity | supported | supported | supported | none | supported (Codex and Antigravity mint theirs) |
| Takeover / handback | n/a (is the target) | none | none | none | supported (Claude only) |
| Restore / revive (launch replay) | supported | supported | partial | none | supported (all five) |
| Profile refresh on revive (#1928) | supported | supported | supported | none | none |
| Effort control | supported | supported | supported | none | supported (all five) |
| Model selection | supported | supported | supported | none | supported (all five) |
| Launch-env replay | supported | supported | supported | partial | supported (profile `env` refused) |
| Permission bypass at launch | supported | supported | supported | n/a | supported |
| Chat-bridge delivery | supported | supported | supported | partial | supported (all five) |
| Watcher notices (DONE / BLOCKED / idle / stalled) | supported | supported | supported | partial | supported (event log) |
| One-time orientation (owner 358) | supported | supported | supported | none (adopt-only) | supported (all five) |
| Bridge-down alert (#3059) | supported (record state and work age) | supported (record state and work age) | supported (record state and work age) | supported (record state and work age) | supported (record state and work age) |
| Chat authorship stamp (#3060 chat-authorship-events) | supported (capture, proved command, trace) | supported (capture, proved command, trace) | supported (capture, proved command, trace) | partial (capture, proved registered command; no trace) | supported (log capture, proved command, trace; approval is bridge) |
| Lifecycle-lock ranks (#2834) | supported | supported | supported | supported | supported (durable queue) |
| Turn ended on an API error (#2523) | supported | none (screen only) | supported | none | partial (Muse typed error, #3091; Codex and Antigravity failed turns) |
| Raw messages (no sender header) | supported | supported | supported | partial | supported (all five) |
| Proved raw slash (`send --raw-slash`, #2838) | supported | supported | supported | none | none |
| Goal commands | supported | supported | supported | none | partial |
| Skill installation | supported | supported | supported | none | n/a |
| Boxed launch (`--slot`, userns) | none | none | supported | none | partial (Muse view; Claude, Codex and Pi cgroup; Antigravity unproven) |
| Headless slot box (`--slot`, #3328) | partial (cgroup) | partial (cgroup; no live slot drill) | supported | none | partial (root refuses) |
| Eden slot launch (`--slot`, #3195) | none (unproven) | none (unproven) | partial (hermetic Muse only; no live lane) | none | partial (same resolver; unproven live) |
| Stop keeping the slot (`--keep-slot`, #3000) | supported | supported | supported | supported | supported (Rust, #3328) |
| Send from a slot box (host relay, #2935) | supported | supported | supported | supported | supported |
| Masked paths (`masked_paths`, #2163) | none | none | supported | none | partial (Muse proven; Codex refused outright) |
| No MCP servers (`no_mcp_servers`, #2163) | supported | partial | none | none | partial (Claude and Codex) |
| Coordinator-lean launch (`coordinator_lean`, #2322) | supported | none | none | none | partial (Claude only) |
| Command guard (`command_guard`, #2994, roots #2999) | supported | none | none | none | partial (Claude only) |
| Launch-argument overrides (`agentctl set --args`, #2558) | supported | partial (effort only) | partial (effort only) | none | partial (Claude, Codex, Muse and Pi; Antigravity none) |
| Strict MCP pin (`strict_mcp_config`, #2558) | supported | none | none | none | partial (Claude only) |
| Transient-failure recovery | supported | supported | none | none | none |
| Stalled-goal resume | none | supported | none | none | none |
| Team-pinned services (#3109) | partial (agentctl and Slack) | partial (agentctl and Slack) | partial (agentctl and Slack) | partial (agentctl and Slack) | partial (wrappers move) |
| Stop waits for the harness to exit (#3194) | supported | none | supported | none | supported (all five) |

The rows below give, for each capability, the one-line truth per harness,
the issue that tracks it, and the code that implements it. A reader who
only reads the table above gets the shape; a reader changing one cell
reads its row first.

## Row notes

### Send: typing + submit

Verified submission — stage the text in an empty composer, press the
submission key, prove the text left the composer — is implemented per
adapter (`HarnessAdapter::verified_submission`, `composer_view`,
`submit_key` in `rs/agentctl/src/harness/mod.rs`; driver in
`rs/agentctl/src/submission.rs`).

- **Claude Code**: supported. Framed and unframed composer readers
  (`rs/agentctl/src/harness/claude.rs`); submits with Enter.
- **Codex**: supported. Composer reader in
  `rs/agentctl/src/harness/codex.rs`; submits with Enter, or Tab while
  busy (Tab queues for the end of the turn). Codex 0.164's boxed layout
  (one status row under the shaded composer box) and 0.169's two-row
  footer (status row, then hint row) both parse: the status row is
  recognised by shape (`<model> <effort> · /path [· title]`), so an
  idle 0.169 pane accepts sends (#1553 codex-footer-composer, landed
  8a0d30a5).
- **Muse**: supported, by a separate path. The Muse adapter has no
  composer view; delivery goes through the verified-process editor
  reader in `rs/agentctl/src/client.rs` and the Muse submission paths in
  `rs/agentctl/src/subagents.rs` (#505 agentctl-muse-followup,
  #678 muse-bridge-latency, #1085 muse-send-staged-unsubmitted).
- **Unknown TUI**: partial. Bracketed paste, poll until the paste shows,
  Enter, poll until it leaves the bottom of the screen
  (`rs/agentctl/src/unknown_harness.rs`). Nothing about the program is
  known, so staging is judged from screen movement alone.
- **Headless**: supported for Claude Code, Codex, Muse, Pi and Antigravity — the
  durable queue is the only drainer and the wrapper feeds the harness
  process (`rs/agentctl/src/headless/wrapper.rs`, adapters in
  `rs/agentctl/src/headless/claude.rs`,
  `rs/agentctl/src/headless/codex.rs`,
  `rs/agentctl/src/headless/muse.rs` and
  `rs/agentctl/src/headless/pi.rs` and
  `rs/agentctl/src/headless/agy.rs`). Codex gets one `codex exec --json`
  per turn from a hidden relay (`headless-codex-exec-relay`), with the
  prompt on stdin and `codex exec resume <thread>` once a thread
  exists; nobody has watched a live turn complete yet.

### Send: prompt text with control or direction characters (#2804)

A prompt holding control characters (pasted test output with colour
escapes, a NUL) or bidirectional embeddings, overrides or isolates is
delivered, never refused, and never holds the queue
(#2804 agentctl-queue-undeliverable-head-blocks). One text rule,
`agent_queue::text::show_controls` (`rs/agent-queue/src/text.rs`), keeps
line feeds and tabs, turns carriage returns and Unicode line breaks into
line feeds, and writes every other control character (C0, DEL, C1) and
every direction control (U+202A-U+202E, U+2066-U+2069) as `\u{hex}`.
Other format characters are kept, so emoji sequences survive; agent-teams
relays bodies under a stricter rule that also escapes them
(`escape_body_lines` in `rs/agent-teams/src/envelope.rs`). When any
character was shown, the text ends with one line,
`[agentctl: N control or direction character(s) shown as \u{..} escapes;
the exact text is kept with queue message ID]`, and the record keeps the
exact original in `raw_text` (else `text`).

- **Every interactive path** (Claude Code, Codex, Muse, Unknown TUI, the
  native `agent prompt` path included; a proved `--raw-slash` line is
  control-free by validation, #2838): `agentctl send` stores
  the shown text at enqueue (`enqueued_item`/`store_shown` in
  `rs/agentctl/src/agent.rs`), and every drain types `typed_text`, which
  shows anything another writer left raw. `deliver_one` and the
  transports (`text_refusal` in `rs/agentctl/src/submission.rs`, used by
  `submit_verified`, `unknown_harness::submit` and the Muse baselines in
  `rs/agentctl/src/subagents.rs`) refuse a raw control character with an
  `undeliverable:` reason, which the drain files instead of holding on.
- **Undeliverable text**: a prompt that is blank, or over the 120 KiB
  typed-prompt limit once shown, is refused by `send` (nothing queued) and,
  when another writer queued it, filed in `failed/` by the drain with an
  `undeliverable:` error (outcome `invalid_message`); the prompts behind
  an ordinary one are delivered in order, while a malformed order or a
  barrier goes on holding from the filing. The attempt bound is a pane
  rule rather than a wrapper one: a pane drain whose call bound is at
  least the default of 3 files any prompt whose recorded attempts reached
  it with an `out_of_attempts:` error, Python's ordinary prompts included,
  and ordinary work behind that filing continues where a filed barrier
  keeps holding. A smaller per-call budget keeps the prompt pending and
  stops that drain instead, with the result saying pending rather than
  delivered. Both editions judge the count again on the document the
  reload merged after readiness, through the same bound judgement as
  at the turn, so a copy arriving during the unlocked wait with a
  spent count never types or starts a batch. The sites still order
  the delivery-order gate differently in both editions, and no harness
  cell diverges there: expiry, where that drain runs it, and the turn
  ask the set-aside reading before the gate, while the reload asks it
  for a remembered retirement after the count parse and before the
  gate, then runs the gate before a deadline alone. A spent, expired
  document with a malformed order expires standing and files malformed
  when the edit lands during the wait, and one the gate holds expires
  standing and stays pending on the reload. The claim judgement comes
  first for a readable set that reaches it, so a processed record
  settles its copy and a decisive filing holds one pending; which
  copies reach it splits the editions, as the damaged sentences in
  this bullet say.
  A retirement falls through to the count and the one reading at both
  sites, so a tombstone keeps the operator's reason in Python too and
  a count that isn't a count quarantines the raw bytes; the
  not-staged return likewise asks before it counts a permanent
  blocked pass, and again after the settled-screen read where that
  count didn't file, which isn't quite Rust's two asks before the
  count. A clean standing `not_after` in `inbox/` that the judgement
  leaves clear and expiry reaches ends expired there, its count
  unparsed; a copy that reaches its turn instead, carrying typing
  evidence or in a drain that doesn't run expiry, meets the count
  parse first, so a count that isn't a count quarantines the raw
  bytes. A document the reader won't read — a lone surrogate or
  nesting past its bound — gets the torn file's answer at its site:
  a lone standing prompt quarantines raw at its turn, and an
  unreadable tombstone says nothing in the reading, where an invalid
  count still quarantines first and a cancelled copy answers
  "already retired". A duplicate splits the editions: in Python a
  damaged copy in a judged duplicate set errors with nothing moved,
  because its drain judges the copies before it loads the pending
  one alone, while Rust's pane drain loads the pending copy first,
  so a damaged pending copy beside a processed record alone
  quarantines raw before the judgement sees the set and a damaged
  other copy beside a readable pending one still errors in both.
  Python's selection still
  refuses `inbox.v2/`, a waiting tombstone, an `inbox/` `raw_slash`,
  and a valid future hand edit there, meaning a whole number of
  unsigned milliseconds within 64 bits, since writers put a real
  deadline in the second lane; a future float is invalid. A readiness
  refusal judges the stale pre-wait document and its write-back can
  land over a hand edit that arrived meanwhile, and an occupied claim
  lock returns a deadline alone to its pending lane in both editions.
  A drain's own
  `--deadline` splits them too, and no harness cell diverges there
  either. Rust's is hard, counted from the call's start over the
  agent lock as well, read from `send_deadline_seconds` where the
  call doesn't name one, and it starts no prompt past it. Python's
  clock starts before the first lifecycle lock but bounds neither
  that wait nor a later attempt's, it doesn't read that setting, and
  a managed send or drain holds no lock between attempts, as Rust's
  doesn't. Each attempt's lock waits attempt before they check and
  readiness keeps a zero-length probe, so free locks and an idle
  pane can type a send or a drain prompt past it. A probe refusal
  isn't pending by promise in Python: the set-aside reading asks
  first and a permanent block can file ordinary work at its
  settled-pass bound, where busyness stays pending. Watch tells the
  sender and the coordinator once each (`report_undelivered` in
  `rs/agentctl/src/agent_watch.rs`), and names the prompt a drain stops at
  by id, age and reason.
- **Headless** (all five): the wrapper hands the
  harness the shown text (`input_text` in
  `rs/agentctl/src/headless/wrapper.rs`) and files a blank one; there is
  no size limit (stdin). The Codex relay writes that text to
  `codex exec` on stdin, so a control character never becomes an
  argument or a terminal key.
- **agentcloud**: `cloud_send_record` resolves a chat request's send-time
  field, then applies the rule before the size check; the brief too
  (`rs/agentctl/src/subagents/cloud.rs`).

### Send: delivery receipts

A send never reports `delivered` merely because keys were sent, but
what it does rest on varies, and the receipt now grades it (#3160
delivered-transcript-proof): `harness_transcript` when the harness's
own record names the prompt, `screen` when a checked composer showed
the prompt leave it — printed above the composer or in the harness's
queue block, or settled without coming back through the print grace —
and `lifecycle` when an unconfirmed submission only made the pane
report working, which names no prompt at all (`SubmissionReceipt` in
`rs/agentctl/src/submission.rs`; the sender header every receipt rides
on is #609 sender-header-mandatory). Only the first kind proves the
harness recorded the prompt, so `agentctl adv delivery receipt` prints
`transcript: proved|unproven` beside the evidence words, and a screen
or lifecycle delivery gets a "no blind retype" resend line rather than
a plain "no". A transcript miss never downgrades the delivery, since
queued behind a turn, no adapter and not flushed yet all look like
lost.

- **Claude Code, Codex**: supported, from the composer/transcript proof
  in `submit_verified`.
- **Muse**: supported, from a new user turn above the editor or Muse's
  journal recording `runtime.user_intent.accepted`
  (`rs/agentctl/src/harness/muse.rs`, `JournalWatch`).
- **Before a drain files any of the three as failed** (#1882
  agentctl-false-failed-deliveries, Rust edition), it asks the harness's
  own transcript — the session file its adapter already locates
  (`HarnessAdapter::transcript_took`): a prompt recorded there as an
  accepted user turn at or after the delivery's claim is delivered
  (recorded `queued` with a `transcript_proof` note on the processed
  record), never filed `possibly_submitted` and never retyped. Since
  #3160 it asks once more, positively, before closing a confirmed
  record for Claude Code, Codex and Muse, so a delivery the harness
  did record says so instead of resting on the screen alone; agy, an
  unknown TUI and a cloud agent have no such adapter and keep their
  screen or lifecycle grade. The screen stays primary either way; the
  transcript is only a positive proof, generalising the stranded-paste
  proof of #1099 claude-stranded-false-lost. The Python
  edition keeps the screen-only rule, records the same proof kinds for
  its own drains, and keeps the kind on a record another drainer
  proved; that divergence is recorded under
  [The Python edition](#the-python-edition).
- **Unknown TUI**: partial. A receipt needs the prompt shown as
  submitted; text that only left the bottom of the screen proves
  nothing, and the send stays possibly-submitted (#852, cited from
  `rs/agentctl/src/unknown_harness.rs`).
- **Headless**: supported — the wrapper logs turn acceptance and
  completion as typed events (`rs/agentctl/src/headless/events.rs`), and
  `processed/` alone earns `delivered` (#3091
  headless-muse-honesty). A vanished item is `unknown`, one set aside
  untyped is `cancelled`, and `send` exits 75 pending, 76 possibly
  submitted, 65 cancelled and 1 unknown, as `receipt` does;
  `--queue-only` pending stays the success it asked for. Recovery after
  a crash asks Codex's rollout under `$CODEX_HOME/sessions` for the
  unique user prompt itself, because `codex exec` records no caller
  input id. Only a found prompt proves anything: the live smoke's
  started turn left `task_started` with no `user_message`, so a
  readable rollout without the prompt is unknown rather than absent,
  and nothing replays on it. A combined batch's members aren't
  returned on that proof either, so a batch fails closed.

`held` means two things in every column that holds a queue, and the
receipt says which, or both: an unsure generation (an incomplete rename
or revive journal) and a delivery order (owner 358; the user guide's
"Delivery order" owns the format). Where both apply, the journal comes
first in the reason with the gate beside it, escape included, and the
resend ending follows what the order still needs rather than promising
a drain will deliver work an operator has to answer. In-flight work
stays in flight under a journal, because it's claimed and may have
typed: a pane copy names the journal alone, while a wrapper copy may
keep its barrier reason and claims less, because the wrapper never
checks these journals. An in-flight barrier holds
everything; otherwise pending and failed barriers rank together, so a
different pending sequence 0 goes before a failed sequence 1 and
nothing types when the failed barrier is the head. A pending copy
beside its own holding filing ranks as the filing, and the claim
holds it by name, so it can't type past a teaching that may already
have landed. A headless queue takes the queue
reader's own document for pending and in-flight items, so a teaching
waiting on its slash and everything behind an ambiguous in-flight
barrier read `held` with the reason named, while settled phases keep
journal wording rather than claiming a pane proof, and without the pane
pending bound, which the wrapper doesn't enforce: ordinary wrapper work
carries a deadline only where its own `not_after` gives it one. Writers
can't set `not_after` on an ordering item in either edition, so its
receipt carries no deadline in flight any more than pending, though a
hand-edited valid value is still honoured by expiry and the receipt.
The pending bound ends neither an ordering item nor
ordinary work a barrier holds or has held — a valid `not_after` on that
ordinary work still does — and blocked passes never file a teaching,
because a pane's permanent block isn't evidence it should end. The held
exemption is a `delivery_order_held_at` stamp a drainer records before
recovery, a tombstone, expiry or typing can settle the barrier, in both
pane editions and the wrapper scan, so a cancel, a priority or limited
drain, or a blocked pane after the teaching lands can't expire work whose
receipt promised no deadline. Work queued after the release keeps its
ordinary bound, and a barrier that settled under a build that wrote no
stamp still keeps the work it held. Expiry and the receipt share one
helper in each edition for that question — the stamp, or work queued no
later than when the latest barrier settled, a released filing's tombstone
included, which Python's scan now reads as a tombstone — so the receipt
nulls that bound before any drain runs, pending, in flight and
journal-held alike, apart from a valid `not_after`. A barrier an older
build withdrew or deleted leaves no artifact for either, so unstamped
work behind that gap still expires. The watcher's sender notices judge a
mixed batch line by line and don't promise the bound for ordering items
or stamped work, naming the receipt for the gate detail; held work no
pass has stamped yet can still read as ordinary in a notice, though,
pre-stamp settled case included, because the watcher runs neither the
gate nor the settled scan, and expiry never applies the bound to any of
it. A receipt answers copies in the resend's order, archives alone
still failed and acknowledged, a safe archive beside pending still
pending, and a failed answer merges its filings first; an attempt-bound
filing's advice says proof can reclassify it and nothing can requeue it,
waiting for the rerun beside a journal. A malformed order keeps
holding after its invalid filing, from pending, in flight, failed and the
archives in a pane queue and a wrapper queue both; the Rust cancel is the
practical escape, since a requeue files it invalid again. A priority
drain's closure brings the pending barriers and the whole pending
dependency chain, a failed head isn't in it, and the claim gate holds
everything it brought, while a failed ordinary slash releases the teaching
behind it and a failed barrier holds regardless. The gate's escape is
the queue's own: a live pane keeps the cancel and the recheck in their
old words, beside a journal the cancel works (a busy lifecycle lock may
defer it) while a pane recheck waits for the rerun, and a headless queue
keeps the cancel without the recheck it never had, naming the wrapper's
next scan as what files a malformed head. A settled headless copy keeps
its plain wording beside the journal reason, since it bypasses the queue
reader. An archived copy keeps its reason and drops every live promise
in the whole document, that reason included, in both editions: no
deadline, no drain typing it now or filing a malformed head, and no
cancel or same-id recheck against an agent that no longer exists. A name
whose directory isn't live while a rename or revive journal stands gets
no archived document at all; both editions error and name the journal
and its rerun, since the rerun is about to carry that queue forward.

The recipient document is narrower than "every command". The shared
printer names `agent`, `pane`, `recipient` and the `receipt` command
only for a typed undelivered error with a message id and one statically
known target, a start whose brief stayed pending included. Relationship
sends aren't the printer's to judge, since only the send knows whom it
resolved, and the send names them: `--to-manager` (Rust only) always
names the resolved recipient, with the `recipient` object on a typed
error and the name alone on a returned document, while `--to-children`
names each child it queued or typed for and leaves an errored child as
`agent` and `error` alone, the first error standing sparse where every
child errored. `revive --all` and `restart --team` don't print the
document in either edition, because each agent's failure becomes that
agent's report row. A revive or replace usually folds its drains into
its own report and only a bubbled typed outcome gets the document, and
what stays sparse is one that bubbles up with no one target — handover,
restore, services, the compatibility commands and an id-less lock wait.
Python has no relationship sends, handover, restore or services, so its
half is the printer and the two batch reports. An unknown pane omits
the top-level `pane`, with
`recipient.pane` and the recipient token null. A Rust headless start reports
its record with `brief_message_id`, a Python turn-runner start queues
numbered turns, and a cloud start journals through agentcloud, so none of
them pends that way.

### Follow-up while working

What `agentctl send` may do while a turn runs (`FollowupPolicy` in
`rs/agentctl/src/harness/mod.rs`):

- **Claude Code**: partial — opt-in only (`OptIn`); a follow-up is typed
  only when the caller asked for delivery while working, and waits for
  a tool boundary.
- **Codex**: supported — always (`Always`); Codex steers on Enter and
  queues on Tab itself.
- **Muse**: supported — when verified (`WhenVerified`); Enter steers the
  running turn at once, proved from the screen or the journal.
- **Unknown TUI**: none (`Never`). A working pane takes no typed
  follow-up; the prompt waits in the queue.
- **Headless**: not applicable — every send is a queued turn. Codex is
  one of the strictest here, with Antigravity: `codex exec` takes no mid-turn
  steering at all, so the wrapper writes nothing during a turn and
  an input that arrives then stays in the durable queue for the next
  one, where Claude Code starts a `now` input between tool calls.

An idle-gated slash or goal ahead of ordinary prompts doesn't hold them
back (#3180 codex-goal-pending-retype, both editions): the drain probes
the slash, records a `head_of_line_slash_held` reason when a working
pane is the only thing holding it, and ordinary prompts behind it
deliver under the policy above, while slash items keep their order
among themselves. A dialog or any other refusal still stops the drain,
and `status` names the block as `head_of_line_block` for as long as
ordinary work waits behind it.

### Stuck-paste / Enter backstop

The backstop for a prompt agentctl typed that the harness left
unsubmitted in its editor. Two layers: a delivery that finds such a
draft submits it before typing its own prompt (#720
agentctl-muse-stale-draft; `recover_typed_draft` in
`rs/agentctl/src/submission.rs`, Muse's own copy in
`rs/agentctl/src/subagents.rs`), and the watcher's idle sweep submits
one it finds later (#731 agentctl-paste-tail-flush, #1546
agentctl-unsubmitted-paste-backstop; `sweep_editor_drafts` in
`rs/agentctl/src/agent_watch.rs`). Attribution is deliberately strict:
only a draft that matches a prompt the queue records as typed (or, on
Muse, the prompt being delivered; see below) is ever submitted, under
per-harness vouching (Muse `Recent`; Claude Code and
Codex `Unproven`, because their history keys recall the newest prompt)
in `rs/agentctl/src/stale_draft.rs`.

- **Claude Code**: supported (composer reader; the tall-draft unframed
  fallback landed with #1546).
- **Codex**: supported — the 0.169 footer misread that made the reader
  see a draft that is not there is fixed (#1553, landed 8a0d30a5), so
  Codex drafts attribute and flush like Claude Code's.
- **Muse**: supported (the Muse editor reader; #1546). A placeholder draft
  whose size exactly one typed delivery in its lookback has is attributed
  to that delivery even when later prompts followed it (#1732); a size
  two deliveries share still names neither. Since #2399 the Muse typing
  paths (the follow-up into a running turn, the idle path, and the native
  prompt) stamp `paste_started_at` durably before the paste, as
  `submit_verified` already did for Claude Code and Codex. A stop or a
  crash after a Muse paste is now recorded as typed (filed possibly
  submitted, or recovered as stranded) instead of left pending with no
  attempt. A Muse delivery also recognises the prompt it is delivering
  when an earlier attempt left that prompt's own paste in the editor with
  no typing record: the whole framed text, or a placeholder of its size
  that no typed record shares. It submits that copy, busy or idle, and
  never types the prompt again. A placeholder whose size a typed record
  shares is refused untouched. Claude Code and Codex don't get this
  delivering-prompt recognition: their verified path stamps before typing.
- **Unknown TUI**: partial — report only from the per-harness sweep,
  which cannot read an unknown editor, so a stranded prompt there
  becomes a `draft: unreadable` blocked finding from that layer. The
  harness-agnostic watcher backstop below does submit a text-visible
  stuck paste there. The queued send itself retries with Enter only,
  never re-typing (#850).
- **Every harness, landed**: a harness-agnostic backstop that submits
  any text-visible stuck paste, so no per-harness reader is needed for
  the common case (#1560; `rs/agentctl/src/paste_backstop.rs`, pressed
  from the watcher's sweep). Placeholder-only pastes (`[Pasted Content
  N chars]`, `[Pasted text #K +M lines]`) show no screen text to match,
  so they stay with the per-harness readers. Since #1683 the same
  lower-region match also runs in the delivery path
  (`recover_typed_draft` in `rs/agentctl/src/submission.rs`): a
  delivery whose screen no composer reader recognises submits a typed
  draft from the region and notes its record recovered, and the chat
  bridge's stale-composer sweep reads the region when no composer
  parses, so an occupied but unparseable composer starts its clock —
  ours is submitted, a foreign draft is backed up and cleared only
  after the stale window. The region path presses Enter; on a busy
  Codex that steers, as Enter always does there. Since #1897 the
  region match also recognises a prompt whose head has scrolled out
  of a narrow pane's visible frame (widths down to about 30 columns)
  from a long exact run of its tail, in the watcher backstop, the
  delivery-path recovery and the in-lock stage wait alike, and the
  Python edition's same-prompt region flush matches it too; foreign
  text, which cannot contain that run of a delivered prompt, still
  gets no key. Since #1905 the match set times a record a pass left
  stranded (`stranded_at`, possibly submitted, or a lost paste) by
  its stranding rather than its typing and, where no proof of arrival
  stands, never evicts it for newer deliveries, and a stranded record
  vouches on the composer-shaped
  path beyond the latest few deliveries — whatever sender typed it,
  as long as the recipient's own queue records it. Since #3441
  backstop-animated-panel the static fingerprint also removes the
  ◆/◇/◈ markers Muse's terminals panel animates through below the
  editor, in the watcher and in both editions' inline stage waits, so
  a panel of old monitors can't keep resetting the poll run under a
  paste that isn't moving; a stranded candidate with no numeric
  `confirmed_at` and no `draft_recovered_at` doesn't expire with the
  ordinary lookback (confirmed work keeps its `possibly_submitted`
  flag, so it keeps the lookback and cap), the watcher stamps its own
  rescue recovered on that prompt's own evidence before accepting a
  newer match (a blank screen isn't evidence), and Python's region
  match no longer counts the panel and
  footer below the bottom rule as content after a paste.

This is the row the owner did not know diverged: the backstop grew up
Claude-first, reached Muse in #1546, and an unrecognised TUI still gets
a report instead of a rescue.

### Second Enter after delivery

One extra Enter about 1 s after every TUI typing attempt, on every outcome
(verified, unverified, stranded, paste-not-observed), before the pane lock
is released (#1691 agentctl-second-enter; `second_enter` in
`rs/agentctl/src/submission.rs`, mirrored in `py/agentctl/submission.py`).
It presses only on an empty composer or when the whole composer is our
own staged text or post-type placeholder, braille decoration aside
(#3089: our text inside a longer draft, or words beside a chip, are
merged text), skips approval/permission/picker/dialog screens
and foreign drafts (`second_enter_skipped` on the queue record), and a
flush is receipted as `submitted by second_enter` with `second_enter_at`
stamped. Bare Enter on an empty composer was verified harmless live for
Claude Code, Codex and Muse. Opt out: `AGENTCTL_SECOND_ENTER=0`. Unknown
TUI gets none (no composer model); headless has no composer. Muse, which
never runs `submit_verified`, gets the matching delayed re-check instead
(#1732): after a verified steer, if its editor again holds exactly the
prompt just sent, one Enter (`recheck_muse_submitted` in
`rs/agentctl/src/subagents.rs`); foreign text and approval dialogs are
left alone, and the verified outcome stands.

### Composer / draft detection

Verified idle Claude and Codex delivery clears a composer holding only
terminal query answers (#3086). Muse and unknown TUIs do not yet.

Reading the composer's current text — to refuse appending to a person's
draft, and to feed the backstop above.

- **Claude Code**: supported (`composer_view` in
  `rs/agentctl/src/harness/claude.rs`, including the unframed tall-draft
  fallback).
- **Codex**: supported (`rs/agentctl/src/harness/codex.rs`). The
  composer ends at its own blank boundary: 0.164's boxed single status
  row and 0.169's two-row footer (status row parsed by shape, then the
  hint row) are footer, never draft text. Rows under the composer that
  no rule classifies read as composer-unknown beneath a
  placeholder-only composer (never a draft that refuses a send), and
  as the draft's own paragraphs beneath a composer holding real text
  (#1553, landed 8a0d30a5). Inside the composer the reader judges the
  drawn rows and fails closed (#3089 codex-spinner-drain, both
  editions): only a known placeholder or a long fragment of one, braille
  decoration and whitespace read as empty, so faint foreign text, an
  unknown spinner and a placeholder with words beside it are draft text
  that refuses typing, idle and every key path that cannot attribute
  the whole composer. Queued inputs above a known empty composer still
  read as working with a queue, never idle.
- **Muse**: supported, outside the adapter — the editor reader in
  `rs/agentctl/src/client.rs` (`muse_verified_process_editor_rows` and
  friends), used by delivery, status, and the sweep. Its placeholder
  hints (one versioned table, both editions) read as an empty composer
  whole, wrapped, edge- or ellipsis-truncated, as a long bare prefix
  captured mid-draw, or word-clipped at a narrow frame's inner edge
  (#1773, #1888 agentctl-muse-placeholder-hint-reads-as-staged, #1902
  agentctl-muse-hint-wordwrap-clip); shorter prefixes and any other
  text still read as a draft. The table carries both image-paste
  sentences, because one Muse chooses between the Ctrl+V wording
  and the clipboard-less one by whether the host has a desktop
  clipboard, so either ghost reads empty (#3412
  agentctl-muse-settings-notice). Rust's ANSI editor read decides
  first where it gets styling, and the ghost's words in default
  intensity stay typed text there; Python and the plain status read
  have no styling to consult.
- **Unknown TUI**: none. There is no composer to read; readiness is
  screen quiet for two seconds with clock digits and spinner glyphs
  masked (`rs/agentctl/src/unknown_harness.rs`,
  `rs/agentctl/src/screen_heuristics.rs`).
- **Headless**: not applicable.

### Busy / idle detection

`agentctl status` and the watcher start from the terminal host's state
and let the screen overrule it where the host's rules cannot see
(`settle_herdr_state`, `rs/agentctl/src/harness/mod.rs`; turn and queue
reading in `rs/agentctl/src/turn_state.rs`; process and transcript
progress in `rs/agentctl/src/work_state.rs` and
`rs/agentctl/src/agent_watch.rs`, #570 agent-progress-monitoring). The Rust
turn scan reads a Codex or Muse queued-input block whole when it ends in the
bottom window, however tall, with the running row above it (#3046
turn-state-state-failures): Codex's two queues standing together and Muse's
`├`/`└` items with wrapped rows are counted and masked by one parser, a Muse
heading alone is one or more like Claude Code's hint, and an old block with
ordinary output under it is not revived. No cell below moves; the Python
edition still has no turn object.

- **Claude Code**: supported — the running row, background shell/agent
  counts in the footer, and the scrolled-up pill are all read
  (`background_work`, `scrolled_below` in
  `rs/agentctl/src/harness/claude.rs`); a scrolled-up view is never
  judged stalled, idle, or finished. Its screen counts background work
  without naming it, so restart keeps its exit dialog as the gate
  (#2838 agentctl-model-failure-idle): `--stop-background-tasks`
  accepts the dialog, and no item names are invented.
- **Codex**: supported — agentctl itself settles an `unknown` host state
  to idle for an empty composer with a recognised footer
  (`settle_herdr_state` in `rs/agentctl/src/harness/codex.rs`), because
  the host's bundled Codex rules never report idle.
- **Muse**: supported — the running row in any of its three glyphs
  overrules the host's report (`muse_verified_pane_status` in
  `rs/agentctl/src/client/muse_editor.rs`, mirrored in Python). Callers
  verify the pinned Muse process around the read, so the screen proof
  decides on its own (#2838 agentctl-model-failure-idle): a headerless
  frame with an empty editor is idle and one holding a draft is staged,
  whatever the host reports, which is how a turn that ended on a model
  failure reads idle while the host still says working. A progress row,
  including one above a queued-input block taller than the progress
  window, is working, and a screen with no composer frame stays working
  in the proof, fail-closed; a disagreeing host report is kept beside
  the derived status. Muse's exact settings notice, printed at an empty
  editor's cursor and wrapped over the bottom rule, is set aside only
  where the live frame proves it, so a finished pane holding that notice
  reads idle instead of working (#3412 agentctl-muse-settings-notice);
  any other editor text stays a draft, and nothing types on the repair
  alone, because Muse repaints only changed cells — a typing baseline
  forces a redraw and pastes only into a clean re-read, in both editions.
  The redraw signals the pinned generation's whole process group, since
  the pin names Muse's launcher and only the TUI under it catches
  SIGWINCH; a real draft survives that redraw wrapped inside the editor.
  Restart uses the same verified status, not the
  raw host report, on the captured record's
  exact pane, with the pane, generation token, and harness bound on
  every poll and an empty agentctl queue required, so a move or a reused
  pane refuses instead of being exited; the Rust gentle shutdown shares
  that exit. The terminals panel is read as named items
  (`background_items` in `rs/agentctl/src/harness/muse.rs`, mirrored by
  `py/agentctl/background_panel.py`): the Rust watcher counts a
  `watching` monitor or a live sub-agent as background work under the
  stall rule and puts only `running` shells through the process-tree
  check, so neither is ever a phantom shell, and restart in both
  editions refuses before `/exit` naming each panel item — an
  unrecognised non-finished row failed closed on, a collapsed `+N`
  row as unnamed — unless `--stop-background-tasks` confirms them
  stale, then records `stopped_background_items` in the report and
  re-arm notice. The Rust journal holds the capture at `exiting`
  before `/exit` is typed. The chat
  `!who` chart shows a staged draft as staged, never idle.
- **Unknown TUI**: partial — quiet screen only; no turn timer, no queue
  block, no transcript.
- **Headless**: supported from the event log instead of a screen
  (`rs/agentctl/src/headless/watch.rs`).

### Interrupt a running turn

- **Claude Code, Codex, Muse**: supported for interactive agents —
  Escape, with guards: nothing is pressed while an approval prompt or a
  composer draft shows, because Escape would answer the one or merge
  the other (`interrupt_with` in `rs/agentctl/src/subagents.rs`). The
  `agentctl send --urgent` path interrupts and submits the queued input
  the same way. Muse additionally steers with Enter, so an urgent Muse
  delivery often needs no interrupt at all.
- **Unknown TUI**: partial — the same Escape path runs, judged by the
  generic screen rules; a turn that does not stop reads as unknown
  rather than interrupted.
- **Headless**: partial — `agentctl interrupt` asks the wrapper
  over its control socket; queued inputs stay queued
  (`rs/agentctl/src/headless/control.rs`). Muse serve gets the exact
  turn the harness reported started, never a queued input, and no
  running turn is a refusal rather than a host-resolved guess; a host
  refusal reaches the caller whole and holds nothing (#3091); no turn
  running refuses on every adapter that takes an interrupt, and
  compaction or another turn's
  completion never ends the tracked turn. Claude Code's control
  request and the exec relay name no turn. Codex has no interrupt
  request to send, because one `codex exec` is the turn, so its relay
  ends the running exec process group with SIGTERM and refuses when
  none is running (#1233 headless-codex). Antigravity is the exception:
  its stream has no interrupt command, so the wrapper refuses before it
  holds or queues anything. The `interrupt` command
  itself is headless-only; interactive interrupt rides on `send
  --urgent` and the watcher's auto-deliver policy. Inputs that had
  already started in the interrupted turn are not queued again; see
  the next row.

### Headless delivery, interrupt and cancelled inputs

How a headless agent's wrapper (`rs/agentctl/src/headless/wrapper.rs`)
hands queued inputs to the harness, what an interrupt does to them, and
what `agentctl tail` prints (`rs/agentctl/src/headless/tail.rs`). Claude
Code is the harness observed live here. Muse goes through the same
queue code, with its interrupt, typed failure and busy turn covered
by a scripted MSP peer (#3091); a disposable live drill passed
before the review fold and has not rerun on the folded code. Codex
goes through that queue code too (#1233 headless-codex), covered by a
scripted fake `codex exec`; a live smoke saw a thread start and a
resume repeat it, but no turn complete, so nothing below is live
proof for Codex.

**Two delivery modes.** Each queue item carries `deliver`. Older items
without it count as `now` when their priority is `urgent`.

- `turn-boundary`, the default for `agentctl send`. The item waits until
  the agent is idle, unless a busy urgent head carries it in its bounded
  backlog below. Idle items go to the harness as one combined input:
  owner items first by priority, then peer urgent, watcher urgent, normal
  in queue order, and low (#2834). A raw item whose text starts with `/`
  (owner raw or console input; an attributed `send` starts with its header) or a turnover
  item always goes alone.
- `now`, from `send --urgent` to a headless agent, or the chat bridge's
  `--deliver-while-working`. This applies to every bridged owner message
  when the bridge runs with that option. The item is written into the
  running turn, and Claude Code starts it at the next tool
  boundary (`tail`: `↳ started [ID] mid-turn`). This is **not** an
  interrupt. A tool call that is running keeps running, so its length
  bounds how long a `now` item waits. For a headless agent, `send
  --urgent` only sets `deliver: now`. The Escape-interrupt that its help
  text describes is the interactive path.

Either way, only one input is in flight at a time, and the queue settles
an item when the harness reports that the model started it. Codex
can't take a `now` input into a running turn, since `codex exec` reads
its one prompt and then runs to the end. The wrapper therefore writes
nothing while a turn runs on any adapter that takes no mid-turn input
(Codex, and the Muse exec relay): an input handed to a relay mid-turn
couldn't be recalled, so a tombstone, an expiry, a supersede and a
bare interrupt's hold would all have become no-ops for the whole turn.
The durable queue keeps it until the boundary, where that machinery
still applies and idle selection ranks it as usual. The
acknowledgement deadline doesn't reopen that gate: an acknowledged
turn that hasn't started yet stays unsettled, and delivery waits for
its result, while a relay that never acknowledged the input is ended
and restarted clean.
`/compact` is likewise only a prompt there. Codex exec has no
compaction command and reports no compaction events, so the status row
doesn't offer `compact` for a Codex lane. Antigravity is stricter still
about shape: its results name no caller input, so the wrapper delivers
exactly one queued item per turn, never a combined batch and never
mid-turn, and it binds the native conversation before the first input
can leave. A late acknowledgement or partial timeout therefore ends
the stream rather than risking the next result landing on the wrong
input.

**Urgent rank, child-done, and backlog (#2834), the same wrapper code
for every adapter, though what a scan may hand over still differs:
Antigravity's serial stream takes exactly one queued item per turn, so
the ranking picks that item and no combined backlog ever rides with it.**
Rank comes from existing queue fields in memory; no stored file changes. Owner shape wins first. An exact
watch-agents child-done notice (hashed id, supersede key, and verdict line
agreeing, red included; since #3014 only one an older watcher queued, as a
finish now rides the `agent-watch-` digest at watcher rank) counts as normal and turn-boundary, with its file
and, as the primary item, its `input.queued` event keeping the stored
fields. Other watcher notices are the enumerated producer id-and-text
shapes (`agent-watch-`, status-request, recovery attempt, ladder, draft,
and backstop colon families, and restore watch alerts); `from` proves
nothing, and unknown internal work stays peer. Dead inputs are filed to
`cancelled/` in the scheduling scan, before selection. A busy urgent
`now` head, owner, peer, then watcher in queue order inside a rank,
carries bounded live backlog in one combined input, head first for reading
and size: other batchable urgents past a fresh special item, then owner,
normal, and low work before the first live special item, stopping at the
first size non-fit with the tail pending. A special item always goes
alone; there is no older-urgent barrier, and the older-item barrier binds
only the no-urgent-head normal and low loop. A head that dies in the
delivery race writes nothing from its group and the wrapper rescans. The
#2590 fairness backstop keeps its counters and counts effective priority,
so an aged child-done notice can be the released normal, an owner urgent
input in the special hold goes strictly alone, and low inputs and urgent
specials have no fairness bound. Idle selection is preserved, owner first
with the batchable delivery-order prefix. Interactive, unknown-TUI, and
cloud delivery gain no such rank or backlog here.

**What an interrupt does.** The triggers are `agentctl interrupt NAME`,
or `/interrupt` in a console that offers one. An Antigravity console
doesn't: its banner and `/help` omit the command, a typed `/interrupt`
line is refused in place (any message stays in the editor), and Ctrl-C
interrupts nothing there.

- The wrapper sends Claude Code a `control_request` of subtype
  `interrupt` and kills nothing itself. Claude Code stops the running
  tool call and ends the turn (observed with 2.1.319: a 463 s turn ended
  about a second after the request). `tail` prints `!! interrupt requested`,
  then `turn N interrupted · ...` (subtype `error_during_execution`
  while an interrupt was requested). The same subtype without an
  interrupt request prints `turn N error`.
- Codex gets no request, because there's nothing to send one to: the
  relay sends SIGTERM to the running `codex exec` process group, tool
  children included, and SIGKILL after two seconds to whatever's
  left of the group. Group death cancels that kill and leader
  death doesn't, because a leader that obeys SIGTERM while a tool
  child ignores it is the ordinary orphan, and neither the turn
  nor the relay settles while a group it ended still stands. The
  relay ends that group itself when its stdin closes or a signal
  asks it to stop — waiting out an exec caught mid-spawn, bringing
  every ending group inside the signal's budget, and well inside
  the five seconds the wrapper gives the relay — with a
  parent-death SIGKILL on the exec
  as the backstop: a fresh exec's argv names no thread for the writer
  census, and it mustn't outlive the relay that started it. With no
  exec running, the interrupt is a refusal, as it is on every adapter that takes one. A tool call the
  exec had started doesn't get to finish or report, which is blunter
  than Claude Code's control request and worth knowing before using it
  on a lane that's mid-write.
- Antigravity refuses the interrupt by name, because its print-mode
  stream carries no interrupt command; stopping the lane is the route.
- A bare interrupt the harness accepted holds all delivery for 30 s,
  or until the next console line, so the owner can type what comes
  next. `/interrupt MSG` queues MSG as the next turn instead, but
  delivery waits for the harness's answer (#3091): a refusal cancels
  MSG untyped and holds nothing, and silence releases it as unknown
  at the caller's deadline (#3045).
- Items still in the queue are untouched and run next, in their usual
  order.

**The cancelled lines in `tail`**, from `input.cancelled` events:

| Line | Meaning | What happens to the item |
| --- | --- | --- |
| `↳ cancelled [ID] before the model saw it; returned to the queue` | the harness dropped the input before the model started it, usually because the turn it was written into was interrupted | moved back to its queue lane as pending, every member of a combined input with it; offered again 2 s later |
| `↳ cancelled [ID] after the model saw it` | the input had started (it is in the model's context) and its turn was then interrupted | stays processed and is **not** delivered again. The model has the text in its history, but no turn answers it unless a later input asks |
| `↳ cancelled [] after the model saw it` | the same, for an input this wrapper generation did not write (for example one recovered after a wrapper restart), so it has no queue ID | as above |

A queue item set aside before delivery (its `--ttl` expired, a newer
item with the same `--supersede-key` replaced it, or a tombstone
cancelled it) produces no `tail` line. It sits in the queue's
`cancelled/` directory with its reason, `expired`, `superseded` or
`cancelled` (`rs/agent-queue/src/queue.rs`).

**Cancelling a queued prompt (#1312 headless-cancel-queue), Rust
only.** `agentctl adv delivery cancel` is Rust's verb alone; Python has
neither cancel nor the failed acknowledgement, though it honours a release
stamp or a cancelled copy and refuses a queue with a tombstone still
waiting, though a spent one — only processed, cancelled or ordinary
failed copies left standing — blocks nothing there, and the next drain
that reaches the sweep removes it. Python doesn't settle a
failed-barrier tombstone, either, and agentctl's own internal items
queue there beside a waiting one while the drain still refuses. A revive
carry copies a tombstone only when the new queue still gives it work or
neither queue has seen its identifier, so it no longer manufactures the
spent one that used to wedge every Python send and drain. Tombstones
and failure sidecars copy as their exact bytes in both editions, so a
torn or deeply nested one doesn't crash the carry, while the prompts
go through the queue reader itself, their order included: a FIFO in
any lane can't block a Python carry under the delivery lock, a
symlink to a document outside the queue doesn't carry in, and a
failed, in-flight or cancelled document the reader won't read stays
in the archive. A pending FIFO drops in Python where Rust's raw copy
of an unreadable pending prompt hangs on it, and a sidecar copied raw
that isn't UTF-8 doesn't count in either edition's status. The
archived-queue sweep skips what the queue reader won't read, in flight
included, guards the notice row for a field the reader accepted, and
keeps a row only where its filing succeeded, rather than raising
after the archive has been published; a directory planted at a
destination costs its own item, and a sidecar that can't be written
doesn't unfile the item beside it. In Python the publication
is the line, so a directory fsync that fails after the
replace, or a source that can't be unlinked from a read-only lane,
keeps its row, since the item is filed and nothing sweeps the
archive again on its own; Rust rewrites the source in place first,
so a read-only lane fails there before anything moves. Both
editions let the notice that follows fail: a file, a directory or
a read-only directory in the way of `.stranded-notices` or the
coordinator's inbox, or a coordinator name that resolves to no
one directory, loses the notice rather than the archive. Interactive
agents of every harness and headless agents use the same queue
message ID and tombstone (`cancel_message` in
`rs/agentctl/src/subagents.rs`, `cancel` in
`rs/agent-queue/src/queue.rs`); cloud, turn-runner and unknown
adapters keep their refusals. The wrapper queue code is
adapter-independent, so every headless harness gains the same
behaviour and no per-harness branch. A headless cancel needs no live
wrapper: a waiting item is normally `set_aside` at once, and a
`pending` item is filed at the next scheduling scan. That outcome
usually means the lock was held, but a raw slash command typing may
already have reached stays even with the lock free and files
`possibly_submitted`. Headless `inflight` may already be written to
the harness and cannot be recalled. The tombstone sets it aside when
the wrapper's delivery check still lies ahead, when the item returns
to its lane, or when wrapper-start recovery finds stamps proving no
write began. A written item whose delivery is ambiguous, and an
untracked item, quarantine as `possibly_submitted`; once it starts, a
later cancel is `too_late`, as a processed or ordinary failed prompt is.
A failed or archived barrier isn't too late, though, in a pane queue or a
wrapper queue either. Cancel returns `set_aside` and the copy stays in
`failed/` or its `failed-archive-*/` directory with
`delivery_order_released_at` and `delivery_order_release_reason`, its
receipt still failed, and a holding filing is released beside any other
copy — an archived barrier beside the `processed/` copy an older resend
reclassified included, while a released filing beside a processed copy
holds nothing and stays `too_late`. A pending or in-flight copy beside the
filing keeps its tombstone, since the tombstone is what stops that copy,
and the filing still takes the release. A contended cancel answers
`pending` and leaves a tombstone the gate honours at once, which the next
Rust pane drain or wrapper scan moves onto every failed copy, stamping the
work queued by the tombstone's time, before removing it unless a live copy
still needs it. `queue retire --dry-run` judges a named failed barrier the
same way, `would_retire` where the real run retires it. A cancel reason
keeps at most 2,400 bytes on the tombstone, the release stamp and the
set-aside detail alike, truncated with a marker on a character boundary;
chat retire's longest valid tombstone reason is 2,238 bytes, so the bound
cuts only an operator's unbounded note. Acknowledging a
failure is tidying only and an archived barrier holds exactly as before,
so the ack doesn't release anything — cancel does. Copies an older queue
already holds settle as one prompt in both queue layers, and no cell
diverges here, since this is queue code rather than a screen anyone
reads. The merge can only get more careful, so a paste stamp outranks
a proven non-arrival and the latest release stands with its own
reason, while copies that disagree on the identifier, the text, the
original text, the delivery order, raw-slash provenance or a
`send_kind` both carry refuse by name with nothing written or moved,
as an unreadable duplicate and a copy in a judged set naming a
different id than its file do; a kind only one copy carries wins over
an absent or `null`
one, and a missing `id` leaves the file name in charge. A lone misnamed
pending item, with no other copy or tombstone beside it, isn't such a
set: both editions keep its established drain path and type it under
the document's own id, where a resend and a receipt reading the copies
for a named id error on the mismatch. The claim
judges the set before typing in every column that drains — a pane
drain at the item's turn and again after readiness, attempt count
included, the wrapper in
its scan and again under the lock, batches included. A processed
record with no claim in flight settles the set, a tombstone or a
cancelled copy retires it, and a claim in flight or a decisive filing
holds just that item, with the pane drain's result naming the first
duplicate hold still pending among the prompts it selected rather than
claiming the queue delivered
around it. Both editions rescan those selected paths read-only when a
limit, a deadline or a refusing pane stops the drain first, keeping
the stopping reason first and the hold ahead of the gate; work the
drain wasn't asked to take, a Python start's `stop_after` included,
stays out of its answer. Decisive means any copy in `failed/`, any barrier filing
released or not, or an ordinary archive that's unsafe; a safe
ordinary archive alone doesn't bar a fresh pending copy, which types
without importing filing stamps while the delivery consolidates the
archive away. Rust merges two pending lanes into their canonical
lane and refuses a merged ordering item carrying a deadline, a
supersede key or raw-slash provenance, while Python won't drain
`inbox.v2/` at all, a copy landing there before the claim included.
Recovery judges every copy on the claim's original bytes before any
rewrite, so a torn or disagreeing set refuses with the claim
identical and an unreadable claim beside other copies refuses by
name, while a lone torn claim keeps its raw quarantine. A processed
copy settles the claim against itself; otherwise recovery
consolidates it with `failed/` and every archive, cancelled barrier
included. A never-typed or stranded Rust claim, and a wrapper input
the transcript proves unread, stay for recovery beside a decisive
filing, a processed record or a cancelled copy, and a claim that
does return merges with the copy in its lane. A failed barrier a
processed record answers settles at the start of a pane drain and in
the wrapper scan, target or none, which is what a headless queue
needed, since it runs no proof scan. A confirmed delivery removes
the stale filing, pending and cancelled copies after stamping the
work a settled barrier held, consuming only a tombstone the state
check calls spent. An in-flight copy other than the one settling
refuses a delivery, while the proof scan skips that live claim; a
lone torn filing stays forensic and a lone delivery moves without a
reread. Withdrawal takes every pending copy, and expiry judges
duplicates once per identifier rather than relabelling typed or filed
work expired. Both editions read the one typing-evidence list there,
the `possibly_submitted` flag alone included, so a clear copy beside a
safe archive carrying any typing stamp stays pending instead of ending
"never typed".
There's no requeue verb, and there's no multiple-phase limit in a
resend or a receipt either. The queue crate's single-phase lookup
(`message_artifact`, and `message_state` and `settled_message` over it)
still errors with no paths on several ordinary phases, so agent-teams,
which asks that lookup, still meets it; a caller answering duplicates
reads the copies itself. In a resend, both editions read every copy and answer a claim in
flight, a processed record, a decisive filing, a cancelled copy and
only then pending, where Rust used to refuse several phases outright
and Python took whichever sorted first. Ordinary archives alone stay
acknowledged for a resend, while a receipt still answers them failed
and acknowledged, a safe archive beside pending reads pending, and
an unsafe one reads failed. A same-id resend rechecks the merged
filing, so an archive's stamps decide beside a blocked `failed/`
copy, proof moves the whole set, a requeue on proven non-arrival
heals a held pending copy into the one pending prompt, and only a
claim, a processed record or a cancelled copy refuses that requeue
by name. A processed record beside a holding archive needs no
transcript look, and agentctl's own internal work counts any filing,
a safe archive included.
The scan judges every copy before it rewrites anything and lets a failed
settlement reach the drain. Transcript proof reclassifies the filing
delivered, only proven non-arrival requeues, and reached or unproven
work stays failed. An
attempt-bound filing never qualifies for the requeue in code, in the
recheck and again in the requeue itself, since an earlier attempt may have
typed what the latest look can't see; a never-typed filing at the same
count isn't one. A headless lane has no
same-id failed recheck or requeue path at all, which leaves the Rust cancel
as its guaranteed escape, and quarantine isn't an ending there either:
recovery changes an in-flight barrier to failed and the queue stays held
until a cancel or a valid release, a different pending sequence 0
still going before a failed sequence 1 and a pending copy of the
filing itself held with it. An incomplete revive or rename journal doesn't
fence the verb in any column: a published revive and a moved rename take
no lifecycle lock, every other state only tries the locks and re-reads
under them, a busy lock defers the cancel with the cancel's own rerun as
the fix, and between archive and publication there's no readable live
record, so the verb refuses by name and recreates no directory, queue or
tombstone. An invalid journal anywhere in the registry refuses outright,
and a switch or replace journal alone fences no cancel.

### Approvals relay to chat

- **Claude Code, Codex, Muse, Unknown (interactive)**: none. agentctl
  detects that a pane waits at an approval, permission, or trust prompt
  and reports it — the watcher as a blocked episode, `agentctl status`
  as blocked. No TUI approval is posted to chat and none is answered
  from chat. Since #2421 the watcher refuses the prompts it recognises
  (next row), so nobody needs to answer them; an approval is still only
  ever given in the pane by a person.
- **Headless (Claude Code)**: supported, when asked for. By default
  (#2421) nobody is asked: the agent's approval timeout is 0 and the
  prompt is denied by policy after a 3 s grace (see the next row), so
  the bridge posts nothing. With `approval_timeout_s` (10 to 86400) on
  the profile or registry, or `run-headless --approval-timeout`, the
  wrapper holds the prompt, logs `approval.requested`, a bridge serving
  the agent posts it to the chat channel, and the owner answers
  `approve ID` / `deny ID` there or `agentctl approve|deny` at a
  terminal (#671 headless-approval-surface;
  `rs/agentctl/src/headless/approval.rs`,
  `rs/agentctl/src/chat_service.rs`). An unanswered prompt is denied
  when its timeout ends.
- **Headless (Codex)**: none, and asking for it is refused by name
  rather than left to hang (#1233 headless-codex). `codex exec` reports
  no approval prompt the wrapper could hold, so a lane must carry its
  bypass flag, and a nonzero approval timeout — from the profile, the
  registry or `--approval-timeout` — refuses at `start` and again at
  `run-headless`, naming which of the three set it. The capability
  declaration says `approvals: false`, and the status row offers no
  `approvals`, `approve` or `deny` for a Codex lane, because a command
  that can only ever refuse is worse than an absent one. Pi is the
  neighbouring case and it differs: Pi asks nothing before tool calls
  and its extension dialogs are cancelled, while Codex simply has no
  surface here.

### Permission prompts refused, never approved (#2421)

An agent at a permission or approval prompt waits until a person acts
(owner, 2026-11-27: "just deny is better than freeze forever"). agentctl
refuses the prompts it can recognise exactly and never selects an
approving option (#2421 agentctl-asks-never-block). Interactive panes go
through `watch-agents`: the full pass and the quick check run
`sweep_permission_denials` (`rs/agentctl/src/agent_watch.rs`) on each
screen; a harness recogniser (`permission_denial` in
`rs/agentctl/src/harness_tui/`) must accept the prompt; once the same
prompt has shown for `permission_deny_after_s` (profile, then registry,
default 60), `tui_prompts::deny` moves the cursor one verified step at a
time onto the one option `deny_label` reads as a refusal (an exact list of
known refusal labels), and only while the label read from the row under the
cursor is that refusal sends the submit key, which is Esc: Esc is itself the
refusal on every recognised dialog, so a dialog that replaced this one in
the instant before the key is refused too, never approved (with no dialog
up any more, Esc interrupts a running turn: the accepted cost). It then
checks the prompt left. Before every key it re-proves the recipient and
that the pane is at its bottom (a pane scrolled back, or one whose scroll
position is unknown, gets no key). The agent is queued a note (what was
refused, nothing ran, carry on or end with the configured blocked word)
and its manager one
FYI line. `permission_prompts: "report"` (profile or registry) keeps
report-only, and so does a policy that cannot be read and an adopted
foreign pane or a record with no pane (agentctl never types into those):
such a prompt is paged at once, as before; a record naming a profile that
profiles.json no longer has is report-only too. A refusal that could not act
(scrolled pane, changed prompt, keys failed), or whose own read found no
prompt while the watcher still sees it, counts as an attempt; two attempts
hand the prompt back to the `approval-prompt` notice, the coordinator page
and, for a hook confirmation, the owner alarm.

- **Claude Code**: supported — hook confirmations (`Hook ... requires
  confirmation`), built-in safety checks (a dangerous-operation warning)
  and permission-rule or `Bash command` confirmations. Strict form
  (`permission_denial` in `harness_tui/claude.rs`, separate from the
  looser `classify`): the menu is the contiguous run of option rows right
  under the last `Do you want to proceed?`, numbered exactly 1..n with
  one cursor, followed only by footer hints, so it is the live bottom of
  the screen and no text above the proceed line (a command preview) is
  ever an option; the permission context must sit in the dialog box (from
  the last solid rule, at most 20 rows above); no question-form marks; a
  `Yes` option and exactly one refusal (`No`, or the plain `No` when
  `No, and tell Claude what to do differently` also shows). The folder
  trust dialog (`No, exit` would quit the harness) and question forms
  are not recognised.
  The blocked-pane phrase scan (the typing gate, `send --urgent`, the
  readiness signature and the watcher's approval-prompt episode) reads no
  phrase in or above Claude Code's input box when one is drawn: two rules
  (the top one may carry a label) around a first row that opens with the
  prompt marker and is not a picker's numbered options (a lone numbered
  first row is a draft that starts like a list). A dialog or picker takes
  the box's place, so reply prose, a quoted file or the changed-files rows a
  tool result draws above the box are never a prompt (#3474
  false-approval-prompt); the rows below the box are still read. The same
  proof scopes the folder-trust screen the launch and send guards look for
  (`trust_prompt_with_refusal`), so a trust file quoted above an idle box
  no longer holds the pane, and the auto-interrupt's dialog-hint guard
  (`interactive_prompt`). The unframed composer reading is no proof, since it
  takes a user turn echoed above a dialog's top rule for a box.
- **Codex**: none (report only) — Codex lanes run with approvals off
  (`--dangerously-bypass-approvals-and-sandbox`) and no Codex approval
  screen is recorded here, so none is answered; the watcher reports one
  if it ever shows.
  The phrase scan is unchanged by #3474: Codex draws no ruled input box and
  puts a banner directly above its composer, so a drawn composer proves no
  dialog is absent, and a Codex reply that says an approval phrase in the
  bottom twelve rows is still read as a prompt. That is the open residual.
- **Muse**: partial — the command approval form (`Would you like to
  run the following command?`; refusal `Abort the entire command (esc)`,
  submitted with Esc) is refused. Its menu is the last contiguous run of
  option rows under the heading, numbered 1..n with one cursor, followed
  only by Muse's hints, its closing rule and its status line, and the
  editor must be absent, so rows quoted in a command or in an idle lane's
  transcript are never a prompt. The peer-approval dialog (#974) stays
  reported only, and only for a Muse, unknown or unnamed pane (#2436),
  with no editor drawn and the same live-bottom shape: its own numbered
  choice rows under the heading, then only Muse's hints and closing
  rule, its known terminals panel (`main · ` header and tree rows) when
  one shows, and its status line, so another harness quoting it, or a
  capture above an idle editor, is never a prompt. The panel is allowed
  for the peer dialog only: no capture shows the command form over one,
  and recognising that form sends a key. No key is known that refuses
  the peer dialog without a race (its Esc meaning is unverified, and
  Enter on a dialog that replaced it in the instant before the key could
  allow a peer).
  The phrase scan reads no phrase in or above Muse's verified editor, drawn idle or busy
  (#3474 false-approval-prompt), the proof the peer dialog already uses: the
  command form and the peer dialog stand where the editor would, so a last
  reply that says an approval phrase is transcript, and the pane stays
  reachable. Muse's known terminals panel under the editor (its `main · ` header and
  tree rows, text the agent wrote) is set aside; the status line and any other
  row below the editor are still read.
  The plugin-hooks trust dialog keeps its own policy (Trust dialogs
  row).
- **Unknown TUI**: none — no recogniser, so nothing is answered. Its phrase scans take either proof, a verified Muse editor or a framed Claude Code input box (#3474), since the pane does not say which it is: the generic menu detector behind its status, its typing and Enter guards and the watcher's approval episode reads a phrase only in the rows under a proved box, while its numbered-menu and yes/no readings are unchanged.
- **Headless (Claude Code)**: supported — `approval_timeout_s` 0, the
  built-in default (profile, then registry; `run-headless
  --approval-timeout` wins), denies every prompt by policy after
  `POLICY_GRACE` (3 s, for the host's own permission hooks), logging
  `approval.requested` (marked `policy: deny-at-once`, which no bridge
  posts and `tail` shows as asking nobody; an `approve` sent in the grace
  is refused) and `approval.decided` with `by: policy`; the
  model reads `policy_denial_message` (nothing ran, why it asked, what to
  do instead) (`rs/agentctl/src/headless/wrapper.rs`,
  `rs/agentctl/src/headless/approval.rs`,
  `rs/agentctl/src/subagents/headless.rs`).
- **Headless (Muse serve)**: supported, and it does ask unless its bypass
  became `allowAll` on the wire (Permission bypass at launch); an
  `onRequest` or `promptUnmatched` session sends `approval/request` and
  the wrapper decides it the same way. The answer picks one of the choices
  the host offered (#3473): `denied` where that exists, otherwise `abort`,
  which is what an ordinary shell prompt offers for Reject, and never a
  policy amendment or a timeout. Feedback rides only on a choice with
  `acceptsFeedback`, and where the reject choice takes none the wrapper
  queues a tool-failure note for the next turn boundary; a denial the
  wrapper made itself names who asked and who refused — the harness's
  automated reviewer or the harness itself, and then the deny-at-once
  policy, or the no-approvals session for an unasked prompt from an
  `allowAll` or approvals-off session — while an owner or timeout denial
  names who answered, or that no answer came, and doesn't name the source
  (#3473); a held prompt's presentation receipt echoes the request id with
  its JSON type intact, and the decide carries the wrapper's own
  `agentctl-approval-…` id, so the log holds `approval.confirmed` or an
  `approval_decide_refused` error rather than mistaking the reply for an
  unknown input's cancellation. A prompt offering nothing that carries the
  decision gets no line at all: the wrapper logs
  `approval_answer_unbuildable` once; a prompt the wrapper asked for stays
  held for an update and an owner who tries gets told, while an unasked one
  leaves the call to the self-heal ladder. `muse exec` has no
  approval wire and decides alone.
- **Headless (Codex)**: nothing to refuse, because the launch settles
  it first. The bypass flag is required at `start` and at every wrapper
  launch or relaunch, and the arguments that would turn approvals or a
  sandbox back on — `-a`/`--ask-for-approval`, `-s`/`--sandbox`,
  `--approve-for-me`, and an `approval_policy` config override — are
  refused by name instead of being passed through for `codex exec` to
  judge. Don't read that as confinement: the bypass disables Codex's
  own sandbox too, so a Codex lane's boundary is its slot or nothing.

### A stuck headless turn recovers itself (#3473)

No installed harness exposes a native wall-clock turn timeout or approval
timeout, so agentctl can't delegate this, and there's no maximum turn length
here either, because a long gate is legitimate work. `watch-agents` bounds
progress instead, in Rust only, over its ordinary lanes and the designated
coordinator that episodes skip
(`rs/agentctl/src/agent_watch/selfheal.rs`). Progress is an event-log turn,
message, tool or approval event, a tool counter that moved, or a declared
progress metric that moved. A turn that stands still across rechecks, with
owner work waiting past `--owner-stuck-minutes`, escalates one step at a time
with a cooldown between steps: a notice past the stuck agent, an interrupt of
that exact turn with a note queued first, a wrapper restart that keeps the
session and the queue, and a replacement coordinator only when four rechecks,
both earlier steps and a `--self-heal-replace-profile` can all be named. Workers
get `--self-heal-minutes` (300) and the coordinator
`--self-heal-coordinator-minutes` (60), while a denied approval whose call
never completed, that call the only one open and no tool running, starts the
same ladder after `--self-heal-denied-minutes` (5) whatever waits behind it,
with the note telling the next turn not to retry the refused call. Every step
lands in `self-heal.jsonl` beside the watcher state, an exhausted episode
waits six hours, `--no-self-heal NAME` opts an agent out, and `0` turns the
sweep off. Notices and the bridge-down alarm name the exact
`systemctl --user restart …` command unit discovery found, or say plainly that
no unit names it.

- **Claude Code, Muse, Pi (headless)**: supported. The sweep reads the
  wrapper's typed event log, which every adapter writes, and each step
  rechecks the exact turn and its last progress under the lifecycle lock. A
  Muse interrupt names the turn the harness reported started; Claude's
  control request and Pi's abort have no turn name to give, so the recheck is
  what keeps them off a successor.
- **Headless (Codex, and the exec relays)**: partial, for a reason worth
  knowing before you rely on it. Their wrapper writes the same log and a
  silent turn qualifies the same way, but a relay takes no mid-turn input and
  its interrupt ends the turn's process group, so the interrupt step is
  blunter than a harness that answers a control request. Codex also takes no
  approvals, so the denied fast path can't arise for it.
- **Interactive panes, unknown TUIs, cloud**: none here. A pane keeps the
  screen-based auto-interrupt and recovery ladder it already had, and this
  sweep never types into one. Nothing the watcher can't know qualifies in any
  column: an unreadable log, an unsamplable harness, work in a scope it can't
  name, an approval waiting for a person, a coordinator with any call open (it may be waiting on internal subagents), or a worker call with no local process to judge. A denied call with a sibling open stays out of the fast path, though the silent bound can still reach a worker whose local counters stand still.

### Forms / questions (`prompts`, `answer`)

`agentctl adv delivery prompts` inspects a blocking question and `agentctl adv delivery answer`
answers a recognised form, per harness in
`rs/agentctl/src/harness_tui/`.

- **Claude Code**: supported — single-question selection forms, option
  answers only; free-text forms are refused
  (`rs/agentctl/src/harness_tui/claude.rs`). The post-restore "Teach
  auto mode about your environment?" dialog is recognised strictly
  (#3012 revive-auto-mode-dialog, both editions), and team verify —
  Rust only, as team verify itself is — dismisses it with its exact
  `Not now` label pinned on a re-read; plain revive/restore without
  verify does not yet clear it. The folder-trust dialog is likewise
  recognised strictly (#3088 claude-folder-trust-answer, both
  editions), so `prompts` names it and a caller may choose an
  option with `answer --option N`; nothing automatic chooses one
  (Trust dialogs row).
- **Codex**: supported — question forms including free text through the
  "None of the above" option, plus the rate-limit model-switch form
  (`rs/agentctl/src/harness_tui/codex.rs`). The Replace-goal picker is
  recognised by strict recorded text (#1939; `CodexReplacement` in
  `rs/agentctl/src/goal_command.rs`), so `prompts` names it with both
  options and `answer --option 1|2` can choose either, including the
  narrow-pane drawing whose option descriptions wrap, are cut or are
  dropped, with the goal status on a row of its own (#3180
  codex-goal-pending-retype, both editions); a near miss, and a quoted
  picker above a live composer, stay an unanswerable menu. Nothing auto-answers it from here: only
  a goal delivery flow may confirm its own offered goal (see Goal
  commands).
- **Muse**: none — Muse forms are classified so status can say
  blocked, but `answer_plan` always refuses: "Muse forms are not
  answered by agentctl; answer them in the pane"
  (`rs/agentctl/src/harness_tui/muse.rs`, offered only to follow-up
  delivery, never to `prompts`/`answer`).
- **Unknown TUI**: none — no classifier exists, so `prompts` and
  `answer` have nothing to read.

### Trust dialogs

The folder/workspace trust screen each harness shows on first launch in
a new directory (`trust_prompt` in `rs/agentctl/src/harness/mod.rs`). A
managed send checks for it before typing into an idle pane.

- **Claude Code**: supported for detection and for an explicitly
  requested answer, never for trusting a folder on agentctl's own
  (`rs/agentctl/src/harness/claude.rs`,
  `rs/agentctl/src/harness_tui/claude.rs`; #3088
  claude-folder-trust-answer, both editions). The looser recogniser
  still stops a root-relay or tmux launch and any checked pane
  Herdr reports idle, each by name; a native launch Herdr
  times out on now names the dialog and its remedy too, instead of
  quoting screen rows alone (`startup_observation` in
  `rs/agentctl/src/client.rs`, `_startup_observation` in
  `py/agentctl/client.py`). The exact form — its question starting
  its own row, exactly `1. Yes, I trust this folder` and
  `2. No, exit` on neighbouring rows with one cursor, plain
  explanation rows only between them, and a selection footer last
  — is a blocking question, so `agentctl adv delivery prompts` names it and
  `agentctl adv delivery answer --option N` submits the caller's option once
  through the guarded answer flow, whose recipient checks pin the
  recorded pane and working directory. Anything less exact keeps
  the classification it had, including a dialog quoted above a
  live composer, and the watcher's permission refusal (#2421)
  still does not accept it. There is no pre-trust: agentctl knows
  no session-only Claude trust argument and no supported writer
  for Claude's persisted trust, and it never edits a harness's
  files; whether a profile setting may answer the dialog
  automatically, and on which launches, is the open remainder of
  #3088. A record whose recipient proofs do not hold — a native
  timeout that left no Herdr name, or a session the pane does not
  report — still refuses `prompts` and `answer` before any key,
  so that pane is answered in person.
- **Codex**: supported (`rs/agentctl/src/harness/codex.rs`). Headless
  Codex shows no dialog and gets no trust from agentctl: `--trust` and
  `--dangerously-bypass-hook-trust` are refused by name, and agentctl
  never adds a trust argument of its own, so Codex may ignore an
  untrusted project's config and hooks. A lane that quietly ran
  without its project hooks is the cost of that, and it's the better
  cost — trusting a directory is the owner's call, not a launcher's.
- **Muse**: partial — Muse's trust phrases are in the cross-harness
  approval table the watcher scans, so a Muse trust prompt is reported,
  but the Muse adapter has no `trust_prompt` check of its own, so the
  managed-send guard does not name it. Muse 1.4.24's plugin-hooks trust
  dialog ("Review plugin hooks") is recognised as its own startup state
  (#1893 agentctl-launch-failed-but-live): launch readiness waits while
  it shows and names it (`waiting: hooks trust`) instead of timing out
  as a missing idle composer, and status reports the same
  (`muse_hooks_trust_prompt` in `rs/agentctl/src/client.rs`,
  `py/agentctl/client.py`). Since #1932 the exact dialog (title, the
  one hook-count line between the title and the options since #1949
  hooks-dialog-require-count-line, and all three option texts,
  `muse_hooks_trust_dialog`) is also answered
  automatically: a launch (`start`, `revive`, `restart`, `restore`,
  including a revive candidate already parked at it) and the watchers
  (`watch-agents`, `watch`, in Muse panes only since #3159
  hooks-trust-pane-only: a headless, cloud or turn-runner record has no
  pane to answer in and the sweep passes over it silently) select an
  option explicitly and confirm,
  verify the dialog is gone, and log the decision with its source. The
  answer is the `muse_hooks_trust` setting in `.agentctl/profiles.json`
  — per-profile `profiles.<name>.muse_hooks_trust`, then the top-level
  registry default, then the built-in `decline` ("Continue without
  trusting", option 3); `trust` ("Trust all and continue", option 2)
  is sent only when a setting explicitly says so, and an invalid value
  refuses at load. Near-miss dialogs are never answered. Since #1972
  a launch under `trust` first pre-trusts the hooks: before the harness
  starts, agentctl runs the launch's own `muse plugins list` /
  `inspect` and approves each hook Muse reports as new or changed
  by its exact stable capability id through `muse plugins approve`
  (Muse's supported writer for its persisted, hash-pinned trust
  store; agentctl never edits Muse's files, and never uses the
  blanket plugin approval, which would also trust skill invocation
  preapprovals). Each approval is counted only when Muse confirms
  the inspected definition hash, every approval and failure is
  logged, a failure never blocks the launch, and a hook changed
  after approval prompts again and is answered by the dialog path
  above.
- **Unknown TUI**: none.

### Headless mode itself

`agentctl start --mode headless` in the Rust edition runs five harnesses:
the adapters registered in `rs/agentctl/src/headless/adapter.rs` — Claude
Code over stream-json (#565 headless-coordinator), Codex over `codex
exec --json` per turn (#1233 headless-codex), Muse over `muse
serve` (MSP over stdio; `muse exec --json` per turn is the explicit
fallback transport), Pi over its RPC mode, and Antigravity over print-mode
stream-json, all under the same wrapper,
so the queue, the event log, `tail`, `console`, `status`, cancel, revive
and restore are one implementation rather than five. Interrupt and
approvals aren't in that list, because Antigravity has no interrupt
surface and Codex, Antigravity and Pi have no approval surface to share.
A headless lane takes a wrkslots slot as well (#3328), and it revives in
place when its wrapper is dead; see the headless slot box row below. Console-viewer
healing (#2791 agentctl-headless-viewer-heal) is likewise
harness-neutral terminal mechanics for the headless record class: the
Rust watch proves and recreates a running record's dead viewer and
Rust `repair` does one at once, while the Python edition refuses that
record class by name; it changes no per-harness cell.

Codex's transport is worth its own paragraph, since the issue suggested
the other one. The adapter (`rs/agentctl/src/headless/codex.rs`, with the
hidden `headless-codex-exec-relay`) runs one `codex exec --json` per
turn, writes the prompt to its stdin, and resumes with `codex exec
resume <thread>` once Codex has named a thread. That follows the Muse
exec relay, which is the smallest transport that has already survived
the wrapper's queue, recovery and slot rules. `codex app-server` wasn't
chosen: a persistent JSON-RPC server would buy steering and approvals,
but it would also bring a second lifecycle, a second crash story and a
protocol agentctl knows only from goals. App-server therefore stays
goals-only, and the costs of exec are named in their own rows — no
steering, no approvals, no compaction command, an interrupt that's a
signal. What exec does report, the adapter translates faithfully:
`agent_message` items become the agent's text, `command_execution`,
`file_change`, `mcp_tool_call` and `web_search` items become tool
events, usage is normalised so cached input isn't counted twice, and
`turn.failed` ends the turn as failed with the harness's own message
rather than as a bare error. An `error` event settles nothing on its
own, because Codex repeats reconnect errors before `turn.failed`; it
only names the reason when the process then ends saying nothing else.
The relay probes `codex --version` once and init names that running
version, so a drift from the tested build warns once a launch.

What isn't proved, plainly: nobody has seen a live Codex turn complete
under the wrapper, and nobody has run one in a slot. The smoke on
2026-12-21 (codex-cli 0.178.0, a scratch directory) got
`thread.started` and `turn.started` from a fresh exec, and a resume
repeated the same `thread.started`, but the gateway never answered
within 120 s or 180 s; both runs ended on a timeout SIGTERM, and the
rollout shows `task_started` and `turn_aborted` with no `user_message`.
So thread identity and resume spelling have live evidence, while tool
events, usage, a failed turn, recovery from a rollout and the slot box
rest on the scripted fake. That's why the Codex cell says partial while
the generic rows say supported, and why #1233 headless-codex stays open
for the live turn, as #3128 agentctl-pi-headless does for Pi's.

Two lifecycle commands refuse Codex by name. Takeover and handback have
no Codex form, because the holder runs Claude Code (that row below), and
turnover refuses because its journal names a new session the caller
chose, which Codex won't accept: Codex mints its own thread, so a
journal that named one in advance would be describing a conversation
that doesn't exist. The Python edition's headless workers are
a different mechanism, its Codex included; see
[The Python edition](#the-python-edition).

Antigravity headless uses one persistent stream with one queued input per turn.
The wrapper records the server-assigned conversation ID before releasing
inputs and passes that ID to the next process on restart. `turnover` creates
a new conversation and sends the handoff first. A start with a pre-existing
conversation, a detached wrapper, interruption, managed permission prompts
and compaction are unsupported. The launch requires Antigravity's existing
noninteractive permission policy. When a restart cannot prove whether an
in-flight input reached the model, the wrapper quarantines it for review.
Because its results are positional, delivery never batches and never writes
mid-turn, and an unacknowledged input, a partial timeout or another
protocol failure ends the stream before the next input leaves the queue;
successful turn counts deduplicate repeats without having to be
consecutive, and a failed count can't fence a later success. The status
row offers no interrupt, approval or compaction for such a lane, and
its console offers neither interrupt nor approvals. Turnover does work here, unlike Codex, because the journal
names only a new wrapper id and the fresh native conversation binds to it;
its writer check reads that binding. `turnover --interrupt` can't end
a running Antigravity turn, though: the handoff request still queues
urgent, the serial stream still won't take it mid-turn, and the stop
that follows meets the interrupt refusal and waits for the turn or for
`--wait` to run out.

### Transcript reading

The watcher and `status` read each harness's own transcript for the
last event, model output, open request, and tool call in flight
(`transcript_path`, `read_transcript`, `transcript_model` in
`rs/agentctl/src/harness/mod.rs`; #574, #1340 agent-model-unknown).

- **Claude Code**: supported — the session JSONL under the projects
  directory, sub-agent transcripts included
  (`rs/agentctl/src/harness/claude.rs`).
- **Codex**: supported — the rollout files, sub-agent threads included
  (`rs/agentctl/src/harness/codex.rs`).
- **Muse**: supported — the session journal, sub-agent sessions
  included (`rs/agentctl/src/harness/muse.rs`).
- **Unknown TUI**: none — no transcript is known or read; the watcher
  sees only the screen and the process tree. Its chat prompts still give
  the `CHAT_REPLY` marker lines, captured from that screen (#3055
  chat-reply-harvesting-default).
- **Headless**: supported — the typed event log replaces the transcript
  (`rs/agentctl/src/headless/events.rs`, `tail.rs`). The chat bridge also
  follows that log as the agent's transcript for reply capture and trace
  harvesting (#1974 agentctl-headless-chat-transcript-parity,
  `rs/agentctl/src/chat_transcript.rs`): while a log is followed its
  prompts get the `CHAT_REPLY` marker lines as a TUI target's do, with the
  log followed or not followed yet (#3055 chat-reply-harvesting-default):
  the pending directory is rechecked on every poll, and
  `AGENTCTL_CHAT_REPLY_TEXT=screen` does not remove the reader: one is
  installed at start and on a repoint to a headless target that has none.
  `agentctl chat reply --file` stays a per-reply fallback a reminder, a
  notice or `chat help` gives. Codex's rollout isn't the transcript
  here, though it still matters: it lives under `$CODEX_HOME/sessions`,
  `CODEX_HOME` rides into the unit with the launch, and recovery reads
  the rollout to prove a unique user prompt (the receipts row). Reading
  it for activity as well would give one lane two accounts of itself.

For Claude Code, Codex and Muse a transcript not found or lost likewise
keeps the marker prompt, from the screen, while the reader keeps looking.
A marker prompt never names the reply command, with or without
`--offer-reply-command`, which is reminder-and-notice-only. Bound-thread
agents are harvested the same way where the last sync proved a reader
and a readable source (#3073 bound-thread-reply-reader): one bounded
reader a bound agent with open requests, scoped to the binding each
request held at sync, with a transcript, screen, headless log or session
history as the record gives. A `--file` prompt is therefore
operator-forced command-only replies, a state with no reader for its
headless target, or a bound agent with no proved reader or source in any
cell. Idle reminders and mid-turn notices stay target-only in every cell;
bound agents get capture-miss, held and routing notices, and nothing is
typed to a stopped or paused one.

Capture-miss ownership is the same on every transcript source above (#3093
foreign-marker-miss; `printed_unsent_blocks` and `transcript_block_nonces`
in `rs/agentctl/src/chat_runtime.rs`, the watch in
`rs/agentctl/src/chat_service/reply_source.rs`). The Rust watch warns only
about a request its own bridge admitted and still retains, whether the blocks
came from a Claude Code, Codex or Muse transcript, a headless event log, or
a session history. A marker naming no retained request, such as the other
bridge's reply when two bridges read one agent, earns no warning and no
health entry, with or without an alias range; an unassigned number outside
the range continues no run here either. An unknown TUI has no transcript
blocks for the watch to judge, and its screen still reports an unavailable
number in the bridge's range. `chat reply` refuses an unretained ID on every
harness.
The Python edition has no chat transcript watch, so only its version copy
moves.

Idle measurement (#2990 agentctl-idle-measurement) reads turn ends from
the same sources: Claude Code main-chain `turn_duration` and API-error
ends, Codex `task_complete` and `turn_aborted`, Muse every run terminal,
and headless exact `turn.completed` events. Agy, unknown TUIs, and cloud
have no trustworthy turn end, so rows name `idle_source: "unknown"` with
null clocks. Measurement and `agentctl idle` are Rust-only; Python rows
carry the four fields as unknown.

### `--trace-thread` harvesting

The chat bridge harvesting one agent's transcript into a daily trace
thread (`agentctl adv chat run --trace-thread`, #714/#832; collector in
`rs/agentctl/src/chat_trace.rs`, driver in
`rs/agentctl/src/chat_service.rs`). This is a different capability from
transcript *reading* above: it posts the agent's non-reply text to chat,
where vibe-talk classes it into the Transcripts view (#1608). It needs a
decodable transcript, so its coverage follows the decoder list, not the
screen.

- **Claude Code**: supported — harvested from the session transcript
  through the #710 reader (`rs/agent-harness`).
- **Codex**: supported — the same reader over the rollout files.
- **Muse**: supported — the same reader over the session journal.
- **Unknown TUI**: none — no transcript is known, so there is no
  outside-the-fence text to collect; its chat replies still work.
- **Headless**: supported (typed events) — the typed event log stands in
  for a transcript file.

### `tail` / `console` / `read`

- **Interactive (all three known TUIs)**: partial — `agentctl read`
  prints a terminal snapshot; `read --output last` and `since_turn`
  refuse, because an interactive agent exposes no transcript boundary
  (`rs/agentctl/src/cli.rs`). `tail` refuses: only headless agents write
  an event log.
- **Unknown TUI**: partial — the same snapshot `read`; nothing else.
- **Headless (all five)**: supported — `tail`
  follows the event log, and `console` adds the owner's input line
  (#670 agentctl-console; `rs/agentctl/src/console.rs`). The console's
  commands follow the lane, though. `/interrupt` appears only where the
  harness takes one, so an Antigravity console offers no interrupt at
  all, and approval answers belong to the lanes that can ask, so a
  Codex, Antigravity, Pi or Muse-exec console doesn't offer them.

### Session identity

How the record learns the harness's native conversation id (#741
restore-native-sessions).

- **Claude Code**: supported, strongest form — agentctl assigns the id
  itself before launch (`assigns_session_id`, `--session-id` in
  `rs/agentctl/src/harness/claude.rs`), so the record knows it before
  the harness starts.
- **Codex**: supported — reported by the pane or discovered from the
  rollout files the process holds open (`held_sessions` in
  `rs/agentctl/src/harness/codex.rs`). A start can miss a rollout Codex
  writes only after a prompt; the watch then observes it from the
  pinned pane or process, and `agentctl doctor
  --repair-native-sessions` repairs live Muse and Codex lanes.
- **Muse**: supported — discovered from the session directory the
  runtime holds open (the directory itself, its journal, or its lock;
  #916 muse-native-session-id, #1934; `held_sessions` in
  `rs/agentctl/src/harness/muse.rs`), observed from the launched pane's
  own pinned Muse process at start, adopt, and promote, with the
  runtime recognised as a native group leader so the pin survives its
  helpers. A fresh Muse start mints its own id, which agentctl records
  then; agentctl cannot name a Muse conversation in advance. Live
  lanes whose records still lack one are backfilled by
  `agentctl doctor --repair-native-sessions`, from the same pinned
  observation in the existing `native_session` field (no new record
  field, so older builds keep reading the record); several held
  sessions are never guessed between.
- **agy**: partial, Rust held files only — the conversation database
  or presence lock its process holds (`held_sessions` in
  `rs/agentctl/src/harness/agy.rs`). It has no store back-fill.
- **Unknown TUI**: none — no id is assigned, discovered, or recorded,
  no stop warning is issued, and its back-fill row is never
  exactly-one.
- **Headless**: supported — the wrapper owns the session id under
  `headless.session` and resumes it across restarts; stop and the
  back-fill mirror it into `native_session`. A dead turn runner is
  not this wrapper: it gets no stop capture and no inferred apply,
  though a session already recorded stays as recorded. Antigravity
  needs the narrower reading of "resumes it": `headless.session` there
  is a wrapper generation id, and the native conversation the process
  assigned stands in a binding beside the record, written before the
  first input can leave. A wrapper restart, revive or restore of that
  same record resumes the bound conversation, while a new headless
  start can't be given a conversation at all — `--resume` refuses by
  name, and the lane starts fresh. Codex is one
  of two headless harnesses whose id agentctl can't choose — Antigravity
  binds its native conversation beside a wrapper id, above — so a fresh
  record holds an internal pending session until the first
  `thread.started`, and the wrapper writes the real thread to the
  record before that turn settles. A record write that fails in that
  moment doesn't lose it: the wrapper holds the thread in memory,
  keeps a sidecar beside the record for a wrapper restart inside the
  window, and retries the write on each init and launch, so no
  relaunch resumes the placeholder or mints a second conversation. A
  `thread.started` naming another thread on an established lane fails
  and ends the turn instead. Until the thread stands, `status` and
  `doctor` report the session as null with `session_pending: true` —
  wrapper subobject included, and the Python census and mirror count
  it for nothing — because printing the pending value would hand a
  reader an id no rollout answers to.
  `--resume <thread UUID>` starts on a real thread instead and has no
  pending state. Thread identity is also the part with live evidence:
  a fresh exec named a thread and a resume repeated it, even though
  neither turn completed.
- **Cloud**: supported with known evidence — the recorded cloud
  session is kept in `native_session` at stop. It has no store
  back-fill.

The short description is the existing `purpose`. It may stay null;
no description is invented or backfilled.

Known harnesses get a last-chance capture at an ordinary stop
(#2731), before the pane closes where one remains: a still-empty
`native_session` is filled only from the record, a headless mirror,
what the pane reports, or held session files. Rust reads held files
for Muse, Codex, and agy, never Claude. Python stop uses the
record and the pane report only, and it drives no wrapper or cloud
stop, so it may archive null where Rust captures a held session;
back-fill is the later repair, except for agy. Exactly one
candidate may write, a recorded session is never replaced, and a
proved duplicate capture is cleared in every copy binding that
provider-local session, never by id alone. An unreadable
live record or pending journal refuses only the new fill or capture
and keeps every form present before it. Several candidates, or
none for a known interactive or headless record, archive null with
`native_session_warning` in the stop result. A capture also fills
`launch_spec.native_session` only when it is null. This is not an
archive guarantee for the exclusions: unknown TUIs, dead turn
runners, and the exact-byte `retire-dead-native`,
`retire-dead-adoption`, `recover-legacy-adoption`, and
`retire-stale-registration` paths get no stop capture or byte change.
One field-named census governs all of it in both editions: the
landed #1603 agentctl-orphaned-harness selectors (`native_session`,
`session_value`, `resume`, `goal_session_id`, and
`launch_spec.native_session`) plus a real wrapper's valid
(hyphenated-UUID) `headless.session`, the same validity in both
editions. Selection stays #1603's: `goal_session_id` is
veto-only, so no revive, restart, or refresh selects a goal-only
session; a caller or argv selector contradicting any selector
refuses an anchor, which carries a sole recorded copy only when no
other evidence names one, and a disagreement check refuses by
field and id. An interactive revive never selects
`headless.session` either: the named-record path stops a wrapper
before choosing a conversation (Python at load, Rust in preflight
or by mode and adapter), without naming a sole or dissenting
wrapper session. Stop and the explicit
back-fill are the archive actions that may fill the uniform field
from a sole goal (asserted) or wrapper (observed) session. An
explicit new-conversation rebind histories every former id, moves an
existing resume and goal pin to the new conversation, and clears a
wrapper session naming the old one.

Archived records with no uniform or launch-spec session are
listed read-only by
`agentctl doctor --archived-native-sessions`, in both editions.
Claude, Codex, and Muse are matched from their stores, and a
session a record already names in any form (pair, goal, resume, or
a wrapper's `headless.session`) needs no store; agy, cloud, and
unknown records get no store match. Both editions read wrapper,
cloud, and tmux rows here, pending tmux and nested-tmux revive
journals included: Python through a scan-only reader for identity
claims, never to drive them, so Python revive itself still refuses
those rows. The explicit doctor scans each store in full, heads
only, once per store per run (each distinct Claude project directory
once), with no silent file cap. Directory and lifetime matching is
inference, not proof: a manual session, a shared directory, a
copied registry, clock skew, copied file times, or a changed
`CODEX_HOME` can mislead it. It keeps 300 seconds of skew, store
start evidence, generation-keyed bound sessions (pending revive
claims included), and contested and ambiguous refusal. The report
shows a truncated fingerprint, the full id only under
`--show-full-session-ids`, and no record token. Dead exact-byte
records may use this later explicit back-fill, but stale archives
under `-stale-<sha256>`, turn-runner rows, and a pending revive's
old generation are report-only and marked not appliable. One batch `--archived-native-sessions-apply`
writes appliable exactly-one rows into the existing field under the
identity lock, with claims read after the store scan and a
generation and still-sessionless recheck. A sessionless ordinary
stop holds the same lock, so neither claims the other's session.
The flag proves intent, not owner identity; registry write access is
the real control. Run apply only when every registry user has the
disagreement-checking revive (#1603 or later), because an older
revive can prefer a filled spec without its conflict checks.

### Takeover / handback

Moving one conversation between headless and interactive presentation
(`rs/agentctl/src/subagents.rs`, headless takeover tests).

- **Headless Claude Code → interactive Claude Code**: supported —
  `agentctl adv recovery takeover` stops the wrapper and opens `claude --resume
  SESSION` in a new tab; `handback` ends it and restarts the wrapper on
  the same session. Inputs sent meanwhile stay queued.
- **Codex, Antigravity, Muse and Pi**: none, refused by name. All four run
  headless, but the holder that keeps `headless.lock` and runs the
  interactive session in the tab runs Claude Code, so there's no
  conversation to hand it. This cell used to say Muse was supported,
  which the code never backed; #1234 headless-muse closed on the
  adapter and a live run, not on a takeover. Converting any of them is
  still stop, then start on the same session where the harness allows
  it. Antigravity isn't one of those: a new headless start refuses a
  supplied conversation, and the session its record names is the
  wrapper id rather than the bound native conversation, so only
  reviving or restoring the same record carries that conversation on.
- **Unknown TUI**: none.

### Restore / revive (launch replay)

After a restart or reboot, relaunching each agent with its recorded
arguments and conversation (`split_conversation`, `fresh_arguments`,
`replay_arguments` in `rs/agentctl/src/harness/mod.rs`; replay in
`rs/agentctl/src/subagents/launch_spec.rs`, revive in
`rs/agentctl/src/subagents/revive.rs`, team restore in
`rs/agentctl/src/restore.rs`). Before each launch, restore replaces
the dead same-named tabs Herdr auto-restored (#2882
agentctl-restore-replaces-dead-named-tabs): a proven idle shell is
reused, dead panes and zero-pane tabs close, and live, composer-held
or unproven tabs are kept and reported. That sweep is
harness-neutral terminal mechanics for the lanes that live in panes, so
it changes no pane cell; a headless lane gets no sweep at all (#3328),
because its viewer tab is only a view and closing a dead one would take
the console a human is reading. Restore reads the effective
configuration, `restore.json` plus `watch.json` (#3071
watch-settings-migration), because it starts `herdr_unit` and
follows the tab duty, the bare-shell switch and the grace;
`restore --migrate-watch-settings` moves those keys home in the
Rust edition, the Python edition refusing `restore` whole. That is
registry configuration, identical for every harness, so it changes
no cell either.

- **Claude Code**: supported — selectors (`--session-id`, `--resume`,
  `--continue`, `-r`, `-c`) are split, refused when ambiguous, and
  replayed exactly.
- **Codex**: supported — a leading `resume ID` is split and replayed; a
  selector with no id (`--last`) is refused rather than guessed.
- **Muse**: partial — a trailing `resume ID` replays, but a fresh start
  cannot resume a conversation agentctl names (#741): revive starts
  the recorded arguments and Muse mints a new session. Since #1934
  the recorded session is the one start observed, so revive resumes
  it after a reboot instead of scanning the store by cwd. Restore
  writes a partial report as it goes and a restarted run in the same
  boot epoch resumes from it (`resumed_lanes` in the report; the
  shipped units keep `TimeoutStartSec=1800` as a per-attempt watchdog,
  not a whole-team budget), and a retained revive candidate whose
  Muse still lives in its pane on the recorded session is pinned and
  published by `agentctl revive` instead of blocking (the automated
  retire-stale-registration plus adopt proofs; refused otherwise).
- **Unknown TUI**: none — launch specs cannot replay an unrecognised
  harness (`split_conversation` returns `None`; replay errors).
- **Headless**: supported in Rust (#3328) — revive relaunches the
  wrapper against the same record, keeping the token, session, queue
  and any slot, with the wrapper itself as the liveness: a lane in
  harness-restart backoff is alive, and a silent socket under a held
  lock is blocked rather than dead. Restore skips live wrappers, never
  repeats a published revive, sweeps no viewer tabs for these lanes,
  and doesn't let a down Herdr block lanes that don't live in it. See
  the headless slot box row. Codex rides the same path, since the record
  holds the thread once Codex has named one and the relay resumes it;
  a lane revived before its first `thread.started` still has only its
  pending session, so its next turn is a fresh exec. Turnover is the
  exception in this neighbourhood, and it refuses Codex by name because
  its journal names a caller-chosen new session. Antigravity rides the
  same-record path too, since the record's wrapper id still selects the
  bound native conversation; that isn't a `--resume` start, which the
  harness refuses, so stopping the lane and starting a new one loses
  the conversation where a revive wouldn't.

### Orphaned harness (`harness-orphaned`, #1603 agentctl-orphaned-harness)

Status and doctor name a live same-kind process a dead pinned leader
left in its own process group, in the pane shell's session and outside
the foreground, with the stop-then-revive remedy, in both editions
(`orphaned_harness_processes` in the clients; Rust tmux re-derives the
shell and foreground from `/proc`). Same kind is each adapter's native
executable rule. The strict group shape is the whole proof: a live
leader or foreground group is never reported, and an unanchored
record, a relay, or a pin that never led its group stays unnamed
rather than guessed at from a session id in an argument vector or an
open file.

- **Claude Code, Codex, Muse, agy**: partial — the pinned-leader group
  above only; a Muse pane's custom launcher pin counts beside a
  native anchor.
- **Unknown TUI**: none — no native executable rule names its kind.
- **Headless**: none — the wrapper owns its process tree; no pane
  shell session holds it.

### Profile refresh on revive (#1928)

Declared settings apply at the next natural revive, restart or restore,
never by forcing a restart: for a record started from a launch profile,
revive rebuilds its argument vector from the profile's current
definition (the same construction as `start --resume`), records the new
launch spec, and reports the changed fields and flags by name only in
`profile_refresh` (`refreshed_from_profile` and `changed_flag_names` in
`rs/agentctl/src/subagents/revive.rs` and
`rs/agentctl/src/subagents/launch_spec.rs`, mirrored in
`py/agentctl/revive.py` and `py/agentctl/launch_spec.py`). Explicit model
and effort overrides keep winning; a profile that now names another
harness, mode or a cloud launch refuses by name instead of replaying the
stored arguments. `status` keeps showing `profile_drift` for a running
lane while a restart is pending.

- **Claude Code, Codex, Muse**: supported — the interactive revive,
  restart and (Rust edition) restore paths all rebuild.
- **Unknown TUI**: none — no launch spec and no profile argv apply.

Attaching a profile later is an explicit operator action (#1993):
`agentctl adopt --profile P` names it at adoption, and
`agentctl adv session bind-profile NAME --profile P --expected-token T` attaches
it to an existing record, pinned to that record's exact token. The
profile must exist and name the record's harness kind and mode, or
the attach is refused; a second, different profile is refused while
one is attached. Both editions behave the same. Afterwards revive,
restart and (Rust edition) restore rebuild from the profile as above,
and `status` shows the profile. Restore itself never attaches one:
it only reports records without a profile (owner rule 257).
- **Headless**: none — wrapper launches keep their recorded arguments;
  the headless approval surface is a separate path (#671).

### Cross-harness switch (#3090 agentctl-harness-switch-in-place)

- **Muse, Claude Code, Codex and agy**: supported in the Rust edition
  for distinct local interactive Herdr panes, through
  `restart NAME --switch-profile PROFILE --expected-token TOKEN`
  (`--dry-run` prints the plan and changes nothing). The name, pane, tab,
  queue, slot, edges and chat bindings survive by former-token succession,
  while the target starts a fresh conversation with a handoff. Only Claude
  Code gets an assigned session id; the others launch with empty selectors
  and capture the session Herdr or the held files report, so no invented
  conversation is ever recorded. The lifecycle lock covers the final idle
  proof through the bare shell, and a composer draft in a Muse, Claude
  Code or Codex pane refuses before anything is typed (agy draws no
  composer this read knows, and background panels are named only for
  Muse). `--when-idle`, `--discard-queued-input` and
  `--stop-background-tasks` mean what they mean for a restart, and a
  refusal before typing leaves no journal, and an owed handoff moves its
  journal under the live token with the rerun named. That journal then
  fences every new plan for the lane — a plain restart, a bare revive and
  its dry plan (blocked while live, so restore and `revive --all` don't
  walk past it, and restore's `launch_failed` promote row asks the fence
  itself, since that row runs before the plan and promote honours no
  teaching), a fresh mark, a profile refresh, planning a new switch
  or replace, `--dry-run` included, and the opt-in recovery ladder's
  restart, before it ends anything — in every phase and whatever harness
  the record now names, and the stale sweep won't delete it. A pending
  revive beside it isn't an exception: only the operation that owns the
  journal may finish that revive, so the bare plan, restore and a team
  shutdown block or refuse by name, with the owed handoff named.
  Automatic abandonment meets the same fence, so a dead, not-ours or
  failed-in-its-own-pane candidate refuses in the dry plan, the real run
  and restore's row alike, judged before anything mutates. An explicit
  `--abandon-candidate` keeps its deliberate exception, since nothing
  else gets past an unproven candidate: it marks the attempt failed,
  launches nothing, and the minting round fences the journal again. The
  journal's own rerun still abandons its own dead candidate, and an
  explicit promote refuses in both editions, because it rewrites bytes
  the journal pins, with the owed handoff and the rerun in the refusal. `--orientation-inspected`
  (it needs `--switch-profile` and conflicts with `--dry-run`) is how an
  operator who inspected the pane closes the settled filings: a teaching
  judged failed, cancelled or unknown, and a handoff notice filed failed
  or cancelled, with `orientation.inspected: true` kept in the result. A
  pending, held or in-flight teaching keeps the journal either way, as does
  a notice that couldn't be queued or any other owed work. The rerun also
  revives a lane that died after its journal was kept, under ordinary
  revive rules, and the claim owns the revive that handoff itself
  started where a crash interrupted it: the journal standing in
  `handoff` at that revive's old token is the proof, marker or no
  marker, while a bare revive before any target was saved stays a
  stranger's and an unproven `launching` candidate still needs the
  explicit `--abandon-candidate` first. A handoff-phase journal never
  takes the exit path,
  whatever the marker says. A crash during the journal move can leave a
  duplicate, since the handoff copy lands before the old unlink on
  purpose. The claim, the rerun's revive and the handoff rename own a
  copy that agrees with the current journal on everything but the phase,
  `brief_owed` and the departure account, while a second operation for
  the lane still refuses;
  success removes only copies of the operation it finished, duplicates
  first, then the marker, then its own journal, and a copy that won't go
  leaves the reachable handoff standing. A malformed journal fails
  closed by name in both editions. Queue custody belongs to this row
  too (#3437 replace-custody): custody no journal claims goes back
  before a fresh switch or replace judges anything else, what a settle
  couldn't put back rides a durable carry (a switch journal records
  its own set) to the restart, revive, batch report or team receipt
  that finally names it in `orphan_custody_unrestored`, and journals
  follow token lineage plus a standing marker rather than the name
  recorded inside them, so a rename can't hide a lane's own journal
  and a stale same-name journal stays unattributed. A Rust owner route
  also retires a strictly proved superseded copy into
  `.restarts/custody/retired/` before it fences strangers, reporting
  it in `retired_switch_journals` and only planning the move on a dry
  run, while a marker-matched copy never retires and a proved handoff
  pair passes a switch or replace claim and `resume`. The Python
  edition makes that pair judgement itself, strictly at exactly one
  handoff, but it retires nothing and names no custody ids for a copy
  it can't attribute: its fence fails closed, mutates nothing, and
  names the Rust rerun of the lane the journal itself names. None of
  this turns on the harness, so no pane cell here diverges; the
  divergence is between editions, and the Python section records it.
  Two residuals stay named rather than routed around: a third
  generation beside a journal still needs an operator, and a journal
  whose token aged out once its marker is gone can't be attributed. A target profile
  naming environment variables refuses, because a same-pane launch can't
  inject them, and Claude Code targets need workspace trust proved before
  the old harness exits. Capture retries after the handoff, since Codex
  writes its rollout only once a turn runs; a still-absent session warns
  that the next revive blocks until `bind-session` names it. Disposable
  real proofs cover Muse to Claude Code, Codex to Muse, and Muse to
  Codex with an observed Codex session, each in the same pane and tab. Agy
  had no binary or documented installer on the proving host, so its
  directions are unproved in reality and rest on reported, held,
  duplicate-held and absent fake capture tests.
- **Unknown TUI, headless, cloud, tmux, relay and adopted foreign panes**:
  none, refused by name. The Python edition refuses `--switch-profile` and
  `--orientation-inspected`, because it has no same-pane reuse; its revive
  plan, `revive --all` and restart still refuse a standing journal by name,
  pointing at the Rust rerun and its escape. A headless record shouldn't
  carry such a journal, and its revive, plan and turnover refuse one if it
  ever does, turnover's `--abort` staying an escape. Custody reaches a
  headless lane only as damage to refuse: a dead wrapper blocks on a
  damaged carry in its preflight, so restore leaves it down rather
  than launching past damage its plan called blocked, a wrapper takes
  no carry, and an alive lane's skip isn't a strict custody judgement,
  though a row reporting standing custody still names its best-effort
  reading. A headless lane never renames back out of its archive for an
  owed pane journal either; an archived interactive lane whose only
  fence refusal is that journal does, in every harness.

### Replace with a new task (#3137 agentctl-replace-new-task)

- **Muse, Claude Code, Codex and agy**: supported in the Rust edition
  for local interactive Herdr panes, through `replace NAME --file BRIEF`,
  which generalizes the cross-harness switch above to the same harness and
  delivers the caller's brief first instead of a canned notice. A lane that
  isn't idle refuses in every harness, because idle is the verified pane
  status; `--when-idle` waits, and `--force` interrupts through the urgent
  path's guards, so an approval prompt or a composer draft still refuses
  where that harness draws one. Restart is the only mechanism, since no
  harness here has a proved in-harness clear: raw-slash delivery proves a
  command was taken, not that it worked, and background panels are named
  only for Muse. A launch carrying profile environment gets a fresh tab
  rather than a refusal, and Muse ultra refuses when the launch doesn't
  carry its experimental gate. The slot doesn't depend on the harness:
  every one of the four recycles it through wrkslots by default, preflighted
  under the exit's idle-and-empty-queue proof, with caches kept and a fresh
  branch at the journalled plan's exact base commit. A standing replace
  journal fences new plans exactly as a switch journal does, above, and
  `--brief-inspected` covers the teaching and the brief together — the
  settled filings only, since a pending, held or in-flight item still
  keeps the journal. That's the legacy replace's escape in particular: its brief
  needed a separate teaching in front of it, either filing alone kept the
  journal owed, and once the lane died nothing in either edition brought it
  back. The rerun revives a dead lane under ordinary revive rules now, so
  it's reachable, and one inspection closes the pair. A refused
  replace doesn't keep the prompts `--cancel-pending` cancelled for it
  (#3437 replace-custody), in any of the four: the cancellation still
  runs before the exit, since it fences drains during the idle wait,
  but replace first writes each prompt's exact queue files to durable
  custody beside its journal, arrivals during the wait included, so a
  refusal before the `exiting` journal commits puts every file back
  byte for byte and a rerun after a kill restores the first run's set
  too. Later decisions keep their authority — a typed, withdrawn,
  superseded, expired or separately cancelled prompt isn't resurrected,
  and it gets named beside the refusal — while a replace that goes
  through keeps its cancellation exactly as before. Queue debt makes a
  kill during the archived-queue carry or drain rerunnable, and a
  candidate stopped at launching or ready that can't be proved either
  way exits through `--abandon-candidate` on the replace itself, since
  the standing journal fences a bare revive. Which prompts stand in a
  queue doesn't turn on the harness, so this moves no cell apart; the
  refusals that restore them still differ where a harness draws no
  composer or panel this read knows, as above.
- **Unknown TUI, headless, cloud, tmux, relay and adopted foreign panes**:
  none, refused by name, so none of them can cancel a prompt into
  custody of its own; headless work that should continue under a handoff
  is `turnover`, except on Codex, where turnover itself refuses by name
  (its journal names a session the caller chose, and Codex mints its
  own thread).
  The Python edition refuses `replace`, because it has no same-pane reuse.

### Effort control

`--effort` at launch and `agentctl set-effort` on a live agent (#1216
agentctl-effort-option; levels in `rs/agentctl/src/profiles.rs`,
launch arguments per adapter). The level sets themselves diverge:

- **Claude Code**: supported — `low, medium, high, xhigh, max` via
  `--effort`. There is no `none`, `minimal`, or `ultra`.
- **Codex**: supported — `minimal` through `ultra` via
  `--config model_reasoning_effort=…`; Codex validates the level
  against the chosen model, so agentctl does not narrow the list.
- **Muse**: supported — `none` through `ultra` via
  `--reasoning-effort`; `ultra` additionally needs its experimental
  gate environment variable, which agentctl supplies
  (`rs/agentctl/src/subagents.rs`).
- **Unknown TUI**: none — no structured effort mapping exists, and
  `set-effort` refuses the harness by name.
- **Headless**: supported for Claude Code — recorded at once, applied
  at the next wrapper launch; the console applies it at the next turn
  boundary (#1396 agentctl-console-effort-model). Supported for Muse:
  `muse serve` has no effort option, so on the serve transport the
  declared effort travels on the wire, as the session's standing default
  (`session/setReasoningEffort` once the session opens) and on every
  `turn/start`; the exec transport passes `--reasoning-effort` to each
  `muse exec` (#2247; `rs/agentctl/src/headless/muse.rs`). Supported
  for Codex too: the relay renders the declared effort as
  `-c model_reasoning_effort="…"` on each `codex exec`, and a change
  applies at the next wrapper launch or relaunch rather than forcing
  one. A profile with `mode: headless` still can't carry an effort (the
  profile shape didn't move), so a Codex lane's effort comes from an
  interactive profile started with `--mode headless`, or from the start
  itself.

A live TUI agent applies a recorded effort at a safe point through the
harness control where one exists, otherwise on restart `--resume`; a
mid-turn agent is never interrupted for it without `--urgent`.

### Model selection

`--model` at launch, a profile's model, and `agentctl set-model`
(#1396; validation in `rs/agentctl/src/profiles.rs`).

- **Claude Code, Codex, Muse**: supported — structured launch passes
  the model through (`launch_arguments` per adapter); agentctl keeps no
  model allowlist of its own; Muse starts first check the declared
  model against `muse exec --list-models` and refuse an unlisted one
  (#3104), other harnesses accept or refuse the
  name.
- **Live pane change (#2988 agentctl-live-model-change)**: Muse only.
  `set-model NAME MODEL --live` needs a local interactive verified idle
  pane, an empty editor, and empty queues. It pastes `/model MODEL`
  once, presses Enter once, and records the override and resolved model
  only after Muse's strict answer and footer prove the switch.
  Uncertain input updates no metadata. Muse may also save a catalogued
  model as the user's saved default. Claude Code and Codex refuse by
  name, because the tree proves only their pickers, and name restart.
  Relay and adopted foreign panes also refuse.
- **Unknown TUI**: none — a harness with no structured launch takes no
  structured model, and validation refuses it.
- **Headless**: supported, applied at the next wrapper launch or turn
  boundary; Codex's relay passes `-m` to each `codex exec`, so a
  recorded model waits for the next wrapper launch or relaunch like
  its effort does. `--live` refuses headless records by name.
- **Latest model on a probed row (#2838 agentctl-model-failure-idle)**:
  interactive Claude Code, Codex and Muse supported in both editions.
  The stamp-cached transcript tail's latest model (Muse's last per-run
  `run.model.configured`, Claude Code's last non-sidechain,
  non-synthetic assistant model, Codex's last turn-context model) is the
  row's `resolved_model` and `effective_model`, with no record write;
  `model_source` keeps naming the declared model's source. Cloud,
  headless, agy and unknown TUIs, timed-out and unprobed rows, and an
  unreadable or model-free tail keep the stored fields. A recorded
  override is in status `effective_args` and the relaunch vector, and
  the relaunch clears the stale resolved model before capture; launch
  capture itself still keeps the transcript's first model.

### Launch failure hints

When a launch fails, the pane screen it left behind can name the cause
and remedy (`HarnessAdapter::launch_failure` in
`rs/agentctl/src/harness/mod.rs`).

- **Codex**: supported on the native Herdr start path — a screen
  showing `daemon executable not found` makes the launch error name
  the `--no-daemon` relaunch (for example `--harness-arg=--no-daemon`);
  the flag is reported, never added silently (#1553, landed 8a0d30a5).
  Other launch backends keep the generic launch error.
- **Muse**: none as a screen hint, with the generic error now kept
  honest (#3087 muse-identity-launch-failed, both editions). The
  custom-pane launch takes identity and screen looks until its bound,
  so one torn snapshot or failed read is not `launch_failed`, while a
  kernel-dead pin fails at once; an environment-bearing record keeps
  a fixed reason label in place of the omitted raw error.
- **Claude Code, Unknown TUI, Headless**: none — the generic launch
  error stands, with that same fixed label on an interactive
  environment-bearing record.

### Launch-env replay

Environment recorded at launch (names in the record; values stay in
private profiles) and re-applied on relaunch
(`environment_names` in `rs/agentctl/src/subagents/launch_spec.rs`).

- **Claude Code, Codex, Muse**: supported — a fresh-tab restart
  re-applies the recorded environment. A same-pane restart refuses when
  a launch environment is recorded, because the tab's original shell
  environment is gone and typing values would put them in scrollback;
  it names the fresh-tab restart instead.
- **Unknown TUI**: partial — the record and refusal behave the same,
  but no harness-specific launch applies the values beyond the recorded
  arguments.
- **Headless**: supported — the wrapper's launch environment is part of
  its recorded launch spec, and `CODEX_HOME` rides into a Codex lane's
  unit with it, since the rollout recovery reads lives under that
  directory. Profile `env` is a different thing and a wrapper refuses
  it outright (#3328: the child it would set it on can be the slot
  manager outside the box), so a Codex profile that selects its gateway
  through `env` can't run headless at all yet. That's the sharpest
  practical limit on headless Codex, and no argument works around it.

### Permission bypass at launch

Every agent runs on bypass permissions (owner rule, 2026-11-17; #1822
agentctl-profile-requires-bypass). An interactive profile whose argv
carries no bypass flag refuses to load, and an interactive start,
revive, restart, restore, or turnover relaunch from arguments with no
flag refuses the same way; the refusal names the profile (or agent),
the harness, and the exact flag to add (`permission_bypass_flag` /
`require_permission_bypass` in `rs/agentctl/src/profiles.rs`, mirrored
in `py/agentctl/profiles.py`; launch checks in `rs/agentctl/src/cli.rs`,
`rs/agentctl/src/subagents/revive.rs`, `rs/agentctl/src/subagents.rs`,
and `py/agentctl/cli.py`, `py/agentctl/revive.py`).

- **Claude Code**: supported — `--dangerously-skip-permissions` or
  `--permission-mode bypassPermissions` (either spelling, split or
  `=`-joined; both verified against `claude --help`).
- **Codex**: supported — `--dangerously-bypass-approvals-and-sandbox`
  or `--yolo` (the first verified against `codex --help` on the filing
  host; `--yolo` is accepted as the documented alias).
- **Muse**: supported — `--approval-mode never` or `--yolo`
  (both verified against `muse --help`: `--yolo` disables approval
  and sandbox).
- **Unknown TUI**: n/a — agentctl knows no launch arguments for the
  program it drives, so there is no flag to require.
- **Headless**: supported — headless profiles carry no raw argv for
  codex/agy (empty by rule), but headless Claude has no carve-out
  (coordb, #1822): a headless Claude start, `run-headless`, revive, or
  restart whose harness args lack `--permission-mode bypassPermissions`
  (or `--dangerously-skip-permissions`) refuses with the same message
  (`start_headless` and the wrapper launch in
  `rs/agentctl/src/subagents/headless.rs`). `--permission-prompts host`
  keeps working alongside the bypass, so hook "ask" decisions still
  route to chat (`effective_arguments` in
  `rs/claude-stream-session/src/protocol.rs`). `muse serve` refuses
  approval flags (exit 2), so a headless Muse on the serve transport
  turns `--yolo` and `--approval-mode never` into the session's
  `allowAll` approval mode on the wire, and `--yolo` also into serve's
  `--disable-sandbox` (#2247, `serve_launch` in
  `rs/agentctl/src/headless/muse.rs`). Headless Codex has no carve-out
  either (#1233 headless-codex): `start` and every wrapper launch or
  relaunch require `--dangerously-bypass-approvals-and-sandbox` or
  `--yolo`, because `codex exec` offers the wrapper no prompt to hold
  and a lane that could park on one would park forever. The profile
  shape didn't move to make that possible — a `mode: headless` Codex
  profile still carries no argv and no effort, which keeps the cross
  differential honest — so the flag arrives from an interactive profile
  started with `--mode headless`, or from an ad-hoc start. Arguments
  that belong to the TUI or to a bare exec (`--no-alt-screen`,
  `--no-daemon`, `--search`, `--add-dir`, `-p` and their kin) are
  left off the relay's command and named in a launch warning.
  `-C`/`--cd` isn't one of those: the directory is the wrapper's to
  set, so validation refuses it outright, attached short forms such
  as `-C/path` included. The bypass check judges the rendered exec
  rather than the raw vector, so `--color --yolo` — where `--color`
  consumes the flag as its value — carries no bypass and refuses.
  The rendered no-MCP `-c` pairs and `allow_login_shell` pass through. The
  Python foreign runner appends the Codex bypass flag itself
  (`py/agentctl/foreign/agent_runner.py`), which is one more sign that
  its turn-runner Codex isn't this lane, and that edition runs no
  headless Claude at all.
- **agentcloud** (not a column; see [agentcloud](#agentcloud)): drivers include `pi` (#3126 agentctl-pi-driver); no
  bypass flag known — `agentcloudctl create` offers only
  `--dangerously-skip-sandbox`, a sandbox switch, not permissions, so
  agentctl requires nothing and invents no flag; the profile listing
  carries `permission_bypass_warning` ("no bypass flag known") instead.

### Chat-bridge delivery

A chat request typed into the bridged agent by `agentctl adv chat run`
(`rs/agentctl/src/chat_service.rs`, `rs/agentctl/src/chat_runtime.rs`).
The bridge delivers through the same queue and submission paths as
`agentctl send`, so its per-harness truth is the send rows above, plus:

The ✅ receipt reaction (#2615 chat-receipt-reaction-missing) is earned
from proof, not from who drained the queue. Every drainer, in both
editions, stamps `verified_submission` on a processed record whose
submission it proved: typed and submitted with the composer checked,
taken on Muse's screen-proving working wait, or recorded accepted in
the transcript. The bridge earns the receipt at reconciliation from
that stamp, from the `transcript_proof` or `paste_label` an older
drainer wrote, from an accepted `cloud-inputs/` record (an unknown
TUI's agentterm prompt its session history showed, which the queue
still files failed, or a cloud agent's journaled input), or, only when
an uncertain delivery is resolved, from the agent's captured answer; a
later answer does not repair an unproved processed delivery. A prompt
processed on a lifecycle wait alone, stranded, failed, cancelled, or
superseded earns none, on every harness. The request is stamped when
its receipt is saved, so no later pass, scan, or process saves a second
one once the worker removes the first. Headless and cloud targets keep
their receipt when the model starts the prompt, and a repoint applied
in the running loop can now save a deserved one too; a startup or
command repoint starts without that receipt-when-started state, so
there a previous prompt earns one only from proof its record carries.

- **Claude Code, Codex, Muse**: supported, including delivery while
  working under each harness's follow-up policy.
- **Unknown TUI**: partial — the generic paste-and-Enter path; an
  uncertain delivery is reported uncertain to the chat requester, never
  assumed.
- **Headless**: supported — the wrapper drains the queue, whichever
  adapter sits under it; bridge raw messages keep their raw mark there
  (#1223 bridge-raw-headless). A Codex lane still can't be steered, so
  an owner message that arrives mid-turn stays in the durable queue
  and runs as the next turn, however urgent the bridge marked it. A request still unanswered 20 s after the turn
  that took it ends, by the event log, is reminded once at the next turn
  boundary (#2331, `chat_service/headless_reminders.rs`). The wrapper
  wakes each discovered bridge after a chat prompt starts, a reply block
  lands, or an approval event is appended (#3178 headless-push-events),
  for every headless lane exactly as for Claude Code, since they all run
  under the one wrapper (a Codex lane simply never appends an approval
  event); the bridge scans delivery before it captures in
  that round, and replay plus the retained polls remain the backstop for
  a lost wake or a bridge discovery can't see. While that turn
  still runs, a request with no reply after 3 tool calls spread over at
  least 2 minutes (by the event log's timestamps) gets one mid-turn notice,
  recorded in `reply-notices.json` (#2386, `--reply-notice-tools`,
  `--reply-notice-after`). A TUI target is reminded by the pane rules instead
  and gets no mid-turn notice.

Bridge units pin Herdr and stop on a permanent startup failure the same
way for every harness (#3094 bridge-herdr-path), so no cell changes. An
interactive Claude Code, Codex, Muse or unknown-TUI target needs that
binary for its startup pane check, and one proved absent or not executable
by this user exits 78 beside an absent configured target, a dead alias
included. A headless target has no such check and a cloud
target's pane facts call no Herdr, so neither gains a new hard requirement;
a binary that vanishes mid-run retries in process on every pane harness.

Thread bindings are bridge state, not a harness surface, so the bind
and rename guards (#2839 agentctl-bind-guard, #2818
agentctl-rename-binding-guard) apply to every bound agent alike: a
restricted `adv chat open-thread` refuses while an active binding exists,
owner paths replace it (one live thread per agent), admission routes a
bound thread by generation token, and `adv chat bindings` / `adv chat unbind`
list and end bindings. The one per-harness fact is the caller proof:
the console's owner-terminal proof recognises Claude Code, Codex, Muse,
and agy ancestors by program name (`sender_header::harness_ancestor`),
plus any registered agent whose pinned acting process is an ancestor
(unknown-TUI agents included; a headless caller has no foreground
terminal and is restricted regardless), and any `AGENTCLOUD_SESSION_ID`
restricts, matched to a record or not; an unregistered unknown harness
at a foreground terminal with neither variable set is the console
proof's existing limit. `rename`'s binding guard is mirrored in the Python
edition; the chat commands themselves stay Rust-only (below). Binding
health (#3056 chat-binding-health) changes no cell: `adv chat binding-health`
and the running bridge's `binding-health.json` report durable record
state for every bound agent alike, with no pane probe, so no harness
gains or loses support. A bridge target reached through a live rename
alias (#3059 chat-bridge-down-alert prerequisite) reads that record's
state the same way for every harness, headless and cloud included, and
still probes nothing. Both editions stamp the advisory ended time
when they end a binding. Thread rebind (#3058 chat-rebind-thread,
`rs/agentctl/src/chat_runtime/rebind.rs`) is bridge state the same
way and changes no table cell: the journaled flip, the open-thread
caller proof above, and the record-running rule have no per-harness
branch, so a dead pane under a running record can be bound on any
pane harness. Only its queue evidence differs, by the repoint rules it
reuses. A pane prompt still in its inbox, an unknown TUI's included,
and a headless prompt still in its wrapper-drained inbox can each be
withdrawn under the agent's lifecycle lock and move; typed work stays
delivered and uncertain or unreadable work stays uncertain. A cloud
prompt has no queued copy to withdraw, because it is journaled at
submission: an evidenced input reads processed and stays delivered,
and no evidence follows the same queue-absent rule as a repoint.
The bridge-down alert (#3059
chat-bridge-down-alert, `rs/agentctl/src/agent_watch/bridge_alerts.rs`)
is by record state and bridge work age for pane, headless, cloud, and
unknown-harness targets alike, with no liveness probe for any of
them: a dead pane, no harness, a gone cloud session, or a dead
wrapper surfaces as old bridge work. Headless gains the watcher
alert its loop's missing in-bridge alarm never gave it. Its recipient
proof, from the roster the pass already made, is per kind: a pane
status a successful probe proved, an unknown TUI's included; headless
only `idle`, `working`, or `starting`, so a stopped wrapper or an
unrecognised word is never the route; and cloud `idle`, `working`,
`starting`, or `waiting`. A cloud notice is journaled at submission,
so no reminder or recovery withdraws it, while a pane or headless
notice is withdrawn under the exact queue id it was sent with.
Rust only. Deregister (#3085 chat-bridge-deregister) changes no
cell: it archives bridge state for every target kind alike, and
only its queue evidence differs, by the retire rules it reuses. A
headless or cloud queue is not read and is unknown, archived ones
included; a pane or unknown-TUI queue is read. The command is
Rust-only, and the journal fence is mirrored in Python.

### Chat authorship stamp (#3060 chat-authorship-events)

A sink's `message.posted` record carries the proof in hand at writing
time (#3060 chat-authorship-events; closed kinds and origins in
`rs/agentctl/src/chat_runtime/authorship.rs`, additive wire keys in
`rs/agentctl/src/chat_event_sink.rs`). The stamp is never the current
binding, a body header, an environment name, or a request target. The
publisher wake beside it is bridge state, not a harness surface. It
changes no cell, and it proves no pane liveness. Neither does the
short-reference snapshot a sink may opt into (#3196
chat-short-refs-push): the bridge numbers requests and aliases the
same way whatever harness serves it, the record carries no prompt,
reply or pane, and it's Rust only, as every event sink is.

- **Claude Code, Codex, Muse**: supported. Capture names the bridge
  target named in configuration. The source is the pane screen or the
  harness transcript the scan chose
  (`rs/agentctl/src/chat_transcript.rs`, `rs/agentctl/src/chat_service.rs`).
  Capture carries no generation in each case, because the source and the
  record token are not one snapshot. A command names a proved pane caller
  only. That proof is the bind guard's: a registered record whose pinned
  acting process is the nearest ancestor, checked over every record; no
  relay proof names a chat caller
  (`BindCallerProof` in `rs/agentctl/src/chat_service.rs`,
  `rs/agentctl/src/cli.rs`, `rs/agentctl/src/subagents/control.rs`).
  A generation marker rides where that same record holds a token.
  Trace follows the transcript where one stands, with the driver name and no generation (`spawn_trace_driver` in
  `rs/agentctl/src/chat_service.rs`). Where no transcript stands, trace
  is absent. No TUI approval is posted to chat, as the approvals row says.
- **Unknown TUI**: partial. Capture names the configured target from a
  screen the bridge can read, with no generation. A pane that shows a
  cloud session is the one exception the code stands on. Its replies come
  from that session's history (`rs/agentctl/src/chat_transcript.rs`), and
  the stamp is the same. There is still no transcript a trace can follow,
  so trace is absent. A registered caller is named where its pinned
  acting process is the nearest ancestor, with a generation where its
  record holds a token. An unregistered unknown harness at a foreground
  terminal keeps the standing bind guard limit above. The terminal proof
  recognises Claude Code, Codex, Muse, and agy ancestors by program name
  (`rs/agentctl/src/console.rs`, `rs/agentctl/src/sender_header.rs`). So
  with neither agent variable set and the other terminal facts in place,
  that caller can read as the owner terminal, and a command stamps it
  `operator`. That is a limit of the proof, not a harness branch.
- **Headless (Claude Code and Muse)**: supported. Capture names the
  configured target from the typed event log, with no generation. The
  wrapper records each harness process it starts as the record's pinned
  identity, so a command under that pin names the proved headless caller
  (`rs/agentctl/src/subagents/headless.rs`). A generation rides where the
  same record holds a token. A pin a failed observation left cleared
  proves no agent. Headless approval is `bridge`, with origin
  `approval_notice`, for a request, a refusal, and a decision alike
  (`ApprovalRelay` in `rs/agentctl/src/chat_service.rs`). Agentctl wrote
  that notice, so the agent label in its text is not an author name.
  Trace follows the event log where one stands, and it is absent where
  none does.

A proved owner terminal is `operator` on every column. Checked proof is
common to every column, unknown TUI and headless included: ancestry
outranks the cloud session word, every record must read, and an unreadable
record, ambiguous pin, or consulted duplicate session is `unknown`, never
agent or operator. No relay proof names a chat caller, and nothing verifies
the resolved `--registry` is the bridge's registry. Anything else that
reaches neither proof is `unknown`, with its proved origin kept. The bind
guard shares this checked proof, so such a caller is restricted. Cloud
capture and command proof are below. Python has no producer or sink: a
standing Python notice file is unknown, and a lost or corrupt one Rust
regenerates as a binding notice. These cells are code inspection, with no
per-harness authorship fixtures yet.

### Watcher notices (DONE / BLOCKED / idle / stalled)

`agentctl adv ops watch-agents` classifies every watched agent each pass and
queues notices to its coordinator: a verdict in the registry's
`done_markers`, `DONE:`/`BLOCKED:` by default (child-done; see the
orientation row for the pinned `--done-marker` warning), idle without a verdict, stalled, approval prompt, dead,
turn-queued, tool-blocked, stream-silent, and more (`EpisodeKind` in
`rs/agentctl/src/agent_watch.rs`). Verdicts are read from the last reply
on screen, whatever harness drew it; progress evidence is per-harness.

- **Claude Code, Codex, Muse**: supported — screen verdicts plus
  transcript and process progress (#570, #574), including the
  stuck-paste sweep of the backstop row.
- **Unknown TUI**: partial — screen verdicts and quiet/idle only; no
  transcript episodes (untimed-tool, stream-silent by transcript) can
  fire.
- **Headless**: supported — the event log supplies turn age, the open
  tool, queued input, approvals and the last turn's prose, and
  `classify_headless` raises child-done, idle-no-verdict, stalled,
  turn-queued, approval and handback-needed (#589 headless-watch).
  This cell said none until #3091 corrected it; only agentcloud is
  skipped by mode.
- **agentcloud**: none — skipped the same way; it has no local screen
  at all (`rs/agentctl/src/harness/agentcloud.rs`).

Idle escalation (#2995) times episodes from the #2990 turn end where the
harness records one, else first-seen, and warns at the threshold, 4
hours, 12 hours, and red over 24 hours. Standing is the idle exception;
pinned is not. State additions are optional fields, with no new kind.

The notice digest (#3014) is harness-neutral for every watched agent:
finishes and status-file requests ride the per-recipient episode digest,
the first routine notice after a quiet period goes in that pass, later
routine digests keep `--min-notice-interval` (default 600 seconds), and a
blocked agent, a `BLOCKED:` verdict by its exact configured marker, a dead
agent, or a red alert bypasses it and the routine unconfirmed-batch cap
with the pending routine lines (a failed batch proved not to have
reached the queue included; one already queued is not repeated), and a
batch is persisted before its send so a restart retries it under its
own ID. One turn
notices once per escalation level between a finish and idle without a
verdict, except a `BLOCKED:` verdict first read after idle was told,
which bypasses at once; a model-provider error stays distinct. Safety side notices and
owner alarms stay direct. State additions are optional fields, with no new
episode kind, so the previous build reads them. As a recipient, a headless
coordinator gets the digest at watcher rank (above); interactive, unknown
TUI, and cloud delivery are unchanged. The digest ledger (#3019
agentctl-digest-ledger), a best-effort record of digest sends and unsent
notices withdrawn in the watch state directory, is harness-neutral
watcher state the same way: it records the digest above and changes no
cell.

Manager roles, parking, and the role-effective tree are harness-neutral
registry code, so they change no cell above by themselves. The finished
stamp that rehomes a finished manager's reports follows this row's
episode coverage only where the evidence is proof, which is where the
cells do diverge (`verdict_is_stamp_proof` in
`rs/agentctl/src/agent_watch.rs`). A headless verdict comes from the
wrapper's own event log, so it stands on its own. A screen verdict has to
have been read through the reply structure, and it needs a recognised
adapter beside that: one reply row anywhere on the screen is exactly what
keeps `verdict_line` out of its fallback, which takes any marker near the
bottom, tool output and a prompt echoing `DONE:` included. Claude Code,
Codex, and Muse therefore stamp on a verdict their reply rows vouch for,
while the same harness with its reply scrolled away or never rendered
doesn't stamp at all — the fallback marker isn't proof whoever drew the
screen, and a transcript naming a turn doesn't put that marker in the
turn's prose. An unknown TUI has no transcript and no reply bullets of its
own, so its screen marker still makes the episode and the notice and never
stamps; a due dead episode is the only thing that stamps it. Pi and
Antigravity draw no reply bullet their adapters know, so an interactive
verdict there normally takes the same unproved path, while their headless
event logs stamp like any other headless lane.

A due dead episode stamps in every local cell, with two qualifications
that don't diverge by harness. A pass that couldn't tell a down terminal
server from a dead team stamps no death at all, and work that crossed the
delivery barrier after the pass's own clock cancels a dead stamp, since
that harness either came back or was never gone. One queue scan places
every document in its phase for that judgement, claimed and failed filings
included, and it doesn't diverge by harness either: a cancelled claim may
already be typing in every local cell, and an acknowledgement deadline
files running work as failed in each of them. Real work waiting, claimed,
or placed after the verdict's turn cancels a verdict stamp, judged under
the queue's delivery lock, while a re-observation just before the stamp
catches earlier work typed at the pane where the cell offers a screen or an
event log to read again; work typed between that read and the stamp write
can still take a stamp, since no lock there excludes terminal input. The notice accounting that keeps a stamp through a
lane's own mail does diverge a little: a headless lane's wrapper is its
only delivery path, so a processed notice there is one the harness started,
where an interactive lane needs each turn explained by its own delivery and
a screen-only lane, with no transcript tail to bound anything with, gets no
notice-only rule at all and clears instead. A digest queued during one
digest turn and run as the next can alarm the same way, because the
accounting can't tell it from a typed turn a digest queued behind. A cloud lane gets no episode at all, so its finish
is unproved until somebody stops it. `org audit` says that plainly rather
than implying coverage the probe doesn't have. Routing follows the same
tree in every cell, recovery, direct, and held-queue sender notices included, and parking holds routine notices for the review
in every cell while a blocked prompt, a blocked verdict, and a dead
harness never wait. Two watcher guards sit beside the stamp: a headless
lane whose wrapper hasn't delivered ordinary work raises its own stalled
notice beside a standing verdict, and a pass that can't rebuild the
control view after stamping flushes no notice by its pre-stamp recipients,
in the quick check or the rest either, until a later pass reads the tree.

The row's cells above still stand as written for notices. An unknown TUI's
screen verdict is partial coverage for the episode, exactly as its cell
says; only the stamp asks for more evidence than the notice does.

### One-time orientation (owner 358)

agentctl teaches the shared rules once, from one renderer per edition
(`rs/agentctl/src/orientation.rs`, `py/agentctl/orientation.py`).
`agentctl orientation` renders the same template from the registry's
current settings, which isn't a replay: a lane taught before the words
or its manager changed keeps what it was taught. Nothing here reads a
screen, so the cells turn on which conversation agentctl itself starts
rather than on what a harness draws. The manager named is the nearest
reachable agent up the `managed_by` chain — running or starting, a
paused manager still named — else the designated coordinator where
that's reachable too, else nobody, and a start composes the text at the
direct-report cap check rather than at the launch.

- **Claude Code, Codex, Muse**: supported. A fresh interactive start
  with a brief carries the text above the brief, a single-line slash
  brief travels bare with the teaching ordered after it by name, and in
  Rust a fresh revive or switch, a replace, a turnover successor and a
  restore that rides a revive each get it exactly once
  (`rs/agentctl/src/subagents.rs`, `subagents/revive.rs`,
  `subagents/headless/turnover.rs`). The revive queues its barrier, its
  auto-fresh notice and the carried queue inside the journal, so a
  crash leaves work a rerun finishes rather than a queue nobody
  revisits. Python can finish that revive journal where no restart
  journal or coordination makes the lane Rust's, while a switch or
  replace journal is Rust's alone; a replace's first prompt is a
  barrier of sequence 0, and a legacy
  in-flight replace gets a teaching barrier of sequence 0 in front of its
  undelivered brief at sequence 1, pending or failed alike. A legacy brief
  already delivered gets no late barrier: it carries whole to `processed/`,
  and the result and its warnings carry `orientation_gap`, saying the fresh
  conversation finished untaught. Ordinary work may pass a held slash, and a filed,
  cancelled or missing brief releases its teaching rather than wedging
  the lane. Resumed conversations never repeat it, the harness's own
  raw selectors included, and neither do ordinary sends, batches or
  chat requests. A hand-written sender header under the orientation
  still stamps the queue item, and a whitespace-only brief refuses.
- **Unknown TUI**: none, and honestly so. agentctl refuses to start an
  unknown harness, so every such record arrives by adoption, and
  adoption hands over no brief. The command still answers that agent
  when it asks.
- **Headless**: supported for all five. An ordinary brief's own queue
  item carries the pair where batching can't split it, and a slash
  brief queues bare with its teaching ordered after it in `inbox/`,
  which preserves the common queue format while the wrapper stays the only
  drainer and Python refuses wrapper receipts; it's the one ordering item
  a wrapper queue holds outside `inbox.v2/`
  (`rs/agentctl/src/subagents/headless.rs`). An owner request arriving
  before the wrapper's first pickup can still run before the brief;
  the teaching can't run before the slash. Codex rests on the same fake
  conformance as its other cells.
- **agentcloud**: supported, with a paragraph of its own. No watcher
  reads a cloud verdict, so the text puts the verdict word and the
  whole report in the reply a person reads; a goal or slash brief stays
  bare, a withheld or failed goal sends no teaching after it, and the
  size check counts the orientation before the session exists
  (`rs/agentctl/src/subagents/cloud.rs`). That strictness is the
  cloud's alone. See [agentcloud](#agentcloud).

Size checks run on the text that travels. An interactive start in
either edition checks the composed prompt, a resumed brief included,
against the 120 KiB typed limit before the record exists — new in
Python, and scoped there to start briefs, since its turn-runner has no
typed limit. A replace checks its whole composed first prompt in the
plan and the run alike, and the cloud counts its first input.

The verdict words are `done_markers` in the registry's `settings.json`:
1 to 16 markers of 1 to 64 bytes, no duplicates, no leading or trailing
whitespace, no control, direction, line-separator, default-ignorable or
interlinear-annotation character, and no first character the parsers strip. A missing key or
damaged file is `DONE:` / `BLOCKED:` without comment; a present but
unusable value is that default whole, with a warning. `watch-agents`
re-reads the key at the top of every pass, so a change needs no restart,
though lanes taught earlier keep the older words. A pinned
`--done-marker` wins for that watcher only, warns on stderr, and takes
the same rule as a usage error. Only the exact marker `BLOCKED:`
bypasses the routine notice interval, so a renamed blocked word gets
its verdicts at routine digest speed. The permission-denial note uses
the configured words. Briefless starts, `chat launch`, adopt and
attach-self, a turn-runner `reset`, `anchor --new-conversation` and
`herdr-subagents` stay untaught in every column.

The carry and the journal follow the same rule in every column that has
them. A fresh conversation supersedes old ordering items in every phase it
would copy — pending, in flight and failed, landing as `superseded` — with
the replace brief exempt, a resumed conversation keeping its order, and
cancelled work keeping its reason. Archived barriers and the replace brief
come over in their dated directory, so an ack and a revive together can't
drop a hold or requeue a judged brief. A standing switch or replace
journal fences every new plan for the lane, in every phase and whatever
harness the record names — the switch and replace rows above name the
verbs — because a published switch has already made the harnesses equal,
and the old comparison let a plain restart overwrite the owed handoff and
remove it on success. A pending revive beside it isn't an exception:
only its owner may finish it. Rust's dry plan blocks with a handoff
note, restore copies that note where it reaches the plan (its
`launch_failed` row carries the rerun in its reason alone), and a
failed shutdown row for a running lane with a pane carries one too;
Python's pending-pair fence adds neither the note nor the inspected
escape, as its cell below says. The
recovery ladder's restart, automatic abandonment and promote meet the
same fence — promote rewrites pinned bytes, so its refusal names the
rerun — an explicit `--abandon-candidate` still ends an unproven
attempt before the minting round refuses, and Python has no ladder or
abandonment to fence. The strict journal rule is a switch or replace rule
alone: without an inspection flag, a teaching or brief still pending,
cancelled or failed when the handoff is judged keeps that journal owed,
while a missing teaching is queued again before the judging, and a missing
replace brief is ensured the same way. A watcher-delivered brief clears
`brief_owed` without `--brief-inspected`, and cancelling a failed barrier
releases the queue without closing anything, since releasing work isn't
evidence anyone read it. Inspection closes the settled filings only: a
switch's `--orientation-inspected` covers a teaching judged failed,
cancelled or unknown beside a handoff notice filed failed or cancelled,
and a replace's `--brief-inspected` covers the teaching and the brief
together, legacy pair included. A pending, held or in-flight item keeps the
journal either way, because a drain can still land it, and other owed work
keeps it too. The rerun revives a lane that died after its journal was kept,
under ordinary revive rules, which is what makes a dead legacy replace
reachable, and it finishes the revive its own handoff started where a
crash interrupted that revive. The handoff journal standing at the
revive's old token proves that revive this operation's, even beside a
crash copy, a re-prepared departure or a marker success already cleared,
because the rerun normalizes the journal into `handoff` at the
record's token before it revives anything — the copy a crash left in
`exited` under the original token included, its departure account
kept, so ownership and the departure decision travel together. A
same-operation copy already standing in `handoff` at the destination
wins, while one there in any other phase is written over, and a
different journal there refuses instead of being landed over, though
that error doesn't name the journal's path. A departure marker for the
current token beside a crashed handoff revive still refuses at the
claim's pin, escape named, and a registry an older build already
wedged, with the revive standing beside the `exited` original, isn't
rescued and still refuses in the old circle;
a bare revive before the target save stays a stranger's, a severing
handoff prepares nobody, and an unproven candidate still needs the
explicit abandonment. A handoff-phase journal never takes the exit path, with
the rerun owning a crash copy of its own operation beside the current
journal — the move copies the document whole before unlinking the old
file — and success removing only that operation's copies, duplicates
first, then the marker, then its own journal, reporting an unlink
failure. A failed carry propagates its error with the journal standing in
both editions, Python finishing a Rust journal included. A plain restart,
once no switch journal stands, deletes its own journal either way once the
relaunch is done, since that journal stands under the old token and the
next restart's stale sweep would take it regardless; the note names an
undelivered teaching and the barrier stays the fence. Paused lanes queue
restore and restart notices internally behind the barrier. Before a
rerun writes, only a pending, in-flight or
processed copy matching the text, the delivery order and the lane
counts as done beside an operator-cancelled or released one, its own
`send_kind` unchecked and left standing;
failed, expired, wrong-lane and mismatched copies error with no half pair
and nothing carried, a non-replace fresh pair judged that way in both
editions, while a replace brief keeps its phase for the switch journal and
a taken brief id refuses a fresh replace. Archived filing copies answer
that judging merged, and a processed item beside a stale archived filing
settles it first.

Rollback deserves its own sentence, because it's operational rather
than per-harness: a drainer older than `delivery_order` ignores the
field — Rust carries it through its extra map, which says nothing about
every old reader — can type a slash teaching before its slash or carried
work before a barrier, and can expire or blocked-file a teaching outright.
Cancelling the ordering items first isn't equally safe, since the older
drainer then types the backlog untaught, an older cancel can't release a
failed barrier, an older drainer doesn't know the `delivery_order_held_at`
stamp that keeps held work past the pending bound, and an older revive may
carry the old ordering or teach again. An older restart is worse beside a
switch journal, because it can overwrite and remove the owed handoff
outright, an older ladder can relaunch through one, and an older drainer
doesn't judge a claim's copies at all, so it can type work a processed
record or a possibly-submitted filing already answers, error after
typing a two-inbox prompt, rewrite a claim before refusing it, move
one duplicate and leave the rest, and read a receipt deadline from
the stamp alone, so finish or inspect
those journals with a current build first. Drain the queues to completion, or stop the drainers and accept the
untaught backlog explicitly. An older binary also can't finish a turnover
once the oriented prompt stands, although it leaves the bytes intact.

Two parts don't diverge by harness at all, because they're registry
and queue code. The manager the text names comes from the
role-effective tree above where a chain is recorded — the nearest
reachable manager on that tree, else the designated coordinator
where it's reachable too — so a nominal, finished, departing or
parked manager doesn't collect reports in any cell; a Python start
still names the ancestry-proved caller it can't record an edge for.
Teaching that queues as its own item stamps the non-work
`orientation` send kind, and teaching above a brief, catch-up or
handoff prompt rides that prompt's kind, so a lesson by itself never
cancels a finished stamp. The auto-fresh notice behind a teaching
barrier stays `brief`, because it tells the lane to continue its
previous task. A turn-runner's numbered turns aren't
queue documents and carry no kind.

### Lifecycle-lock ranks (#2834)

Harness-neutral manager code, so no cell diverges by harness
(`lock_exclusive_ranked_all` in `rs/agent-queue/src/fsio.rs`, the operation
ranks in `rs/agentctl/src/subagents.rs`, waiter records in
`rs/agentctl/src/lock_wait.rs`; Python ordinary deference in
`py/agentctl/agent.py` and `py/agentctl/registry_layout.py`). In Rust, urgent
covers the chat bridge, a repoint, and a thread rebind (#3058
chat-rebind-thread, whose command and applying service both wait
urgent),
interactive `send --urgent`, and a headless send whose urgent flag is set —
including the handoff request of `turnover --interrupt`, which sets that flag
for the request, so the request waits urgent and the rise ends with that send;
watcher covers only the watch-agents urgent notices; child-done, batch, and
status notices, drains, compact, restore, and lifecycle work apart from that
request are ordinary, and a console line takes no lifecycle lock. Every
participant takes its locks in one acquisition — both layouts' locks for a
layout-1 agent, with one gate per ranked rank held across a lower attempt, a
failed attempt holding no lock while it sleeps — so the guarantee covers
current ranked participants after registration on every gate of the waiter's
set and before the 300 s deference cap, across a layout migration too, with
no order inside one rank: a waiter that resolved layout 1 is registered on
the layout-2 gates as well, and when the move went first it already holds the
layout-2 lock. Rust try-only record locks and layout migration in either
edition are ordinary participants in the same one acquisition, and so is
every Python lifecycle lock, so the guarantee is complete for both current
editions within those bounds (see [The Python edition](#the-python-edition)
for its ordinary-only shape). This ranks the lock only; the headless
wrapper's own urgent order and backlog are in the headless delivery row
above.

- **Claude Code, Codex, Muse, Unknown TUI**: supported — the same manager
  lock, whatever screen the send then types into.
- **Headless**: supported as a recipient — an urgent
  flag waits urgent, a watcher notice to a headless coordinator waits at
  watcher rank, and `--deliver-while-working` alone stays ordinary.
- **agentcloud**: the same local manager lock ranks its sends; there is no
  local harness lock beyond it.

### Turn ended on an API error (#2523)

When the model provider refuses a turn (a 429 rate limit, a 5xx, a
transport failure) the harness can end the turn on the error and leave
the agent idle, with no verdict and, once the error row has scrolled
away, nothing on screen that says so. The transcript reader records the
failed turn (`turn_error` in `Activity`,
`rs/agentctl/src/harness/transcript.rs`), and any later output or prompt
clears it. For an idle agent with that record and no error left on
screen, `watch-agents` raises `api-error` after the idle threshold: "API
error (429 rate_limit) ended the turn N min ago; idle since: ..."
(`turn_error_finding` in `rs/agentctl/src/agent_watch.rs`). An error
still on screen stays the screen's `Stuck` cause (`api-rate-limit`,
`model-capacity`), the only one the opt-in transient recovery acts on,
since it re-reads the error on screen before it types anything. The chat
`!who` chart is another consumer (#2841): its bounded probe marks a model
`(unavailable)` when the transcript turn error is open, including a lane
whose verified status still says working.

- **Claude Code**: supported — the synthetic assistant entry with
  `isApiErrorMessage: true`, `apiErrorStatus`, `error` and
  `apiErrorIsTransient` (`read_transcript` in
  `rs/agentctl/src/harness/claude.rs`).
- **Codex**: none (screen only) — its rollouts record no API error: a
  turn ends `task_complete` or `turn_aborted` (reason `interrupted`) and
  no error event or item is written (checked on 2026-11-28 against 605
  local rollouts). The screen recognizers (`stuck::classify`, the retry
  banner) still apply.
- **Muse**: supported — the run's `terminal` event with `terminal:
  "failed"` and its `reason`. The HTTP status is correlated by run id
  from that run's task status record (its external-attempt facet's
  `http_status`, #2838), else a reason naming `API error NNN`; the
  terminal's `failure_retryable` is the transient flag
  (`read_transcript` in `rs/agentctl/src/harness/muse.rs`). On screen, its
  model-failed rows classify as `context-length`,
  `provider-failure-chain` or `incomplete-response` (#3100
  agentctl-rescue-agent), repeated rows are counted, and the dedicated
  coordinator check notices them; notify-only, never auto-recovered; the hourly dry-run
  health sweep and off-by-default monitor wake read the same rows. The
  Python edition has no watcher or turn-error surface.
- **Unknown TUI**: none — no transcript adapter.
- **Headless**: partial (#3091). Muse serve's typed `TurnError`
  rides `turn.completed` as `error` — class (`quota`, `rate_limit`,
  `provider`, `context`, `auth`, `model`, `host_death`, or the wire
  kind), kind, message, `retryable`, and quota or HTTP detail when
  the harness gave it — and an idle lane whose last turn failed is
  an `api-error` episode naming that class. `tail` prints it under
  the turn rule and `doctor` reports `headless-turn-failed`. Claude
  Code stream-json names no typed failure this adapter has observed,
  so its failed turn stays a bare error outcome, and no transient
  recovery acts on any of them: that path re-reads a pane. The Muse
  exec relay carries its terminal reason as class `failed`, because no
  wire kind proved more. Codex exec is clearer than its rollout here,
  which is a pleasant surprise given the interactive cell above:
  `turn.failed` ends the turn as failed with the harness's own
  message, while an `error` alone settles nothing (Codex repeats
  reconnect errors first) and only names a silent exit's reason. The
  failure is typed in the event log where `tail`, `doctor` and the
  watcher already read a failed turn. No class or HTTP status is
  invented from that message, and nobody has seen a live gateway
  refusal take this path — the one live smoke got silence, not an error.
  The designated coordinator is not an exception
  to the sweep: a dead or unreachable headless coordinator reads
  gone (#3100), and a live one's event log gives the sweep the same
  typed-failure finding a lane gets, its notice riding the sweep
  rather than an episode of its own. Cloud health lanes report
  listing and budgeted journal turns; lanes drive no wake, while a
  rechecked cloud coordinator needs typed proof for turnover.

### Raw messages (no sender header)

An owner's chat message marked raw is typed exactly as written — no
sender header, no reply instructions — so a slash command runs as
terminal input (#1136 raw-message-bridge; `rs/agentctl/src/chat_runtime/raw.rs`).
Every prompt `agentctl send` delivers otherwise opens with a mandatory
sender header (#609 sender-header-mandatory), slash-shaped text included,
except a proved `--raw-slash` command (next row;
`rs/agentctl/src/sender_header.rs`). A start's single-line slash brief
also travels bare, with its one-time orientation following as its own
message rather than prose above it; that isn't a `send`, and the
orientation row owns the detail.

- **Claude Code, Codex, Muse**: supported — typed through the harness's
  normal submission path, header omitted.
- **Unknown TUI**: partial — typed through the generic path; the same
  evidence limits as its receipts apply.
- **Headless**: supported — a raw item is queued verbatim under the one
  shared definition (#1223), and the Codex relay writes it to stdin as
  the turn's prompt. A slash line therefore reaches Codex as text the
  model reads, not as a command the harness runs; `/compact` is the
  case a reader is most likely to try.

### Proved raw slash (`send --raw-slash`, #2838)

One trimmed, control-free slash line delivered bare, with no sender
header, only for a positively proved sender
(#2838 agentctl-model-failure-idle): the designated coordinator, a
manager of the target at any depth, or an agent with at least one live
direct report, proved by process ancestry or the host relay, or the
owner console (`validate_raw_slash` in `rs/agentctl/src/sender_header.rs`,
`authorize_raw_slash` in `rs/agentctl/src/subagents/control.rs`). The
environment and the text never prove anyone, and a proved agent without
that standing is refused rather than falling through to the owner. Live is
the record's lifecycle (`running` or `starting`), an ambiguous pin or relay
holder and an unreadable record refuse, and each copy is authorized inside
its delivery lock at enqueue only — a drain does not reauthorize it.
Provenance rides additively as `raw_slash` on the `inbox.v2/` queue
document (`rs/agentctl/src/agent.rs`). Without the flag, slash-shaped
text is attributed ordinary text in both editions. Internal goal,
`compact`, restart `/exit`, owner raw chat and console `/model` flows
are unchanged.

- **Claude Code, Codex, Muse**: supported, interactive panes only —
  always idle-gated and proved by a new harness answer row, never an
  echo (`submit_raw_slash` in `rs/agentctl/src/subagents.rs`,
  `slash_answer` in `rs/agentctl/src/goal_command.rs`); a `/goal` with
  an argument keeps the goal flow below. A command that proves nothing
  is filed possibly-submitted and never typed again. A target behind a
  root slot relay is refused before anything is queued, as is agy.
- **Unknown TUI**: none — no answer row is known, so the target is
  refused before anything is queued.
- **Headless**: none — refused before anything is queued; agentcloud
  likewise (see [agentcloud](#agentcloud)).

### Goal commands

- **Claude Code, Codex, Muse**: supported — a `/goal` command is typed
  raw and proved from the answer row each harness prints, since none of
  them echoes it as an ordinary user turn
  (`rs/agentctl/src/goal_command.rs`). Codex additionally exposes its
  native goals over the app-server protocol (`agentctl codex-goal`,
  `rs/agentctl/src/codex_goal.rs`) — Codex only. When Codex asks
  whether to replace the goal already set, the goal delivery flows
  (a registered goal's delivery, or the raw `/goal` command they typed)
  confirm `Replace current goal` themselves only when the offered
  objective is exactly the one they sent — a cut or wrapped showing
  must be its prefix — with Replace highlighted (#1939); an offered
  goal that differs, or with Cancel highlighted, cancels the question
  instead, and no other path auto-answers the picker. A pending
  registered goal isn't retyped when the native goal already equals it
  exactly, whatever its status (#3180 codex-goal-pending-retype, both
  editions): the drain reads the native goal through the recorded
  transport first, files the message delivered with `native_goal`
  proof, and opens no picker over the queue behind it, while any doubt
  (no session, a transport that can't answer, a different goal) types
  as before. The working wait likewise looks for its own picker even
  when a lane already pursuing a goal reports working at once.
- **Unknown TUI**: none — no answer row is known, so no proof exists.
- **Headless**: partial — goals ride as ordinary queued turns; there is
  no screen answer to prove them with. Native Codex goals stay an
  app-server matter (`agentctl codex-goal`), because the headless
  adapter runs `codex exec` and never opens that server, so a headless
  Codex lane gains no goal surface from the transport it didn't take.

### Skill installation

`agentctl` installs its own skill into each harness
(`rs/agentctl/src/skill_install.rs`).

- **Claude Code, Codex**: supported — copied into the harness's skill
  directory (`.claude`, `.codex` via `skill_directory`).
- **Muse**: supported — installed through Muse's own skill manager
  (`muse skills install`), with its receipt checked.
- **Unknown TUI**: none — there is no known skill directory, and the
  install refuses the harness by name.

### Stop keeping the slot (`--keep-slot`, #3000)

Harness-agnostic and in both editions, legacy `herdr-agent stop`
included: `agentctl stop NAME --keep-slot` retires an interactive
record's harness and recorded pane without consulting wrkslots,
recording the slot awaiting a coordinator decision
(`rs/agentctl/src/subagents.rs`, `py/agentctl/subagents.py`). The guards
are record and pane identity, never a harness screen, except the queued
UI input refusal each harness already has. In the Rust edition both stop
surfaces also run the designated-coordinator guard
(`guard_designated_coordinator_stop`, `rs/agentctl/src/cli.rs`, called by
`rs/agentctl/src/legacy_cli.rs`): a live designated coordinator, judged
through a rename alias, is refused without `--handover-to NEW` or an
explicit `--force-coordinator`, kept slot or not, while a gone harness
and the dead-record paths warn and proceed. With `--handover-to` both
surfaces judge the whole stop with its own options before anything is
designated — generation, exact dead-record bytes and death proof,
blocked wrapper or live orphan, dead turn runtime, cloud pane and
read-only endpoint, slot plan, free archive — so a stop that can't run
leaves the old coordinator designated; a live pane's census, identity
and queued input stay with the stop, since they race it either way. The designation and handover
are Rust-only: the Python edition refuses the `coordinator` command and
has no handover guard in either of its CLIs. Turn-runner and cloud stops
never consulted wrkslots, so the flag refuses there by name rather than
no-opping. A headless lane is no longer in that list in the Rust edition
(#3328): its stop runs the identical slot gate through one shared helper,
judging blockers before the wrapper is asked to stop and removing the
slot after archival, or keeping it awaiting a coordinator decision, and
it judges that gate through the slot manager the record pinned rather
than one resolved from the project. Every headless stop also refuses,
naming the process, while a harness a previous wrapper started still
runs under the wrapper lock this stop now holds; a pane has no
equivalent file, so a harness that outlived its pane isn't refused that
way. The
Python edition refuses the wrapper record class at load, so its stop
can't archive such a record or leave a judgement half-made.

The exact teardown sequence, per case, in both editions (and in stop
help):

1. Live, handed-off, released, dirty, or successor-held slot (read any
   handoff first): `agentctl stop NAME --keep-slot`. Only the recorded
   pane closes, or for a headless lane only its wrapper is asked to stop;
   the slot stays awaiting a coordinator decision. A plain stop judges
   the blockers first, and the lane's own live harness counts among
   them, which is why this case is the ordinary teardown.
2. Harness exited, its pane at the idle shell: that command refuses
   asking for a token and prints the exact Recovery command; run it as
   printed (it pins the registry and Herdr):
   `agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME
   --expected-token=sha256:<12 hex> --keep-slot`. That closes the exact
   recorded pane.
3. Unknown native: `agentctl status NAME` prints `dead_native_recovery`
   — the token marker, the raw `agent.json` SHA-256, and the whole
   command; run that command as printed:
   `agentctl --registry=REGISTRY --herdr-bin=HERDR stop NAME
   --retire-dead-native --expected-token=sha256:<12 hex>
   --expected-record-sha256=<64 hex> --keep-slot`. It re-proves Herdr
   reports the agent gone (or the previous-boot proof), archives the
   pinned record bytes, and closes no pane; an unknown or mismatched
   agent still in the pane refuses identity.

A `stopping` record from a stop that died before archival takes cases
2 and 3 on the same proof in both editions (#3050 stopping-recovery).
That is lifecycle, not harness support: no cell here changes.

### Stop waits for the harness to exit (#3194 headless-session-writers)

Whether `agentctl stop` knows the harness is gone before it archives the
record, and what a headless start does about a session somebody still
holds (`rs/agentctl/src/subagents.rs`, `rs/agentctl/src/headless/wrapper.rs`,
`rs/agentctl/src/subagents/headless.rs`; Python stop in
`py/agentctl/subagents.py` and `py/agentctl/client.py`).

- **Claude Code**: supported, both editions. After closing the pane, stop
  waits up to a minute for the pinned harness and every writer of the
  sessions the record names — the census, plus the conversation its
  arguments select — to exit, and reports what the kernel proves as
  `harness_exited`. A writer is judged by the headless wrapper's own
  rule, the session right after `--resume`, `-r`, `--session-id` or
  Pi's `--session` in `/proc/PID/cmdline`, because a stop that called a session clear on any
  other rule would hand the wrapper one it then refuses. Nothing is
  signalled: the pane close already asked, and a writer elsewhere on the
  host may belong to someone else. A pinned generation the kernel can't
  judge is never reported exited, and a record with neither a pin nor a
  session keeps saying nothing. The dead-record paths are unchanged, as
  they are for Muse.
- **Muse**: supported, both editions, and earlier (#920): stop asks the
  pinned process tree to exit before closing the pane, since Muse
  records whether its session ended cleanly, and reports the same field.
- **Codex, unknown TUI**: none for an interactive pane. Stop closes the
  pane and archives, and the result carries no `harness_exited`. Codex
  now does have a wrapper that refuses a second writer, so the gap is
  visible rather than silent: converting a pane lane can meet that
  refusal, with the writer's pid and program named, and the remedy is
  to let the old process finish exiting and start again.
- **Headless**: supported, Rust only, for the harnesses the wrapper
  runs (all five; the writer census knows Pi's
  `--session` spelling as well as `--resume` and `--session-id`, and it
  now knows Codex's positional forms, `codex exec resume <thread>` and
  `codex resume <thread>`, where the id follows a subcommand rather
  than a flag, and Antigravity's `--conversation`, judged against the
  bound native conversation rather than the wrapper id). A start
  resuming a session — every harness but Antigravity, whose new start
  refuses a supplied conversation and whose bound writers the wrapper's
  own guard judges on restart — preflights its writers before any
  record, directory or unit exists: it waits briefly for them to exit,
  then refuses by name with each writer's pid and program, signalling
  nothing, because a legitimate interactive session looks exactly like a
  lingering one. A fresh session skips the scan. When a wrapper's own
  start guard still refuses — the lock held, a previous harness live, or
  a second writer — it records the reason, writers included, in
  `headless-refusal.json` beside the record, and the start's failure
  falls back to that file while keeping journalctl's stderr. That matters
  on hosts whose journal isn't readable by the user whose units write to
  it, where stderr alone is no log at all. A start that passes every
  guard clears the file, so no stale refusal explains a later failure.
  The Python edition has no harness-wrapper headless at all, so neither
  the preflight nor the refusal file has a Python counterpart; its
  mirrored half is the interactive Claude stop above.

### Boxed launch (`--slot`, userns)

Launching into a wrkslots slot box (`agentctl start --slot …`;
isolation in `rs/agentctl/src/subagents.rs`, boxed form per adapter in
`rs/agentctl/src/harness/mod.rs`). Inside a user-namespace box every
harness launcher's own sandbox entry fails (it sets its effective UID
to root; the box maps no inner root), so a boxed launch must run the
harness without that step — the box is the sandbox. A profile's
`write_sandbox` has to mean a view (#3490 writable-set-confinement): a
project configured for cgroup coerces Muse, and an interactive
Antigravity lane, to userns, refuses a form with no view by name, and
keeps a spelled cgroup as the named exception, and won't move an Eden
lane out of cgroup, though the older root-to-userns coercion for Eden
stands. A coordinator project box isn't a lane and keeps its
`--box-isolation`. Launches without the opt-in keep their old behaviour.

- **Muse**: supported (#1583 boxed-muse-lane-identity). The adapter's
  boxed form runs the runtime beside the launcher with its shell
  sandbox disabled (`boxed_executable`, `boxed_arguments` in
  `rs/agentctl/src/harness/muse.rs`; launch in
  `rs/agentctl/src/client.rs`). A missing runtime fails the launch
  loudly, naming the path looked for. The Python edition mirrors this
  (`boxed_runtime`, `boxed_arguments` in `py/agentctl/client.py`).
  Verified live: start, send, read, stop in a user-namespace box.
- **Claude Code**: none under userns — its native binary performs the
  failing step itself, and its sandbox-disable flag refuses inside
  the box view. A `write_sandbox` launch given userns, or a project
  configured for cgroup, refuses by name at launch (#3490) rather
  than dying on every spawn or running limits-only; the refusal
  names the root relay and the spelled cgroup exception.
  Limits-only `cgroup` boxing still works for an ordinary slotted
  start, and under the opt-in when it's spelled (no mount view either
  way), and mount-sandboxed Claude Code uses root isolation (the
  relay below).
- **Codex**: none under userns — same launcher failure, since the
  launcher sets its effective uid to root. A runtime
  beside its launcher exists, but Codex launches through the terminal
  host, not a pane command agentctl owns; root-relay boxing is the
  current mount-sandboxed route for a pane. A headless lane owns its
  child and still doesn't get userns, for the reason the next row gives.
  A `write_sandbox` Codex pane given userns, or a project configured
  for cgroup, refuses by name (#3490), with the root relay and the
  spelled cgroup exception in the message.
- **Pi**: none in a pane either. The box doesn't share `~/.pi`, so a
  `write_sandbox` launch refuses userns and a configured cgroup, root
  has no Pi relay, and a spelled cgroup is the named limits-only
  exception (#3490). Nobody has run it live in a slot yet.
- **Antigravity**: partial and unproven live in a slot. An interactive
  `write_sandbox` lane coerces a configured cgroup to userns, as it
  already did from root, but nobody has drilled the serial stream
  inside that view, so don't read the coercion as a drill.
- **Root isolation (all three known TUIs)**: supported as a relay —
  the boxed harness line runs in the pane directly behind the slot's
  root launcher, and agentctl owns its lifecycle state
  (`RELAY_HARNESSES` in `rs/agentctl/src/subagents.rs`). Muse joined
  the relay in #1583: its readiness is the verified-process editor
  proof on the plain screen (`start_relay_agent` in
  `rs/agentctl/src/client.rs`). Muse relay delivery is partial: a
  relayed Muse starts, reports state, and stops, but `send` is
  blocked (no composer model for a relayed Muse yet). An instantly
  failing boxed command takes its exec'd pane with it; the relay
  launch now names that instead of a bare pane refusal.
- **Unknown TUI**: none — no boxed form is declared.
- **Headless**: the row below; only the harness child enters the box.

### Headless slot box (`--slot`, #3328 headless-slot-box)

A headless lane takes a proper wrkslots slot, and only its harness child
enters the box. The wrapper stays outside it with the queue it's the sole
drainer of, the control socket, the event log and approvals, all of
which a slot box binds read-only. Start resolves `--slot` and a profile's
`write_sandbox` through the identical resolver a pane takes
(`resolve_slot_launch` in `rs/agentctl/src/subagents.rs`) and records the
same five fields; `run-headless` reads the record, re-proves the slot
through the slot manager before the wrapper exists, and wraps only the
harness command in `wrkslots run`
(`rs/agentctl/src/subagents/headless/slot.rs`). That single seam is why
the systemd unit, the console, restore, revive, turnover and handback
carry no boxed command of their own, and why a boot restart can't quietly
drop the box. Agentctl spawns the argv `shell-command` renders, with `--require-in-place`, so `wrkslots run` places the calling process in its scope and execs or refuses by name rather than falling back to a monitor,
so the harness keeps the pid and process group the wrapper spawned and
speaks its protocol over the same pipes, which leaves exactly-once queue
delivery untouched. Each spawned harness binds as the slot's owner on a
thread of its own, restarts included, and turnover's handoffs directory
is the one extra writable path, because turnover asks the agent itself to
write the handoff there. Masked paths compose inside the slot box where
the harness has a masked form at all, which Codex doesn't.
`--project-box` refuses by name for headless, where it used to vanish
silently, and so does a coordinator box recorded on a headless record.

Start settles which profile file governs the lane
before the slot moves it and records that root, refusing a file inside
the slot or its landing directory, while a wrapper refuses profile
environment outright, since the child it would set it on is the slot
manager standing outside the box. A wrapper or takeover holder run by
hand inside a mount view refuses before it writes or asks anything, as
a detached launch already did, because a cgroup lane would otherwise
keep the caller's view with every slot writable; a cgroup caller built
no view, so it proceeds with its box identity scrubbed where one is
spawned, direct wrapper included. A slotted lane also
carries `agentctl-headless/v2-slot` rather than v1, so a build from
before headless slots refuses it as having no valid session instead of
running its harness unboxed, and a lane started before the stamp takes
it at its first write under a current build. A shell-only slot
manager is recorded on the lane (a configured one isn't) and every
record-based command asks it — launches, a stop, a live plan, a slot
recycle, the `rebind-slot` remedy, and restore's whole slot phase
alike, from the remount and Eden restart through the reboot hold,
bind check and transfer to the hold's release, with the watch's
slot-image duty behind them. Records settle their managers one by
one there, so a pin that's the only manager in the registry works,
and a mixed registry asks each lane's own. Takeover
carries the proved manager into its pane, and a relaunch keeps a
proved unit's environment and harness pin instead of taking a timer's
stripped environment, while a fresh start still rewrites the unit
whole. Every launch holds the lifecycle lock until the wrapper holds
`headless.lock`, so two revives can't restart each other's wrapper.
None of these guards changes a cell below.

- **Muse**: supported, with the full confined view under userns on both
  transports. The wrapper runs the runtime beside the launcher with its
  own shell sandbox off, resolving a bare `muse` to its fixed install
  location first — `muse.real` isn't on PATH beside the symlink that is,
  so the masked form used to hand the wrapper a name nothing could find —
  and the exec relay runs inside the box too, starting each `muse exec`
  with the same posture. An opt-in `write_sandbox` launch configured for
  root coerces to userns here, unlike a pane, because no relay stands in
  front of a wrapper, and one configured for cgroup coerces the same way
  (#3490), unless the slot holds an Eden checkout or cgroup was spelled. Verified live by `scripts/headless-slot-drill.py`:
  in a disposable project the agent's own probe wrote its slot, the
  project output, its build cache and its handoffs directory, while the
  sibling slot, the primary checkout, the wrkslots control directory, the
  registry and an existing `$HOME` directory all refused read-only and a
  new top-level `$HOME` file and `/tmp` landed in the private layer and
  the tmpfs, with the host seeing none of them. `wrkslots run` had
  created `<base>/<project-slug>/<slot>/cargo` and exported the cache
  variables. A unit restart then brought the same session back in the
  same slot with ownership rebound to the new harness, one more message
  was delivered exactly once, and doctor was clean.
- **Claude Code**: partial — cgroup, meaning a real slot, an owner,
  per-slot limits and its build cache, with no file-system view. Its
  binary can't enter a user namespace, so userns refuses by name at start
  rather than dying on every spawn. A `write_sandbox` profile on a
  project configuring cgroup refuses too (#3490), since no view stands
  for this form; spelling cgroup in the profile is the named exception,
  and an ordinary slotted start loses nothing. Takeover boxes its
  interactive child on the same terms, so a human driving the session
  gets the lane's boundary rather than the host's, and an unprovable slot
  refuses the session instead of falling back.
- **Codex**: partial — cgroup only, and nobody has run it live in a slot
  at all (#1233 headless-codex). The lane gets a real slot, an owner,
  per-slot limits and its build cache, the relay is the boxed child, and
  each `codex exec` it starts inherits that box along with the exec's
  own children, so there's no spawn that slips outside between turns.
  Userns refuses by name because the Codex launcher sets its effective
  uid to root, which a user namespace won't allow, and root refuses
  because the wrapper needs its child to be the harness rather than a
  monitor under sudo. Masked paths refuse outright for headless Codex
  rather than composing inside the box. Cgroup isn't a file-system view,
  so a Codex lane with its bypass flag can still write where the host
  lets it; the slot gives it identity, limits and a cache, not
  confinement, and that distinction matters more here than it does for
  Muse.
- **Pi**: partial — cgroup only, and nobody has run it live in a slot
  yet. Userns refuses by name however it was reached, because the box
  doesn't share `~/.pi`: Pi's sessions would be read-only or land in a
  private home layer the wrapper outside the box can't read, and resume
  and delivery recovery both read those sessions. The write-sandbox
  coercion from root is Muse's alone for the same reason.
- **Antigravity**: partial and unproven live in a slot. An ordinary
  slotted start takes the generic resolver, so cgroup and userns aren't
  refused by harness name and root is. A `write_sandbox` profile on a
  cgroup project refuses (#3490), because the headless coercion is
  Muse's alone and nobody has run the serial stream inside either
  view; don't read the absence of a drill as one.
- **Root isolation**: none, for every headless lane, refusing by name.
  Sudo would stay the wrapper's child with the harness below a monitor,
  and the wrapper's identity pin, process-group stop, previous-harness
  guard and session-writer scan all need its child to be the harness. A
  pane solves that with the relay, which finds the program below sudo;
  the wrapper hasn't learned the trick, and the installed root helper on
  the proving host was behind the tree anyway, so nothing here was
  proved against root.
- **Unknown TUI**: none; it doesn't run headless in this edition.

Two carriers came with this, because recording slot fields without them
would have been worse than not recording any. Headless revive exists now
(`revive_headless` in `rs/agentctl/src/subagents/revive.rs`): the wrapper
is the liveness, so a lane in harness-restart backoff is alive and a
silent socket under a held lock is blocked rather than dead, and the
relaunch keeps the token, session, queue and slot. Restore gives every
reboot hold an exit (`rs/agentctl/src/restore.rs`) — it used to hold every
running boxed lane and unhold only rows it revived, which would have
stranded a hold on a live or refused headless lane forever. Ownership
decides both ends now: a slot isn't held only when wrkslots judges a
live harness its verified slot's live owner generation, a standing
reboot hold goes only on that same proof from a fresh row — a pid a
new harness reused from the previous boot's dead owner isn't it —
and a bind re-reads that row
before each unhold attempt, so a wrapper in backoff keeps its
protection and an operator's hold is never the one dropped. Restore asks
each lane about the runtime it has, sweeps no viewer tabs for headless
lanes, offers them no fresh start, and no longer lets a down Herdr block
lanes that don't live in it. Coordinator turnover and handover keep the
slot they're replacing or leaving, since a plain stop would have removed
the slot a replacement starts into.

What isn't covered, plainly: the scope the user manager creates for a box
sits outside the wrapper unit's cgroup, so systemd no longer reaps a
harness whose wrapper was killed outright. The ordinary stop ends the
harness group itself — the drill's unit restart closed the harness's
stdin cleanly — and the next wrapper refuses a second writer, but nothing
reaps that orphan. `agentctl shutdown` still reports a headless lane as
having no recorded pane, which predates slots. The Python edition has no
wrapper to box a child for: it refuses a headless `--slot` naming the
Rust edition, and it refuses a slotted wrapper record at load before any
slot judgement, though doctor still diagnoses one over its control
socket.

### Eden slot launch (`--slot`, #3195)

Launching into a wrkslots Eden slot, whose mount lives outside the slot
(#3195 agentctl-eden-slot-launch; the reply check and the launch in
`rs/agentctl/src/subagents.rs`, replay in
`rs/agentctl/src/subagents/revive.rs`, restore's slot derivation in
`rs/agentctl/src/restore.rs`). Wrkslots names the checkout and the landing
directory in both editions — the Rust loader dispatches on `vcs`, so an Eden
backing isn't judged by the Git sibling rule — and agentctl records that
directory with the slot path and any alias. Revive and restart replay exactly
that launch and refuse a moved mount. Restore derives the slot directory
from the recorded slot path, and its relaunch is revive's, but no hermetic
case yet runs a whole restore into an Eden slot: the two halves are proved
apart. The Python edition carries the same explicit-`--slot` launch,
missing-mount preflight and revive included; it doesn't implement
`write_sandbox`, though, so the coercion below is Rust-only and Python
refuses a profile declaring that key at start and on revive.

- **Muse**: partial, because hermetic tests against a fake slot manager and
  a fake Herdr are the whole evidence; no live Eden lane has run through this
  route. Muse itself is the harness in those tests, since its userns form
  runs its runtime directly with its own sandbox off and another harness's
  fake would say little about it. They cover cgroup at a mount outside the
  project, a userns checkout alias replayed across two revives, and root and
  a missing mount refusing before a record or a tab stands, with the tab, the
  boxed shell and the record all checked for where they landed. Cgroup gives
  limits and no file-system confinement at all, which is why Sapling can take
  its store lock and why a lane can read the rest of the host. Userns keeps
  the view and may take an existing empty host directory as the alias, while
  the backing store stays masked, so Sapling commands that read the store
  still don't work there (#1567). Root refuses in agentctl; in Rust that
  refusal comes after the one coercion that can save a launch, and Muse
  isn't the harness that coercion belongs to, since it has a root relay
  and keeps root. The coerced case the Rust tests run for real is agy,
  which has no column here.
- **Claude Code and Codex**: none, because nobody has run either through it,
  in a test or live. The code doesn't treat them differently under cgroup,
  and that isn't proof.
- **Unknown TUI**: none; it takes no slot.
- **Headless**: partial, on the same evidence as Muse above and no more.
  A headless start resolves its slot through the identical resolver a pane
  takes (#3328), so the landing directory, the alias rules, the root
  refusal and the missing-mount preflight all apply, and `run-headless`
  re-proves them on every launch. Nobody has run a headless Eden lane
  live, and the hermetic Eden cases still drive panes.

The slot itself has to be an agent slot, for every harness alike (#3132
slot-type-launch). Wrkslots infers the record's type and carries it in the
reply, and a validate slot refuses by name in both editions — on start, the
root relay line, revive and the owner bind — with a fresh agent slot or
`wrkslots run` named instead. It adds and removes no per-harness support,
since a validate lane never could finish its lifecycle; the row above is
unchanged.

Mount-sandboxed monorepo work isn't supported in any mode, a build tool or
watcher through the alias isn't proven (#1685) — the alias's ancestors
don't get the ownership cover the checkout and its backing get, so Sapling's
walk from a root-owned alias parent belongs to the live probe — and the Eden
daemon runs outside the slot's caps (#1423).

### Masked paths (`masked_paths`, #2163)

Owner-declared off-limits paths (`masked_paths` in a launch profile,
`--masked-paths` per agent; the whole harness process tree — MCP server
children included — starts inside a nested user and mount namespace
where each masked path reads as an empty read-only directory, with the
harness running under its real uid and gid; namespace setup failure
refuses the launch). Mask entry for panes and the headless wrap live in
`rs/agentctl/src/masked.rs`, entry proof in
`HerdrClient::enter_masked_namespace` (`rs/agentctl/src/client.rs`),
launch wiring in `Subagents::launch` and the headless wrapper
(`rs/agentctl/src/subagents.rs`, `rs/agentctl/src/subagents/headless.rs`);
status shows declared and effective masks. The Python edition refuses
the key explicitly rather than launching unmasked
(`py/agentctl/profiles.py`, `py/agentctl/cli.py`), and refuses a masked
record, override or newly masked profile on revive, restart and
revive-all as well as at start (`py/agentctl/revive.py`; a recorded
empty override is the unmask). At a Rust launch each mask must be an
existing directory other than `/` and is canonicalized, with aliases
deduplicated and a child under its parent dropped, while profiles,
records and status keep the declared spellings; a working directory
inside a mask refuses, because a bind mount does not move an existing
cwd dentry, and the pane proof requires the same shell in a changed
mount namespace with a read-only topmost mount at every mask (#3036
masked-paths-fail-closed). Supplementary groups are not carried into
the namespace -- only the real uid and primary gid are mapped -- so
group-readable workspaces or credentials can fail inside a mask where
they worked outside. The key is opt-in per profile until every harness
passes.

Throwaway trials on one host (2026-11-23, temporary directory as the
masked path):

- **Muse**: supported — masked pane and headless launches run the
  runtime beside the launcher with its shell sandbox disabled, as in a
  slot box; the runtime works inside the namespace.
- **Claude Code**: none yet — `git`, `cargo`, shell children and an
  MCP-like child process all work inside the namespace and see the
  masked path as empty, but the Claude launcher itself dies setting
  its effective UID to root (the same failure as the boxed-launch row
  above), so a masked Claude launch fails closed until a runtime form
  exists. Claude Code is not supported under `masked_paths` yet.
- **Codex**: none yet — same launcher failure as Claude Code. Codex
  is not supported under `masked_paths` yet.
- **Headless**: partial — Muse headless works (runtime form, above);
  Claude headless hits the same launcher failure. Codex refuses masked
  paths outright at launch rather than dying on each spawn, because the
  relay would otherwise start an exec per turn into a namespace its
  launcher can't enter, and a lane that fails every turn looks like a
  provider problem instead of a configuration one. The generic wrap
  isn't refused for Pi or Antigravity, but neither has a masked drill,
  so neither is claimed.
- **Unknown TUI**: none — no masked form is declared.

### No MCP servers (`no_mcp_servers`, #2163)

A launch profile may opt into starting its harness with no MCP
servers (off by default; `no_mcp_servers` in
`rs/agentctl/src/profiles.rs`, rendered at launch by
`profiles::no_mcp_arguments`, never stored in profile argv, so a
rendered Codex `-c` never trips the raw-config refusal beside
structured model or effort):

- **Claude Code**: supported — agentctl renders
  `--strict-mcp-config --mcp-config <agentctl-owned empty config>`
  (a `{"mcpServers":{}}` file under the registry). Proven in a
  throwaway session: no plugin MCP servers start and no build daemon
  appears.
- **Codex**: partial — agentctl renders one
  `-c mcp_servers.<name>.enabled=false` per server the user's Codex
  config declares (a whole-table `mcp_servers={}` override does not
  clear them). Config-proven (`codex mcp list` shows them disabled);
  session-unproven on the reporting host, where `codex exec` fails
  before MCP startup for an unrelated provider reason.
- **Muse**: none — Muse has no per-launch MCP-off form, so a Muse
  profile with the key refuses at launch.
- **Headless**: Claude and Codex, through the same rendering. The Codex
  relay passes the rendered `-c mcp_servers.…` pairs through to each
  `codex exec`, along with `allow_login_shell`, where it leaves TUI
  arguments off with a warning. It stays config-proven rather than
  session-proven, for the same reason the pane cell does: no live turn
  has completed to show the servers absent.

### Coordinator-lean launch (`coordinator_lean`, #2322)

A launch profile may make its agent a lean coordinator: it answers the
owner and steers its lanes, and hands long or writing work to a helper
lane. The setting (`coordinator_lean` in `rs/agentctl/src/profiles.rs`,
`true` or `{bash_timeout_seconds, extra_commands, lanes}`) implies
`no_mcp_servers`. At every launch, agentctl renders one settings file,
`REGISTRY/lean-settings/NAME.json` (`rs/agentctl/src/lean.rs`), and
passes it as the harness's only `--settings`, merging any `--settings`
the profile carries. The file holds:

- a Bash ceiling that Claude Code enforces itself:
  `BASH_MAX_TIMEOUT_MS` and `BASH_DEFAULT_TIMEOUT_MS`, with
  `CLAUDE_CODE_DISABLE_BACKGROUND_TASKS=1` so a call that reaches the
  ceiling is killed (exit 143) rather than moved to the background;
- deny rules that remove the file-writing, web, scheduling and
  subagent tools;
- a PreToolUse hook (`agentctl lean-hook`, ending in `|| exit 2` so a
  hook that cannot run blocks the call) that passes only short
  read-only commands, `agentctl send --queue-only` and `interrupt` to
  the agent's own lanes (managed_by chain, or the profile's `lanes`),
  and agent-teams messaging, and refuses anything else with a reason
  that names the hands lane.

Confinement does not rest on allow-lists: installed plugin hooks can
answer `allow` and bypass them. A hook `deny` and a settings `deny`
rule hold even under `--dangerously-skip-permissions`, so the profile
keeps its bypass flag (#1822) and nothing parks on a prompt (measured
with Claude Code 2.1.319). The hook reads the plain forms as the tools
do (#3052 lean-hook-shell-escapes): the rendered settings pin one
absolute `AGENTCTL_REGISTRY` and `GIT_OPTIONAL_LOCKS=0`, a registry
global stands only before the subcommand and names only that registry,
GNU abbreviations, a writing `file` or `uniq` operand, a `/dev/tcp`
redirection and the program-naming git options refuse, an extra
command is exact, and a queued bare slash command may name an own lane
or the children. It is an opt-in guard for a cooperative coordinator,
not a security boundary: what an expansion or a glob becomes (the
`uniq` count excepted), which binary a path or backend option names,
and configuration the policy does not know (a bridge or teams state,
repository and tool drivers) are named residuals in the guide. No
harness cell moves.

- **Claude Code**: supported. It is rendered at `start`, and again at
  every relaunch through `finish_launch_plan` (revive, restore, restart,
  turnover), so the hook always names a live agentctl.
- **Codex, Muse, agentcloud, Unknown TUI**: none. A profile that sets the
  key for another harness is refused at load, and the Python edition
  refuses to launch any lean profile.
- **Headless**: Claude only. It is rendered at every wrapper launch, like
  the no-MCP arguments. A takeover's interactive session is the owner's
  own and is not lean.

### Command guard (`command_guard`, #2994, roots #2999)

An opt-in Claude launch-profile key (`command_guard: true` in
`rs/agentctl/src/profiles.rs`) renders a PreToolUse hook
(`rs/agentctl/src/command_guard.rs`, the hidden `command-guard-hook`,
ending in `|| exit 2`) refusing process substitution, `/dev/` device
paths, a filler `| head -0` (with its `-n 0` / `--lines=0` forms), and
Read/Write/Edit under `/dev/`. The object form's explicit
`protected_roots`/`allowed_roots` (#2999, no root or home default)
also refuse an ordinary recursive walk (`grep -r`, `rg`, `ugrep -r`,
`find`/`bfs`, `du`) at, above or unallowed under a protected root,
the lane's registered own folder embedded at render time; lexical
literal roots only, with a `cd` earlier in the command, dynamic
roots, `du --files0-from` and the module's other named residuals.
`2>&1` is never refused. The scan is
shell-aware for quotes, comments, escapes, heredocs, substitutions,
arithmetic and a nested `bash`/`sh -c` behind shell grammar and the
common wrappers; variables, `eval`, scripts, a relative device path,
another wrapper, symlinks and the rest of the module's named residuals
make it an accident guard, not a security boundary (and a device path
in a `case` extglob pattern, a multiline `!(b|/dev/null))` included,
refuses although it only matches text). A guard-only launch
renders `REGISTRY/command-guard-settings/NAME.json`; with
`coordinator_lean` both hooks share the lean file. A real launch reads
the operator's `--settings` from the current profile, so restart, revive
and the headless wrapper keep them beside the hooks (a named profile
that cannot be read or is no longer defined refuses every real launch), and the revive candidate comparison checks
the settings unit separately from the rest (guard-only keeps its MCP
arguments).

- **Claude Code**: supported, at `start` and every relaunch through the
  one renderer. Interactive and headless (below). A takeover's
  interactive session is the owner's own and is not guarded, as it is not
  lean. The Python edition parses and reports the key and refuses to
  launch or relaunch it.
- **Muse**: none, and the route is a plugin, not a settings file. Muse
  has plugin hooks with trust, and agentctl already approves exact hook
  capabilities through `muse plugins list` / `inspect` / `approve`
  (#1972, above), but it installs no per-launch plugin. A follow-up would
  have to author and version a bundle, install it with `muse plugins
  install <path> --scope user|project`, approve its exact
  `plugin:<id>:hook:...` capability at its current definition hash, and
  enable it — and first prove an isolation unit finer than those scopes:
  a user-scope enabled plugin loads in future sessions generally and a
  project-scope one in that project, so guarded and unguarded lanes
  sharing either would share the guard, and enable/disable would race
  concurrent launches. It must also carry the agent and registry into
  the hook (no per-launch hook arguments are known here, so a bundle per
  agent or a proved environment interpolation), re-approve whenever the
  bundle or the agentctl path changes the hash without weakening the
  #1932 decline-by-default answer for other hooks, clean up with
  `disable`/`remove` only when no live lane still needs it, map Muse's
  tool names and hook input fields, and prove the headless transports
  load it. Until that isolation is proved, the key refuses at load.
- **Codex**: none. This repository has no Codex hook install path and no
  per-launch settings file to render into, as Claude's `--settings`
  gives it; the installed CLI's plugin route installs from a configured
  or remote marketplace (`codex plugin add PLUGIN@MARKETPLACE`), with no
  local-bundle form in its help. A follow-up must first prove a
  per-profile isolation surface (a config override, a per-lane Codex
  home, or project config) that mutates neither the user's global config
  nor the repository for other lanes, then Codex's hook event, tool
  names and input schema, its trust step, and that a deny holds under
  the profile's bypass flag. The key refuses at load meanwhile.
- **agentcloud, Unknown TUI**: none; refused at load.
- **Headless**: Claude only, rendered at every wrapper launch through
  the same renderer as lean.

### Launch-argument overrides (`agentctl set --args`, #2558)

`agentctl set NAME --args/--add-arg/--remove-arg/--clear-args` records a
per-agent override of the launch profile's argv, applied at the next
launch or restart (never forcing one) by every relaunch path through one
renderer (`render_relaunch_arguments` in `rs/agentctl/src/subagents.rs`),
which re-checks the stored override. Only an allow-list may change
(`check_set_allow_list` in `rs/agentctl/src/profiles.rs`): the strict-MCP
pin and the harness's own effort form, which moves into the record's
reasoning effort. Supported for profiled interactive records with a launch
spec, and for headless records; other kinds refuse by name. The Python
edition reads and status-reports the override and refuses the Rust-only
renderings by name; only the Rust edition writes one.

- **Claude Code**: supported — `--strict-mcp-config`, `--mcp-config <private file>` and `--effort`.
- **Codex**: partial — the effort form only (`-c model_reasoning_effort=…`).
- **Muse**: partial — the effort form only (`--reasoning-effort`).
- **Unknown TUI**: none — nothing is on its allow-list.
- **Headless**: Claude, Codex and Muse, with the headless adapter's own
  argument check — which for Codex is the check that refuses approvals,
  a sandbox and trust, and leaves TUI arguments off with a warning, so an
  override can't smuggle one of them back in at the next launch.
  Antigravity has no allowed unit, so `set` can change nothing there.

### Strict MCP pin (`strict_mcp_config`, #2558)

A Claude launch profile may pin its MCP servers to one config file
(`strict_mcp_config`, an absolute path checked at load and existing at
every launch); agentctl renders `--strict-mcp-config --mcp-config <path>`
at start and at every relaunch, replacing any earlier pin.

- **Claude Code**: supported.
- **Codex, Muse, Unknown TUI**: none — the key is refused at load for any
  other harness.
- **Headless**: Claude only, through the same renderer.

### Transient-failure recovery; stalled-goal resume

The two smallest divergences, kept as rows so they cannot hide:

- **Transient recovery** (an opt-in continue prompt after a verified
  availability failure): **Claude Code and Codex only**
  (`transient_recovery` in their adapters). Muse and Unknown: none.
- **Stalled-goal resume** (typing the harness's native resume command
  when its goal stalls): **Codex only** (`/goal resume`,
  `stalled_goal_resume` in `rs/agentctl/src/harness/codex.rs`). Every
  other harness: none.

### Team-pinned services (#3109)

Harness-neutral services code with no per-harness branch
(`rs/agentctl/src/services/pinned.rs`, the marker in
`rs/agentctl/src/services/turnover.rs`, team links in
`rs/agentctl/src/services/prune.rs`). `services team-pin` deploys one
registry from its committed submodule gitlink, refreshes only that
registry's units on this host with their outbound helpers, and flips
the team's `current` link
last; host-wide turnover leaves a marked registry alone. Every cell
is partial for the same reason: the snapshot carries agentctl, the
Slack plugin, and the Slack outbound helper, while wrkslots and the
other tools stay uncovered on #3109 team-pinned-agentctl. A running
agent's PATH also doesn't change in place. New agents need
`launch_env`, agents that already use `BASH_ENV` see an edited team
env file, and the rest relaunch.

- **Claude Code, Codex, Muse, Unknown TUI**: partial — bridges,
  watchers, the watch, and restore move whatever harness they serve,
  and the team CLI is the same binary.
- **Headless**: partial — an active wrapper refreshes when idle, and
  a busy wrapper blocks the `current` flip rather than being cut
  short.
- **Python edition**: none, as with every `services` command; it
  refuses the command by name.

## Where the owner would be surprised

1. **The stuck-paste backstop is not harness-agnostic yet.** It grew up
   Claude-first; Muse got it in #1546; an unrecognised TUI gets a
   report, not a rescue. #1560 is making it general now.
2. **No TUI approval reaches chat, and by default no approval reaches
   anyone.** Since #2421 a recognised Claude permission prompt or Muse
   command approval is refused by the watcher after 60 s and a headless
   prompt is denied by policy after 3 s; only a profile or registry that
   sets `permission_prompts: "report"` or `approval_timeout_s` keeps a
   person in the loop. A Muse peer dialog, a Codex or an unknown-harness
   prompt is still only reported.
3. **`agentctl adv delivery answer` does not answer Muse.** Muse forms are detected
   so status can say blocked; answering them is refused by design.
4. **Headless Codex can't be steered, approved or turned over, and no
   live turn has completed yet.** `start --mode headless` now runs
   Claude Code, Codex, Muse, Pi and Antigravity under one wrapper (#1233
   headless-codex), but Codex runs one `codex exec` per turn, so an
   urgent message waits for the next turn, approvals and turnover
   refuse by name, takeover is Claude's alone, and a profile that
   selects its gateway through `env` can't run headless at all. The
   2026-12-21 smoke saw a thread start and a resume repeat it while the
   gateway stayed silent, so the rest rests on a scripted fake.
5. **Effort levels are three different sets.** `ultra` exists for Codex
   and Muse but not Claude Code; `none` exists only for Muse; a level
   copied from one harness's profile to another can be refused.
6. **Muse session identity is discovered, not assigned.** Claude Code
   gets its id before launch; Codex and Muse ids are found afterwards
   from files the process holds open, and a Muse conversation cannot
   be resumed by an id agentctl chose.
7. **Codex idle is agentctl's own call.** The terminal host's bundled
   Codex rules never report idle, so agentctl settles it from the
   composer and footer — the same footer whose 0.169 form currently
   breaks Codex sends (#1553).

## Pi

Pi 1.10.0, in the Rust edition only (#3126 agentctl-pi-driver for the
pane and the cloud driver, #3128 agentctl-pi-headless for RPC). The
adapter is `rs/agentctl/src/harness/pi.rs`, the shared session reader
is `rs/agent-harness/src/pi.rs`, and the RPC adapter is
`rs/agentctl/src/headless/pi.rs`. Facts came from `pi --help`, Pi's
bundled session-format, RPC and security references, disposable live
panes, and live RPC probes that made no model call. No full live
wrapper run or live cloud session has happened yet, and the rows below
say where that matters.

| Capability | Pi pane | Pi headless (RPC) |
| --- | --- | --- |
| Launch, model, effort | supported | supported |
| Session identity, resume, revive, restart | supported | supported |
| Send and delivery receipts | supported | supported |
| Follow-up while working | partial (opt-in, unproved) | supported (steer) |
| Interrupt a running turn | partial | supported |
| Composer / draft detection | supported | n/a |
| Busy / idle detection | supported | supported (event log) |
| Approvals | none needed; dialogs wait | none; dialogs cancelled |
| Forms / questions (`prompts`, `answer`) | none | n/a |
| Trust dialogs | supported (`--approve`) | partial |
| Transcript, reply harvesting, watcher | supported | supported (typed events) |
| Takeover / handback | n/a | none, refused by name |
| Skill installation | supported | n/a |
| Boxed launch, masked paths | none | partial (slot: cgroup only, userns refused by name, #3328; masks none) |
| No MCP servers | supported (`--no-mcp`) | supported (`--no-mcp`) |
| Harness switch in place, replace | none, refused by name | n/a |
| One-time orientation | supported (the generic start) | supported (the generic queue) |

The details a reader needs before trusting a cell:

- **Launch and effort.** Herdr already reports the `pi` kind, so a pane
  needs no custom-process identity. Structured model and effort map to
  `--model` and `--thinking`, with agentctl's `none` translated to Pi's
  `off`, because Pi silently reads `none` as `minimal`. Raw
  `--thinking` and raw session selectors refuse beside the structured
  fields in both editions.
- **Sessions.** agentctl assigns the id (`--session-id`), resumes with
  `--session`, and reads the JSONL from the working directory's own
  group under the sessions directory. An id that exists in several
  groups, with nothing to choose between them, finds no transcript
  rather than proving a delivery from another directory's session.
  `PI_CODING_AGENT_DIR` and `PI_CODING_AGENT_SESSION_DIR` move the
  lookup with the launch.
- **Receipts.** A transcript receipt matches the whole decoded user
  message exactly, in either content form Pi writes, at or after the
  send. Headless recovery proves an input by that same exact prompt,
  since Pi never records the caller's input id; a combined batch
  therefore fails closed, as it does for Muse serve.
- **Working, drafts and interrupt.** The `Working` rule is Pi's only
  running-turn row, so the adapter, `turn_state` and the submission
  markers all share one predicate. A live offline pane proved Escape
  preserves a draft, and a real turn interrupted with Escape showed
  `Operation aborted` with an empty composer. The urgent-interrupt
  path now sees the turn and the draft, but nobody has run
  `send --urgent` against a live Pi pane, and whether Pi steers or
  queues a typed follow-up is likewise unproved, which is why
  follow-ups stay opt-in. The second Enter and the stuck-paste
  backstop run through the generic verified-submission code; a bare
  Enter on an empty Pi composer has not been verified harmless live.
- **Approvals never wait headless, and can wait in a pane.** Pi does not
  ask before tool calls, so no bypass flag exists to require and
  `--approve` is project trust only. Over RPC an extension dialog does
  block, and the prompt's own response waits behind it — a live probe
  with Pi's demo extension showed exactly that order — so the adapter
  answers every dialog at once with a cancellation, approvals stay off
  however the profile or command line spelled them, and the default
  unit runs without `--no-approvals`. In a pane agentctl answers no Pi
  forms, so a question tool can park a turn until a person answers; a
  profile that does not exclude `ask_question` carries that warning.
- **RPC lifecycle.** `get_state` opens the session, a mid-stream input
  steers, a queued input starts when Pi writes its exact user message,
  a handled extension command settles instead of holding the wrapper
  busy, a refusal returns the input while a run streams and ends it at
  idle, `abort` answers the waiting interrupt caller, `/compact`
  becomes the compact command, and `agent_settled` ends the turn.
  Fake-RPC fixtures cover each of those, and the live probes covered
  `get_state`, dialog cancellation, `handled`, `abort` and thinking
  levels. A disposable wrapper with a real model turn — brief, reply,
  urgent steer, interrupt, restart and recovery — still owes proof.
- **What is not there.** Forms, goal commands, transient-failure
  recovery, stalled-goal resume, coordinator-lean and strict MCP pins
  are none. Boxed and masked launches have no declared Pi form and the
  launcher's sandbox step is unproved inside either namespace, so
  neither is claimed. Root slot relay does not list Pi. Takeover
  refuses a Pi record by name, because its holder runs Claude Code.
  Harness switch in place (#3090) and replace (#3137) landed for Muse,
  Claude Code, Codex and agy while Pi was unlanded, and Pi does not join
  either list here: both refuse a Pi record and a Pi target profile by
  name, because nobody has proved the exit, draft and fresh-session
  steps against a live Pi pane. Restart, revive and the stop-time
  native-session capture (#2731) do list it.


## The Python edition

The Python edition (`py/agentctl/`) still ships and is kept in
differential lockstep for the interactive core, but it is not identical:

- Lifecycle-lock ranks (#2834) are **ordinary only** here: every Python
  lifecycle lock and layout migration defers to both gates in the same one
  acquisition as Rust — both layouts' gates checked across both lock
  attempts, no lock held while sleeping, a move that went first leaving the
  layout-2 lock held, and the same 300 s continuous deference cap — so the
  guarantee is complete for both current editions within its bounds. Python
  has no urgent or watcher sender, no waiter record, no drain yield, and no
  main-lock deadline: a contended lock polls every 10 ms with no total
  bound, and a holder never yields between probes. Its counted, reentrant
  holds stay (#1723): a set already held whole checks no gate, and a partly
  held set checks the whole gate set. The waiter `rank` key needs no Python
  reader.
- Multi-agent chat bang commands (`!who`, `!@NAME`, `!end`) are
  **Rust-only**; Python chat remains a single-coordinator bridge.
  `!nobots` (#3171 chat-nobots-token) isn't one of them, and both
  editions honour it: the exact token anywhere in a message leaves no
  request, reaction or delivery on a live, rescanned, bound or polled
  path, with Rust's bundled Slack and Discord providers dropping it
  before a stranger becomes a textless rejection. Only Rust has a
  `!help` list to publish it in. No harness cell moves, since nothing
  here reads a screen. The `!who` chart places every lane by the
  control tree in this edition
  alone (#3127): the designated coordinator roots it, a lane whose
  manager edge does not resolve hangs under the coordinator, an
  authorized cycle nests from the member the derivation cut it
  at with no header of its own, a nominal one finds nobody, and
  no legend line stands
  above the chart. The chart holds the current agent's subtree alone
  (#3197) — a bound thread's agent, else the channel's own — with
  its footnotes as their own paragraph. A chart line carries
  `· departing` and then `· finished (KIND)` where those stand,
  and the detail view says `- finished: KIND`; neither reads a
  screen, so neither moves a cell. Chart placement reads
  registry records rather than a harness screen, so no harness cell moves. The
  bind guard's chat commands (`adv chat open-thread` restriction, `adv chat
  bindings`, `adv chat unbind`, token routing at admission; #2839
  agentctl-bind-guard) are Rust-only with them, but `rename`'s
  chat-binding guard (#2818 agentctl-rename-binding-guard: scan,
  refusal, `--move-bindings` / `--end-bindings` in the shared rename
  journal, bridge notices) is mirrored here, because rename is
  interactive core and a Python rename must not strand a Rust bridge's
  bindings. `adv chat binding-health` and its published file (#3056
  chat-binding-health) are Rust-only with the bridge, and
  `adv chat rebind-thread` with its `rebind.json` journal (#3058
  chat-rebind-thread) is Rust-only the same way; a Python rename
  ending a binding stamps the same advisory `ended_at_millis`. Chat
  authorship and the binding wake (#3060 chat-authorship-events) are
  Rust-only too. Python has no producer, sink, schema, or fixture. A
  standing notice file a Python rename queued is unknown. A lost or
  corrupt file, or a crash before queueing, regenerates in Rust from the
  pending source as a binding notice with that row's id.
  `adv chat deregister` (#3085 chat-bridge-deregister) is Rust-only;
  Python refuses it with exit 2. Its chat mutations still take
  `.mutation.lock` shared for the whole operation, and discovery and
  the rename guard report a claimed journal as unchecked, a valid
  complete one included.
- Verified submission covers **Claude Code and Codex only**
  (`VERIFIED_HARNESSES` in `py/agentctl/submission.py`); its form
  adapters are likewise Claude and Codex only
  (`py/agentctl/harness_tui/`). Muse delivery refinements land in the
  Rust edition first.
- The transcript proof before filing a delivery failed (#1882
  agentctl-false-failed-deliveries) is **Rust-only**: a Python drain
  still files a screen-unverified delivery `possibly_submitted` without
  asking the harness transcript. See the delivery-receipts row.
- The lower-region recovery for an unparseable composer (#1683) covers
  the prompt being delivered (`_region_match` and `_flush_region_draft`
  in `py/agentctl/submission.py`, Claude Code and Codex), as does the
  delayed re-check after a verified submission (`_recheck_after_verify`
  there, `recheck_submitted` in the Rust edition); recovering any
  typed draft, and the stale-composer clear, remain Rust-only. The
  pane-lock hold bound is summed from the phase timeouts in both
  editions (`SubmitTimeouts::hold_bound`, `hold_bound_seconds`). The
  doctor and status warning for a terminal another registry also
  records (`terminal-shared-across-registries`, #1683) is mirrored
  here: both editions read the sibling registries named by
  `restore.json`.
- The text rule for control and direction characters (#2804) is
  **Rust-only**: a Python drain still refuses a prompt holding ESC or NUL
  before typing (`py/agentctl/submission.py`, the Muse paths in
  `py/agentctl/subagents.py`), keeps it pending, and holds the prompts
  behind it; it neither files undeliverable prompts nor writes
  `raw_text`. A queue shared with a Rust drain gets shown text from Rust
  senders, which a Python drain types as it is. See the
  control-characters row.
- A proved bare slash command (`send --raw-slash`, #2838) is Rust-only:
  this edition always stamps slash-shaped text as attributed text,
  refuses the flag by name with exit 2 before relaying, migrating or
  queueing anything, and refuses to drain `inbox.v2/` or a `raw_slash`
  document (`py/agentctl/cli.py`, `queue_lane_refusal` in
  `py/agentctl/agent.py`). See the proved-raw-slash row.
- Message pacing (#3131) is Rust-only: the watcher drains space
  updates and blockers for every interactive harness alike, the
  Muse and Claude Code retry chooses a prompt pacing allows with
  the owner's first, and owner provenance never waits. `agentctl
  adv delivery pacing` reads the telemetry back for every harness alike, since it
  only reads rows and queue receipts. This edition refuses `--tier`
  and `pacing` by name and paces nothing.
- Relationship addressing (#1904: `send --to-manager`, `send
  --to-children`, and the `skip-level` sender-header field, all computed
  from `managed_by` in `rs/agentctl/src/subagents/control.rs`) is Rust-only,
  like the `manage` and `tree` commands it builds on, which this edition
  refuses; its plain `send` keeps the unmarked header.
- The #2421 permission keys (`permission_prompts`,
  `permission_deny_after_s`, `approval_timeout_s`) are validated at load in
  both editions, but only the Rust edition acts on them: this edition has
  no `watch-agents` sweep and no headless Claude.
- Pi profiles load and are checked here, cloud `pi` driver included,
  but only the Rust edition launches Pi: the public profile says
  `requires_edition: rust` and a Python start refuses by name
  (#3126 agentctl-pi-driver).
- Its headless workers are a different mechanism — resumable Codex, AGY,
  and Muse structured turns driven per turn by a runner with a
  presentation terminal (`py/agentctl/foreign/`, `adapter:
  turn-runner`), not the Rust wrapper's queue, event log and control
  socket. That matters most for Codex, since both editions now answer
  to `--mode headless --harness codex` and they don't mean the same
  lane: the Python one appends its own bypass flag, takes no effort, no
  harness arguments, no `--resume` and no slot, while the Rust one
  requires the bypass and carries all four. This edition can't run a
  `harness-wrapper` record of any harness, Codex included. Its ordinary
  loader refuses that adapter, so a command naming such a lane refuses
  rather than driving it badly, and `repair` names the record class
  instead of leaving the loader's wording to explain it. Registry-wide
  scans, `doctor` and the session census still read those records,
  because a scan that skipped a wrapper lane could hand its thread to
  another lane and never show its own row. The user guide's edition
  table and the CLI help both say this plainly; the matrix's Headless
  column is the Rust meaning.
- The #1934 restore work is Rust-only: Muse session capture from the
  held session directory at start/promote, the
  `doctor --repair-native-sessions` backfill, restore's partial-report
  resume, and publishing a live retained revive candidate. The Python
  edition has no restore command, discovers a Muse session by newest
  journal naming the cwd at revive, and keeps the manual
  retire-stale-registration plus adopt recovery for interrupted
  revives.
- The one-time orientation is mirrored, within what this edition
  starts: a fresh interactive brief and a turn-runner brief each carry
  it once, a slash brief goes bare with the text queued or sent as the
  next numbered turn, and `agentctl orientation` answers blanks for an
  unknown caller. The local bytes match Rust for the same inputs, cross
  pins the literal, and `done_markers` reads with the same bounds and
  fallback (`py/agentctl/orientation.py`). A Python start names the
  proved caller, else the designated coordinator where it's reachable,
  because this edition records no manager edge; the command does read
  the role-effective tree where a chain stands, so a nominal manager
  isn't named, and both see headless and cloud records, so a headless
  coordinator can be named. The 120 KiB start
  limit is new here and covers interactive start briefs only, since
  the turn-runner hands numbered turns to its runner; that runner also
  refuses a raw Muse selector, so its starts really are always fresh.
  Replace, turnover, cloud, the wrapper and a fresh revive plan are
  Rust paths here, since a Python revive resumes, although finishing a
  Rust journal honours its teaching and carry. That last split is enforced
  now rather than assumed: a new Python plan refuses a `fresh_revive` mark
  it didn't journal, by name and pointing at the Rust revive, because its
  revive would resume the old conversation and the finish would then teach
  it as fresh from the stopped record's mark. A journal Rust already wrote
  still finishes here where no restart journal or coordination makes
  the lane Rust's, and the mark fallback for a journal with no `fresh`
  field needs the candidate's agreement in both editions, so a candidate
  that asserted the old conversation isn't taught while an older Rust
  candidate and a harness that mints its own ids still count as fresh. This
  edition refuses a standing switch or replace journal too. On its own
  that journal blocks the revive plan and `revive --all` and refuses a
  restart before the session checks, with the Rust rerun and its
  inspected escape named; beside a pending revive, though, the
  neighbour fence runs first and its words only say to rerun that
  restart, switch or replace with the same flags in Rust, with no
  profile, token, inspected escape or handoff note. It refuses
  `--orientation-inspected` itself either way.
  It has no recovery ladder and no candidate abandonment, a duplicate
  journal keeps fencing it, and it retires no superseded switch or
  replace copy either (#3437 replace-custody), by decision rather than
  by omission: strict attribution needs the token-lineage scope
  judgement retirement does, since attributing a copy by name alone is
  what the Rust scope refuses for third records and strangers, so this
  edition names no custody ids for one and its fence fails closed and
  mutates nothing, leaving the journal where a Rust owner route will
  report its prompts. Its restart-journal refusals say conditionally
  that a Rust revive, restart or switch rerun of the lane the journal
  names retires such a copy and reports it, which matters where the
  refused name stands only as a replace's `new_name`. The handoff pair
  is the one judgement it does make, because two documents in hand need
  no lineage, strictly at exactly one handoff: it deletes nothing, so a
  second handoff fences here until a Rust rerun finishes it. Its
  explicit promote refuses while
  naming the owed handoff and the Rust rerun. Carrying isn't draining,
  though: once a queue holds `inbox.v2/` work this edition won't drain it
  at all, the `inbox/` teaching included, and everything stays pending for
  a Rust drainer, which is why merging two pending lanes into their
  canonical lane is Rust's job alone. A copy landing in `inbox.v2/`
  between this edition's lane check and its claim refuses the same way. `herdr-subagents`,
  `reset`, attach-self and `anchor --new-conversation` stay untaught.
- `agentctl adv delivery receipt NAME ID` is real in this edition now,
  through the same reader as `status --message`, `--json` and exit
  statuses included (`py/agentctl/cli.py`, `py/agentctl/sessions.py`).
  It covers an interactive or tmux queue and its archive, held copies
  included, and it refuses the rest by name with the remedy that fits:
  a Rust wrapper or cloud record points at the Rust edition, while a
  turn-runner lane says its numbered turns carry no message id. It
  judges the newest archived generation, so an agent that became a
  wrapper lane won't answer from an older interactive one. A printed
  `receipt` field keeps the old `agentctl receipt NAME ID` spelling in
  both editions, as printed exact commands do, so the cross differential
  compares that field exactly rather than normalizing it.
- The #3402 clean-environment seam is mirrored for the interactive
  core, within what this edition starts. A pane harness resolves from
  an `AGENTCTL_<KIND>_BIN` override for any harness, then `PATH` —
  absolute entries only, and a directory or binary somebody else can
  write to is skipped rather than refused — then the fixed locations,
  the named home before the account home; that reaches the Muse pane
  and the root-slot relay's Claude Code and Codex alike, in the Rust
  edition's error words. A Herdr executable that isn't there, or a Muse
  pane harness nothing resolves, refuses a start by name before a slot
  query, a workspace probe, a pane or a record; Herdr starts its native
  Claude Code and Codex kinds by name, so their binaries aren't the
  preflight's business in either edition, and a launch that really
  starts and then fails keeps its record in both. This edition renders
  no settings file, has no tmux interactive backend and finds a bare
  Herdr name in the fixed locations rather than on `PATH`, so those
  halves stay Rust's. `list` and `status` say nothing about tab
  gardening — no object, no warning, no probe attempted — on a host
  with no `systemctl`, no foreground watch and no pin, while a pin, a
  foreground watch, or a `systemctl` that's there and failing keeps its
  object; `tabs check` and the automatic timer's start warning are
  Rust's, since this edition installs no runner. A bare revive, dry run
  included, names `revive --archived` where stop left an archive and
  says to run it with the Rust edition, and an explicit record pin reads
  at the top level of a status or list row in every record shape, a
  nested record's `extensions` included. The headless halves don't
  reach this edition at all: the detached wrapper where no `systemctl`
  stands, `wrapper_launch`, `--pinned` and a profile's `pinned` on a
  wrapper lane, the console tab and the stop note all belong to the
  Rust wrapper above, not to the turn-runner.
- Where the two editions disagree, this matrix records the Rust
  edition, and the disagreement itself is a cell to fix, not a detail
  to omit.

## agentcloud

A remote agentcloud session has no local screen at all: it takes prompts
through its journal, and the driver inside the session (Claude Code,
Codex, Muse, or Pi over Pi's RPC mode) is chosen at creation
(`rs/agentctl/src/harness/agentcloud.rs`, `CLOUD_DRIVERS` in
`rs/agentctl/src/subagents/cloud.rs`). Hosted tool approvals have no
create flag, so an unattended cloud Pi still needs the platform's
answer; agentctl neither invents a flag nor claims the session cannot
wait.
It supports send, status, read, wait, stop, attach, pause, resume, and
final-output; it has no composer, no turn to interrupt, no takeover, and
the watcher skips it. Plain and live `set-model` refuse it, because
recording and restart do not patch the cloud session model (#2988
agentctl-live-model-change). `send --raw-slash` refuses it before
anything is queued (#2838); slash-shaped `send` text, `/goal` included,
arrives attributed under the sender header and is not interpreted. It is deliberately not a matrix column — its
support is defined by that list, not by the screen-driven rows — but any
change to it still updates this section under the same rule. A fresh
cloud start with a brief does get the one-time orientation, though, with
the cloud paragraph that admits nobody is watching: the verdict word and
the whole report belong in the reply a person reads. A goal, several
lines included, and a single-line slash brief travel bare, with the
teaching as a separate send after a brief agentctl can prove went, and
no teaching after a withheld or failed goal. The size check counts the
first input, orientation included, before any session exists. That
refused-goal strictness belongs to the cloud: in a local queue, a
filed, cancelled or missing brief releases its teaching. A briefless cloud start teaches nothing,
and `agentctl orientation` still answers a cloud record with the cloud
text.

Chat authorship (#3060 chat-authorship-events) stands here too. Capture
names the bridge target named in configuration, with no generation. The
bridge reads a cloud target's replies from the session's own history, not
a screen (`rs/agentctl/src/chat_transcript.rs`). A command names a proved
cloud caller only where no record pins the process and exactly one cloud
record matches the session word, over every record (`rs/agentctl/src/cli.rs`,
`rs/agentctl/src/subagents/control.rs`). Ancestry outranks the word; an
unreadable record or consulted duplicate is unknown. A generation marker
rides where that same record holds a token. The session word is not a
cryptographic claim. Nothing verifies the resolved registry is the
bridge's. A session no record matches names no cloud agent, never the owner.
Trace is absent, because no transcript or event log stands for the driver
to follow. A stamp proves no session or pane liveness.

## Claims the code does not back

Docs and skills checked against the code above on 2026-11-15. Each claim
below is stated, or plainly implied, somewhere a reader trusts, and the
code does less:

1. The agentctl skill lists `agentctl adv delivery answer NAME --option N` among the
   ordinary commands with no harness qualification
   (`py/agentctl/AGENTCTL_SKILL.md`). For Muse it always refuses; for
   an unknown TUI there is nothing to answer. The skill now points here
   for the per-harness truth.
2. The skill's `agentctl send` summary describes delivery while working
   as one behaviour ("interrupts the turn and submits the queued input
   instead of anyone pressing Escape and Enter by hand"). In the code
   the three harnesses do three different things — Claude Code waits
   for a tool boundary unless opted in, Codex queues itself, Muse
   steers — and an unknown TUI takes no follow-up at all.
3. The Python CLI's `start --mode headless` help used to name Codex and
   Muse headless alongside the Rust headless agents, as if `--mode
   headless --harness muse` were one feature with two editions. They
   are two mechanisms with different contracts (see above). This entry
   also claimed for a while that the Rust edition refused every harness
   but Claude, which stopped being true as Muse, Pi, Antigravity and then Codex
   joined the wrapper; the help, the guide's edition table and the
   Python refusals now name the turn-runner at the point where a reader
   would otherwise assume the wrapper (#1233 headless-codex). The
   remaining blur is the command line itself, since both editions accept
   `--mode headless --harness codex`.
4. Nothing before this document said the stuck-paste backstop, TUI
   approval relay, and `answer` for Muse were missing. The absence was
   discoverable only by reading adapters — which is the gap this
   matrix exists to close.

No guide sentence was found that claims a capability the code lacks
outright (a named command that does not exist, a flag that is refused
everywhere); the divergences above are omissions and edition blur, and
they are recorded here rather than silently corrected in the guides, so
the next reader can watch them close.

## Keeping this current

The rule at the top is the whole maintenance plan: the commit that
changes a harness's support changes this file. Reviewers check for it
the way they check for a test. When a lane's work changes a cell —
#1553 (Codex footer), #1560 (general backstop), #1234 (headless Muse)
as of this writing — whichever lands later updates the row in its own
commit and says so in its issue's Notes.
