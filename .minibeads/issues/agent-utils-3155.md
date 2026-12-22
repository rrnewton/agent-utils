---
title: 'agentctl-foreign-draft-clear: a stray draft gets a supported clear, and its queue survives it'
status: open
priority: 0
issue_type: bug
labels:
- agentctl
created_at: 2026-12-17T11:57:34Z
updated_at: 2026-12-17T11:57:34Z
---

# Description

[galaxy-preview mu-composer] A Claude Code coordinator (coord7n) was
blocked from about 03:52 ET on 2026-12-17 by stray unsubmitted text,
`00`, in its composer. By 06:30 ET every agentctl message sent since
was failed or pending — 92 failed and 13 pending — and the coordinator
was reading failed queue files by hand to learn what it had missed.
Nothing supported could empty the box. The bridge's
`--stale-composer-clear-after` guard is off by default and arms only
while a chat request waits, so the manual route was pause, recheck
that the pane is idle, send ctrl+e/ctrl+u, verify the composer empty,
resume, and drain, all done by a person around the tool rather than by
it.

The same morning gave the second incident, and it shows the guard
doesn't cover Muse even when it's on. A foreign draft in an idle
Muse coordinator's editor held a watch notice from 03:40 ET and then
three owner requests, admitted at 03:45, 03:55 and 03:57 ET, until
the owner cleared the draft by hand around 04:08 ET. The unit passed
`--stale-composer-clear-after 2m`, and the bridge log has no
`stale composer` line at all. Owner-alarm and watcher classifiers
already knew `staged`, which is why the alarm was right while the
repair stayed asleep.

Three gaps explain that silence, and a fourth explains coord7n's 92
failed items:

1. The guard arms on refusal prose. `composer_blocked` looks only for
   `composer already holds unsubmitted text ` or `does not show a
   recognisable ` in a pending chat request's reason
   (`rs/agentctl/src/chat_service.rs:10753`). Claude Code, Codex and
   unknown-TUI submission produce the first string. Muse produces bare
   `last status=staged` on the bridge's zero-timeout probe, because a
   foreign draft leaves `draft_refused` unset and the detailed error
   needs a nonzero timeout; even then it says `composer occupied`, and
   a working Muse says its editor holds a draft agentctl did not
   type. None of those match. The queue then loses the same fact:
   `classify_blocked` (`rs/agentctl/src/agent.rs:7823`) matches prose
   too, bare `staged` isn't `ForeignDraft`, and the coordinator's
   records say `blocked_reason: other`.
2. Arming the guard wouldn't be enough. `StaleComposer` reads drafts
   through `submission::composer_view`
   (`rs/agentctl/src/stale_composer.rs:123`), which only Claude Code
   and Codex implement, and raw pane info may not even name Muse. The
   fallback watches the visible lower region and calls the composer
   empty only when that whole region is blank. Transcript rows don't
   disappear when you clear a draft, so that path can't prove success
   and shouldn't be pointed at Muse. The right reader already exists:
   `editor_draft` (`rs/agentctl/src/agent_watch.rs:7844`) uses
   `muse_verified_process_editor_draft` for Muse.
3. The coordinator isn't in the repair paths. `run_recovery_ladder`
   (`rs/agentctl/src/agent_watch.rs:1429`) calls `composer_view`
   directly instead of `editor_draft`, so a drafted Muse pane isn't
   blocked to the ladder. Its sweep only submits a draft agentctl
   typed, restart is dry-run without an opt-in the incident units
   don't set, and the coordinator isn't in `observations` at all. Its
   observation (`coordinator_observation`, same file:1935) feeds the
   health sweep and the owner prompt check, not episodes, sweeps or
   the ladder.
4. A foreign draft files the queue failed, one prompt at a time.
   `ForeignDraft` counts as permanent, so three settled drain passes
   (`BLOCKED_PASS_BOUND`, `rs/agentctl/src/agent.rs:7818`) file the
   head prompt failed in `file_blocked` (same file:7949) and let its
   followers proceed. The followers meet the same draft, because the
   block belongs to the pane rather than to any prompt, so they file
   too. That's how two characters turned into 92 failed items. The
   record isn't even honest about what it knows: `file_blocked` proves
   nothing was typed, then stamps the failed metadata
   `possibly_submitted`. After a clear, `failed list` and `failed ack`
   are the only tools on offer, so recovery means reading queue files
   and resending by hand.

#3086 agentctl-query-reply-draft covers a neighbouring case and
doesn't carry this one. It clears a composer only when the whole draft
is terminal answers, one typed character keeps the refusal, and Muse
stays separate there. `00` is typed text in a coordinator, with no
chat request necessarily waiting.

# Design

- **A manual clear that needs no waiting chat request.** Add a
  supported command (for example `agentctl clear-composer NAME`, with
  `--dry-run`) that does the whole manual route itself: it takes the
  delivery lock, holds automation input for the operation, proves the
  pane staged or idle with no running turn and no dialog, backs the
  exact draft up with mode 0600, re-reads the editor under the lock
  and aborts with no key sent if the draft changed, deletes it with
  the proven editing-key sequence, and proves the editor empty. It
  reuses `clear_composer` (`rs/agentctl/src/submission.rs:2566`),
  whose backspace fallback matters here, since a real Claude pane
  ignored one ctrl+e/ctrl+u pair. The command restores the pause
  state it found, so an agent that was already paused stays paused
  and isn't drained. Output and logs name the harness, the draft's
  length and the backup, never the draft text. A draft agentctl typed
  keeps its own path: the sweep submits it, and this command refuses
  it rather than deleting queued work. A working or unproved turn, an
  approval or dialog, and an unreadable editor all refuse with the
  reason named.
- **Typed `ForeignDraft` from the readiness probe.** The probe returns
  the closed blocked reason itself — staged with nothing of ours in
  the editor is `ForeignDraft` — and the queue record, the bridge
  guard, status and the watcher all consume that typed value. Prose
  stays only as the human detail, and `classify_blocked`'s string
  matching survives at most for records written by older builds.
  Repair driven by refusal wording will keep breaking one harness at
  a time, which is exactly what happened to Muse.
- **Per-harness editor readers, Muse included.** One reader serves
  the manual clear, the bridge guard and the ladder: the verified
  Muse process with `muse_verified_process_editor_draft` for Muse,
  `composer_view` for Claude Code and Codex, and the lower-region
  fallback only for a genuinely unrecognised screen, with its proof
  limits stated in the output. Clearing needs the harness's own
  editing-key proof as well as its reader, so Muse gets a real
  disposable-pane proof before any path clears it automatically.
  `common/docs/agentctl/harness-support-matrix.md` changes in the
  same commit.
- **The coordinator joins the sweep and the ladder.** Ordinary
  episodes may keep skipping it, but the draft sweep and
  `run_recovery_ladder` see `coordinator_observation`, and the ladder
  reads drafts through `editor_draft`. A foreign draft that's
  unchanged past the configured window while input waits gets the
  same backup-and-clear treatment as the manual command, plus a
  notice that doesn't queue behind the clog it describes. Active
  typing resets the clock, and a working turn is never cleared or
  interrupted just because input waits. Restart stays the last step;
  it shouldn't be how a text box gets emptied.
- **Failed items stay honest, and new ones stop being created.** A
  `ForeignDraft` refusal doesn't file a prompt failed. The drain
  records the typed reason on the head prompt, stops there, and
  leaves the queue pending for the clear, since filing the head only
  feeds the next prompt to the same draft. The failed metadata for a
  proven-not-typed prompt stops saying `possibly_submitted`. For
  items already filed that way, a clear reports the proven-not-typed
  `foreign_draft` failures it found, in machine-readable output, and
  an explicit option on the command requeues the ones the operator
  picks, in their original queue order, so the ordinary drain's
  owner-first selection decides what types first. Requeueing isn't
  automatic for old records, because the sender was told the send
  failed and may already have resent it under a new id.
  Possibly-submitted, unknown and other-reason failures are never
  requeued by this path, and cancellations and expired entries keep
  their existing handling when the drain reaches them.

# Acceptance Criteria

- [ ] A disposable Claude Code pane holding `00`, with queued agent
  messages and no chat request waiting, clears through the supported
  command alone: backup written with mode 0600, editor proved empty,
  prior pause state restored, and the queued messages then drain.
  The same case passes when the pane ignores the first ctrl+e/ctrl+u
  pair.
- [ ] Muse and Codex get the same end-to-end case through their own
  readers, and a genuinely unrecognised screen either clears under
  the region fallback with its limits stated or refuses by name. No
  path proves a Muse editor empty from a blank lower region.
- [ ] A staged Muse pane with a foreign draft records
  `blocked_reason: foreign_draft` from the probe, arms the bridge
  guard without any marker string matching, and shows the typed
  reason in status. Renaming the human detail text breaks no repair
  path.
- [ ] The watcher sees a drafted coordinator in the draft sweep and
  the ladder, on each harness. An unchanged draft past the window
  with input waiting clears with a backup and a notice; typing that
  changes the draft (the 42-to-83-character sequence from the Muse
  incident) resets the clock and sends no key; a working turn gets
  neither a clear nor a restart for its text box.
- [ ] Repeated drain passes against a foreign draft leave every
  prompt pending, however many prompts wait. After the clear they
  deliver in the drain's ordinary order, owner prompts first, and
  nothing is typed twice.
- [ ] A queue shaped like coord7n's — proven-not-typed
  `foreign_draft` failures beside a possibly-submitted failure and a
  pending tail — reports the candidates after a clear, requeues only
  the picked proven-not-typed items in original order, and leaves
  the possibly-submitted item failed. Its metadata no longer calls a
  proven-not-typed prompt possibly submitted.
- [ ] Refusals send no key: a running or unproved turn, an approval
  or dialog, an unreadable editor, a draft agentctl typed, and a
  draft that changed between the backup and the locked re-read.
- [ ] The harness support matrix, the CLI help and the user guide
  describe the command and the new queue behaviour, and the Python
  edition either matches or names the difference where the matrix
  already records the stale-composer clear as Rust-only.

# Notes

Evidence for the Muse incident is the bridge request records and log,
the coordinator queue, and the Muse session journal, read on
2026-12-17; code citations above are main `d80071eabf`, checked
against that read. The coord7n figures come from the team that runs
it, reported 2026-12-17, and no other team's queue files were read
here. Two findings from the same morning aren't in this issue: the
watcher retry that picks prompts by filename and typed an agent
report ahead of three owner requests, and delivery proof when stray
typing adjoins a pasted prompt. Each wants its own issue, since
neither needs a draft to go wrong.

## The manual verb's contract

The operator names the exact staged text or its hash, and the command
clears only that. It pauses the agent first, proves the pane idle or
done with no running turn, reads the composer through the harness's own
reader, and refuses with no key sent when the draft is a person's,
can't be attributed, was typed by agentctl, sits behind a dialog, or
doesn't match the named text exactly. A changed draft between the read
and the locked re-read refuses the same way.

Only then does it back the draft up at 0600, send the proven editing
keys, and prove the composer empty through the same reader. Resume and
drain are explicit options rather than side effects, because clearing a
box and releasing a queue are different decisions. Every outcome writes
an audit record naming the agent, the hash, the proof of idleness, the
backup, and what happened to the queue; refusals record why no key went
out. The draft text itself stays in the private backup, not the audit.
