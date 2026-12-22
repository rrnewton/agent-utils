---
title: 'agentctl-cli-slice3: a project glance, honest doctor remedies, and compatibility pointers'
status: open
priority: 1
issue_type: feature
assignee: mu-shadow
labels:
- agentctl
- cli
created_at: 2026-12-21T19:48:09+00:00
updated_at: 2026-12-21T19:48:09+00:00
---

# Description

[galaxy-preview mu-shadow] Slice 1 (#3350 agentctl-cli-slice1) grouped the
help and slice 2 (#3351 agentctl-cli-slice2) tiered the surface, and both
left two everyday questions harder than they should be. "What's running in
this project?" has no short answer, because `status` demands a name and
`list` prints every record in full. "Doctor found something, so what do I
run?" has no answer at all for most findings. This slice answers both, and
it gives the three compatibility entry points honest help instead of
pretending each one is a drop-in alias.

The order comes from a disjointness check rather than enthusiasm.
Agentctl's slices 1 and 2 are on the main branch, so slice 3 doesn't stack
on anything and it finishes the plan that calibrates the other tools'
cleanups. When this lane started, #3352 farmd-cli-slice1 and #3353 farmd-cli-slice2
were still stacked drafts, so a farmd slice 3 would have compounded their
rebase debt; both landed while this slice was being written, and the
second of them was this slice's original base. The Antigravity and Codex
headless work (#1233 headless-codex), a typing repair and the farm reaper
then went ahead of it, so the landed form is that one commit replayed over
all of them; the replay moved no CLI code, because none of them added a
doctor finding and the glance still summarises whatever rows `list` probes. Wrkslots and the
validation scripts both have active work in exactly the files their CLI
slices would touch, so they'd collide rather than proceed. Dagrun is the
clean runner-up and it can follow, but agentctl goes first because the
plan uses it as the calibrator and this slice is small.

A recount at the starting commit confirmed the surface still matches the
tier tests, since the work since slice 2 didn't move or add a command.
Rust pins 50 visible top-level commands plus `adv` and `help`, 37 moved
commands, four hidden protocol commands (five after the Codex relay), and a chat split of 10 plus 30
with one hidden helper. Python pins 57 registered commands, 18 moved,
four refused by name plus `idle`, 25 names it doesn't know, and a chat
split of seven plus five. The plans' counts were sizing, so those pinned
numbers are the ones worth quoting.

The number 3354 is surveyed fresh, not inherited. After a fetch, 1,744
refs held 3350 through 3353 as the only issue files in range, 16,277
commit messages cited nothing from 3354 through 3450, 6,249 unique issue
blobs and all 382 registered worktrees held nothing past 3353, and the
in-flight claims on disk held no 3354 claim. The one refname hit in range
pins a commit rather than claiming a number, and I read it to be sure. If
an in-flight claim exists that none of those sources holds, the lane takes
the next absent number instead, and nothing else here moves.

Two earlier decisions constrain everything below. The defaults for
`list`, `status NAME`, `doctor`, and `read` stay byte-identical because
live scripts parse them, and the old spellings stay hidden aliases with
rendered units and persisted prompts keeping the old form. Slice 2 landed
the same day as the audited commit, so alias removal isn't close to due.

`read --since-send` doesn't ship, and this issue closes that question on
evidence rather than leaving it open. The plan made the flag conditional
on the delivery record, and the record says no. A queue item carries when
it was queued, when delivery started, when it was confirmed, a paste
label, and what proved delivery, but it carries no transcript offset, no
scrollback position, no turn number, and no event sequence. `receipt` can
say when a prompt was confirmed and how strongly, which isn't the same as
saying where the answer starts.

Each backend fails the question differently, which is why a universal flag
would be dishonest in most of its cases:

- Interactive `read` is a pane snapshot, and the transcript-proof
  adapters return only a static evidence sentence, never an entry or an
  offset. Slicing scrollback by timestamp, or by searching for the prompt
  text, would guess whenever the pane redrew, compacted, or held an
  identical earlier prompt.
- A cloud read offers the durable final reply or the viewer terminal, and
  neither is addressed by a send.
- The turn-runner already has the honest version in `read --output
  since_turn --since-turn N`, because its transcript carries turn markers.
  A send doesn't return the turn number, so mapping a message id onto one
  would still be new state.
- The headless wrapper is genuinely close, since its events have a stable
  sequence and a causation naming the queue item, and `tail --since SEQ`
  does exactly the right thing once somebody knows the sequence. The queue
  item doesn't record it, though, and the log isn't indexed by queue id,
  so finding it means scanning segments that retention allows to grow
  very large.

The headless version deserves its own issue if the owner wants it. Its
proper shape is the wrapper stamping the sequence into the processed
record, with the crash window between the transition and the event
decided deliberately, not a read-time scan bolted onto a CLI cleanup.

The aliases don't move either. The release cycle hasn't run, rendered
units and prompts still speak the old spelling on purpose, and the caller
grep that slice 2 required includes timers and units on other hosts, not
just this checkout.

# Design

- Bare `agentctl status` becomes the project glance in both editions, and
  `status NAME` doesn't change at all. No caller can be parsing an
  invocation that currently exits as a usage error, so the glance is free
  to follow the shared contract rather than inheriting `status NAME`'s
  JSON default. It summarises the rows `list` already probes, because that
  probe already bounds each agent, preserves an unreadable record as its
  own row, and uses the owner ordering. A second fleet probe inside
  `status` would only be a second place for those promises to drift, and
  the glance inherits the editions' existing parity limits the same way.
- The default is short human text: the registry, the counts, and one
  compact line per agent. `--json` prints `agentctl-project-status/v1`
  with `registry`, `counts` (`total`, plus `by_agent_status` holding only
  the statuses that actually stand, in name order), `tab_hygiene`, and
  `agents` in the owner ordering `list` returned, with nothing re-sorted.
  The glance needs its own schema instead of borrowing
  `agentctl-status/v1`, which names one agent's record. Each handler
  returns from its own arm, so a shared tail can't quietly stamp the
  single-agent schema or lose the exit code.
- A compact row carries `name`, `agent_status`, `lifecycle`, `harness`,
  `adapter`, `slot`, `queue`, and `record_error`. The queue is one
  `{pending, inflight, failed}` object or `null`, and the null matters:
  an interactive row proves its counts from three arrays, a headless row
  from three `queue_state` counts, and a partial, cloud, timed-out, failed
  or unreadable row proves neither, so it stays `null` and never becomes
  a zero. The human line says `queue=unknown` for the same reason. A row
  with no usable `agent_status` reads `unknown`, since that's what the
  probe proved, while `record_error` is always a boolean. Exit 1 means a
  record error and nothing else, exactly as `list` has it, because
  `blocked` and `unknown` are answers rather than failures. `--message`
  and `--show-argv` without a name exit 2 in the same sentence in both
  editions, with an `agentctl-error/v1` document under `--json`, and the
  tab-hygiene warning stays on stderr, once.
- Doctor gains one additive field, and `findings`, `clean`, and the exit
  code stay alone. Each record row carries `fixes`, one `{finding,
  command, note}` per finding in the same order, with `fixes: []` on a
  clean row. Registry, workspace, shared-terminal, and
  native-session-duplicate entries carry `command` and `note` directly,
  and the duplicate entry also names its finding now, because it didn't
  before. Shared-terminal entries are stamped inside doctor only, since a
  single agent's status carries the same entries and its document mustn't
  move. The archived-native-sessions report has no findings, so it gains
  nothing.
- The plan's wording, "the exact `adv` command that fixes each finding",
  can't be taken literally, and pretending otherwise is how this slice
  would hurt somebody. Several fixes live at the top level, and a good
  third of the findings have no command that fixes them at all. So
  `command` holds an exact copyable command where one honestly exists and
  `null` where none does, with the note saying why. The command reuses the
  exact-command machinery that stop recovery already trusts, which pins
  the registry and the Herdr that was probed through, quotes properly, and
  returns nothing rather than a lossy approximation. Doctor then adds its
  own `--term-backend=herdr` after that prefix, because backend selection
  also reads an environment variable and the registry's profiles and a
  headless record has no backend check of its own; the pin is doctor's
  alone, so stop recovery's printed bytes don't move. Doctor output goes to
  an operator now rather than into a unit or a queued prompt that an older
  binary might read later, so the moved verbs use the `adv` spelling, with
  the globals standing before `adv`.
- The mapping reads the whole row rather than looking up one finding at a
  time, because the repairs already work that way. `doctor
  --repair-labels` and `doctor --repair-native-sessions` appear only
  under doctor's own all-findings rules, including no rename journal
  anywhere in the registry, and a row this run already repaired — or tried
  and couldn't — doesn't get the same command back. An owed slot bind,
  an unanchored record, a missing or stale viewer, a takeover that needs
  a handback, and a quarantined headless input get their `adv` commands,
  although doctor only prints the listing for a quarantined input, since
  acknowledging it is the operator's decision. `revive NAME` covers a
  missing pane, tab or workspace, an exited harness, and a wrapper that
  isn't running, because revive re-proves before it acts; it's withheld
  where the row already proves a refusal, such as a stopped record, an
  incomplete rename, an orphaned harness, a duplicate claim, or a recorded
  stop. A recorded stop withholds handback and the viewer repair too, since
  handback clears the stop marker before it relaunches and ends any session
  writers still holding the session rather than refusing while they run,
  which its note says plainly. A standing rename withholds more than revive:
  the viewer repair, handback and the failed listing all load the record, so
  they'd refuse it on arrival, while `rebind-slot` never consults the
  journals at all and could bind the slot to a name that's still moving,
  which makes that pairing dangerous rather than merely wasted. Anchor needs
  a running record, since doctor probes interactive records whatever their
  lifecycle and anchor won't guard its own, and it's withheld beside a
  Herdr-name mismatch too, because anchor's pane check refuses a name that no
  longer owns its recorded pane; a drifted label alone still earns the pin.
  An unreadable rename journal directory
  withholds every command and stops the repairs, because it isn't an empty
  one and `rebind-slot` wouldn't refuse a standing rename on its own. A
  registry path the token redactor masks, an `archive/` segment above all,
  isn't copyable as printed either way. That's inherited from dead-native
  recovery rather than new here, and `--show-tokens` is the existing way
  through it, which the guide now says where it teaches the commands. An
  incomplete rename needs exactly one journal naming the row, and the
  command spells the binding flag exactly when the journal recorded one,
  because the journal's terms are authoritative and a different flag
  refuses.
- The note is the value where no command exists. Identity mismatches,
  duplicate claims, duplicate native sessions, label collisions, absent
  or unreadable records, an unreadable journal, a backend mismatch,
  unproven viewers, shared terminals, unmanaged tabs, unreadable headless
  evidence, and wrapper session mismatches all answer `null` with the
  reason. `anchor --replace` belongs in that group too, because it rebinds
  a pane that may hold another program and doctor hasn't inspected it. An
  orphaned harness keeps its existing prose remedy naming the pids, since
  `kill-pid` needs a command line and a start time the row doesn't carry.
  Tmux and cloud records get `null` with the missing-globals reason where
  a command would otherwise stand, because the manager doesn't know the
  binary, socket, or endpoint it would have to pin. A cloud record's missing
  pane isn't that case, since revive refuses a cloud record outright and no
  pinned endpoint could make it real, so that row gets the
  local-interactive reason instead.
- Edition honesty needs explicit attention. Where Python emits a finding
  whose fix only Rust runs — an owed slot bind, a dead wrapper, a takeover,
  a wrapper viewer, and a few more — the command may stand, since bare
  `agentctl` is the Rust primary, but the note says which edition runs it.
  Shared note strings are otherwise identical, so the differential can
  compare them exactly. All 38 record findings and six entry findings
  stand in exact lists in both editions, held to the sets the tests derive
  from each edition's emitter sources rather than to copies of themselves,
  and a runtime finding nobody knows answers `null` with a reason instead
  of panicking.
- The compatibility trio gets pointers, not retirement, because none of
  the three is a mere alias. `herdr-agent` still owns the queue for a pane
  that was never registered as a named agent, which `agentctl` can't
  express, beside the registry defaults a continued registry needs.
  `herdr-subagents` manages foreign turn-runners in their own registry,
  including the internal runner entry and the `down` command that
  `agentctl stop` itself prints for a live turn runner. `herdr-chat` has
  no Rust binary at all, and its state has no migration path in the tree.
  Each top-level help now says what that entry point still owns and where
  new work goes, the guide's compatibility table stops claiming drop-in
  mappings, and Python's foreign dispatcher sets its program name
  explicitly. Python's `replace` refusal also drops its stale sentence
  about keeping the same pane, tab and slot, which stopped being true when
  profile environment started forcing a fresh tab; `replace` itself is
  already real in Rust and already listed in help, so it needs no other
  work. No renames, no removals, and no state changes anywhere.

[galaxy-preview mu-shadow] Retiring a compatibility surface is the owner's
call, so this issue carries the proposal instead of the code assuming one.

I'd keep `herdr-agent` and `herdr-subagents` indefinitely as documented
compatibility surfaces. Each one owns state that `agentctl` reads or
depends on — the unregistered-pane queue in one case, the turn-runner
registry and runtime in the other — so retiring either one means building
that capability somewhere else first, and nothing about a CLI cleanup
earns that cost. Their help saying where new work goes is the win here.

`herdr-chat` is the one candidate, and even it shouldn't go soon. I'd
retire it no earlier than three months after a caller grep covering timers
and units on other hosts comes back clean, and that change would need
either a state migration or an explicit decision that none is owed. Its
help now names it as the Python-only Google Chat transport and says that
Rust `agentctl chat` is a different bridge with different verbs, which is
the confusion that actually bites people today.

# Acceptance Criteria

- The glance is covered in both modes in each edition and in the cross
  differential: an empty registry, interactive rows, and an unreadable
  record compared across editions, with headless and cloud rows pinned per
  edition, since Python's loader already reports those records as errors
  in `list`. The refusals assert their exact sentences and exit 2, a record
  error asserts exit 1, and an unproved queue asserts `null` rather than
  zero. `status NAME` doesn't move, in either mode.
- Every finding either edition can emit appears in a test that asserts its
  remedy entry, so a new finding fails until somebody decides what doctor
  says about it. No printed command may name a verb that edition's tier
  table doesn't place, with an explicitly noted Rust-only command as the
  only exception for Python.
- Doctor's qualifications have cases of their own, not just its happy
  paths: the all-findings repair rules, a journal elsewhere in the
  registry, journals doctor couldn't read at all, a row this run repaired
  or couldn't, revive, anchor, handback and the viewer repair withheld
  where the row proves a refusal or a recorded stop, a standing rename
  beside the viewer repair, handback, the failed listing and the owed slot
  bind, anchor beside a Herdr-name mismatch and on a record that isn't
  running, a cloud missing pane getting the local-interactive reason
  rather than the endpoint one, the backend pin on
  every printed command, the rename journal's binding flag spelled as
  journalled, and tmux or cloud records answering `null`.
  The differential compares doctor drift and repair whole rather than
  findings alone.
- The compatibility help is asserted where a person would read it, with
  the foreign help matching byte for byte across editions, since it's
  verbatim text in one and parser output in the other. The `herdr-chat`
  pointer appears only under that program name, so an edition's own chat
  help doesn't claim to be the compatibility one.
- Agentctl moves to 0.50.0 in every copy — manifests, runtime constant,
  and lockfile — with both changelog entries, the guides, quickstart, and
  skill teaching the glance and the doctor remedies in the same commit.
  The harness support matrix doesn't move a cell, because no capability
  changed hands; one stale reason beside `replace` is corrected as
  wording only.
- The path-selected contract gates the exact final tree, with the selection
  checked first so it's known to include the cross differential and both
  editions' suites. A farm run on a predecessor classifies reds; it
  doesn't stand in for that gate, and a red that also reproduces at the
  untouched base isn't this change's to waive silently.

# Notes

[galaxy-preview mu-shadow] What this deliberately doesn't do matters as
much as what it does. No alias is removed, no compatibility name is
retired or renamed, no state migrates, and `read --since-send` isn't built
for the reasons above. MCP's `status` still requires a name, since the
glance is a CLI answer to a CLI question and nobody has asked the MCP
surface for one. Doctor still doesn't acknowledge a quarantined input,
kill an orphaned process group, or rebind a pane nobody has inspected,
because printing a command is a recommendation and those aren't
recommendations doctor has earned. Nothing about state, existing schemas,
or existing exit codes changes anywhere: a CLI cleanup that moves state
isn't one.
