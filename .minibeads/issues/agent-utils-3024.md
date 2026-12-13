---
title: 'blank-working-state-failures: a blank-working health pass never reports ok on episode state it could not read or write'
status: closed
priority: 2
issue_type: bug
labels:
- agentctl
created_at: 2026-12-13T15:57:15+00:00
updated_at: 2026-12-13T15:57:15+00:00
closed_at: 2026-12-13T15:57:15+00:00
---

# Description

[spacecraft-preview] `agentctl health --blank-working` is built for a tick
or cron caller. One pass probes every running interactive agent except the
coordinator, records an episode in `REGISTRY/.blank-working/NAME.json` when
the OSC title still says working while the grid is blank, and exits 0 when
no agent is past its threshold and no alert failed. The CLI returns exactly
`Report::ok`. This is not #836 herdr-blank-grid-claude, which stays open for
the renderer trigger's proof. This is the exit status of the detector that
issue shipped, in `rs/agentctl/src/blank_working.rs`.

Only one branch could make `ok` false: a probed blank agent at or past the
threshold. Every failure of the state the duration lives in was logged,
sometimes reported in a field, and left green.

An episode that cannot be recorded never ages, and the pass was green. A
`save` failure logged and set `probe_error`, but did not touch `ok`. Under
the threshold that is exit 0. Worse, it is exit 0 for ever. If the first
blank pass cannot write the episode, because the disk is full, a directory
lost its write bit, or a quota is reached, every later pass is again the
first sight at 0 minutes. The threshold is never reached, no coordinator
alert is ever queued, and cron sees a healthy check each time. The module's
whole reason is that the duration accumulates across separate invocations.
A state write that fails removes exactly that and said ok.

An episode that cannot be read was green while the agent was blank. The
load-error branch said a state file this build cannot read must not hide
the agent, reported it unprobed, and left `ok` true. A torn-by-hand,
wrong-schema, or unreadable episode therefore blinded that agent
permanently at exit 0, with no advance, no alert, and no red pass. A newer
build's v2 beside an older binary did the same. Recovery did self-heal,
because the not-affected branch clears without loading. That part stays.

An episode that cannot be ended was not even in the report. A `clear`
failure only logged. `recovered` stayed false, no error field was set, and
`ok` stayed true. The old episode survived a recovery the operator was
told nothing about, so the next blank stretch could inherit its `since`
and alert at once for a duration it did not span. It could also never
alert again if the old episode was alerted.

A recorded episode already past the threshold was green when the probe
failed. The unprobed branch faithfully reported `since`, `minutes` and
`alerted`, then ignored them. A check-only pass that recorded 10 minutes
of a 5-minute threshold, followed by probe failures, printed an agent at
10 minutes and exited 0, against the help's own exit sentence. A load
error in this branch was swallowed whole, so the report hid the episode
its comment promises never to hide.

The episode read was unbounded and followed links. `load` was plain
`fs::read_to_string`. A FIFO where an episode belongs blocked the health
pass for ever, and also `agentctl status` and the chat who-probe, because
both call `current`. A symlink was followed, a huge regular file was read
whole, and mode, owner and link count were never asked. The writer already
kept the contract this broke, with a private directory and a private
temporary renamed into place and synced.

The times were not judged. Only the schema was checked. A negative
`since`, `last_blank_at` before `since`, or a non-finite time read as an
episode, so far as the parser gave one back. The realistic corrupt shape
is quieter. `since == last_blank_at` far in the future, from a clock that
jumped forward and was corrected or a hand edit, gave 0 minutes, and
`last_blank_at.max(now)` kept it at 0 until wall time caught up. That is a
blank agent, green, for the length of the jump. A future episode whose
recorded span was past the threshold alerted instead on times no pass saw.

The module tests covered the healthy episode lifecycle and one unprobed
pass under the threshold, which explicitly pins `ok` true there. No state
failure was pinned.

# Design

Change only `rs/agentctl/src/blank_working.rs`, plus this issue, the
changelog and the version copies. No new flag, config, schema, persisted
field, report field, verdict, or alert text. No Python edition exists. No
guide or harness-matrix change: there is no guide section for this check,
and no harness support moves. The CLI help's exit sentence is in a file
unmerged branches touch many times over, so its new exit-1 cause is named
below rather than edited here.

`ok` means what it says, and state failures are not ok. One small helper,
`state_failure`, records a state failure on the row, logs it in today's
wording, and sets `ok = false`. The four branches use it: affected load
error, save error, clear error, and unprobed load error. The error goes in
the existing `probe_error` field, which the load and save branches already
reused. In the unprobed branch it is appended to the probe's own error, so
neither failure hides the other. One agent's failure still never stops the
others, a failed alert is still retried next pass, and `affected` keeps
today's reading on a load error. It is false, because no episode is known
open. A failed save keeps `affected` true, because the episode was read
and the sighting was judged, and its row keeps `since` and `minutes`.

The unprobed branch judges what it reports. A recorded episode whose
minutes are at or past the threshold makes the pass not ok, alerted or
not, exactly as a probed one does. It still neither advances nor ends the
episode and sends no alert on no evidence. Under the threshold, or with no
episode, an unprobed agent stays ok. That is the existing test's contract,
kept deliberately. This slice makes state failures and recorded durations
red, not probe failures in themselves.

The episode is one bounded private regular file, read in this module. It
is opened `O_CLOEXEC|O_NOFOLLOW|O_NONBLOCK`. A missing file or parent is
still `None`, and a dangling link is `ELOOP` under `O_NOFOLLOW`, not
missing. Through the descriptor it must be a regular file, the caller's
own uid, `nlink <= 1`, and mode `& 0o077 == 0`. No links left is a copy
replaced or removed after the open, which a whole-file rename writer makes
a complete earlier copy. The cap is 64 KiB. A written episode is about 150
bytes, so this is headroom for unknown v1 fields, not a new size policy.
Over the cap is refused by name before reading, the read is
`take(cap + 1)`, and the bytes read must equal the fstat length, else it
changed while it was read. Unknown fields stay ignored, so a newer v1
writer still reads, although the next save by this build writes only the
fields it knows. `agent::read_private_json` is not reused: it is private
and no-follow but unbounded, and its error cannot tell missing from
unreadable. `current` keeps answering `None` on any error, so status stays
best-effort, but it can no longer hang.

Times a pass can trust. In `load`, `since` is finite and not negative and
`last_blank_at` is finite and not before `since`, refused with the path
named. A number the JSON parser itself refuses is a state failure on the
same row. In a pass only, because only a pass has a `now`, an episode
whose `last_blank_at` is after `now` is a state failure through `load_at`.
It is not ok, the file is left alone, and there is no advance and no alert,
in both the blank and the unprobed branch. This replaces the line that a
clock moved backwards never shortens an episode. A small NTP step back
makes one pass red and named until time catches up, instead of a forward
jump making the check green and blind for the whole jump. `current` has no
`now` and still shows the recorded span, as status promises.

No lock, and no advance or alert redesign. Two overlapping passes can
still interleave, and a lock inside `check` would not order the
observations the CLI took before it, so it wants its own pass. A probe
failure is not red by itself, an unprobed agent is not alerted, and a
state file that cannot be read is not deleted or rewritten. Recovery
already clears it, and the rest is the operator's file to inspect. No
strict-JSON duplicate-key import from the chat plugin crate for one atomic
state file, no directory-symlink walk, and no `now` validation. The CLI's
clock is `SystemTime`, and `check` returning a `Report` has no error
channel for it. `progress_metric.rs` is the sibling declaration file with
the same loose load. It is not this slice.

# Acceptance Criteria

- A blank agent whose episode is corrupt, wrong-schema, a FIFO, a symlink
  to a valid episode, a dangling symlink, a directory, public-mode,
  hard-linked, or one byte over the cap is not ok, names the path, sends
  nothing, and leaves the file alone. `current` answers `None` for the
  FIFO without hanging. A recovered agent clears a corrupt episode and a
  FIFO, as today. An episode at the cap in an unknown v1 field still reads.
- A first blank pass in a `.blank-working/` that cannot be written is not
  ok under the threshold and names the failure, and a second agent in the
  same pass is still judged. The fixture is mode 0500 and is skipped where
  the account still writes, so a root run does not fail it. A clear that
  cannot remove, an episode that is a directory, is not ok with the error
  in the report, not only the log.
- A recorded episode at or past the threshold is not ok unprobed, alerted
  and unalerted, with minutes unchanged and no alert sent. Under the
  threshold, or with no episode, it stays ok. Unprobed beside a corrupt
  episode is not ok and names both errors.
- Negative `since`, `last_blank_at` before `since`, a non-finite time, and
  a future episode with a span under and over the threshold, blank and
  unprobed, are state failures. A clock one second behind the episode is
  red for that pass and ordinary once it catches up. A future episode
  still shows its recorded span in status.
- The seven existing tests do not move. Their episodes are the tool's own
  private files, their times are monotonic, and the unprobed one is under
  the threshold. If one moves, that is a finding, not a reason to weaken a
  failure.

# Notes

[spacecraft-preview] Resolution: `load` is one bounded private regular
file with trusted times, `load_at` refuses a sighting after the pass,
`state_failure` makes every read, record and end failure red and named on
the row, and the unprobed branch judges the recorded duration it reports,
all in `rs/agentctl/src/blank_working.rs`; agentctl 0.3.10 in every copy.
No guide or harness-matrix change, because there is no guide section for
this check and no harness support moves.

Residuals, named rather than hidden. The CLI help still says only "Exit 0
when no agent is past its threshold and no alert failed". The
past-threshold unprobed case is that sentence honoured, but a state
failure is a new exit-1 cause it does not name, in a file unmerged
branches touch several times over. The following slice that can edit the
CLI help owes that sentence the state-failure cause, and the status help
the fact that an unreadable episode is absent rather than shown. Every
such failure names itself in the report and on standard error meanwhile.

Neither view is atomic and no lock is taken. Overlapping tick passes can
both try the one alert, and the queue ID derived from `since` is what
keeps it one durable message. A stale pass can save `alerted` back to
false or re-record an episode another pass just cleared, and a save that
fails after an alert was queued retries that alert under the same ID next
pass. The ID itself truncates `since` to whole seconds in the CLI, so at
`--blank-working-minutes 0` a second episode begun in the same second as a
recovered first can be deduplicated away. An episode replaced after the
open is read as the complete earlier copy that was opened, and one changed
in place to another length while it is read is refused. A same-length
in-place change during the read is not detected as a change.

The directory itself is not walked. A read or a clear follows a symlinked
`.blank-working/`, and a save then refuses it through the private-directory
check, so a blank pass there is red on the record rather than on the read.
The registry and the agent name in the path are the caller's, as before.

Duration is still a span between sightings, not a witnessed stretch. Two
blank passes a week apart, with no pass between, alert for a week, and a
recovery between passes is never seen. That is the documented accumulation
design, not a silent change to make here. A future episode still shows in
`agentctl status`, a duplicated JSON key is last-wins, an unknown field is
dropped by the next save, the coordinator is still never checked, a
skipped agent still starts and ends nothing, and an unprobed agent with no
or an under-threshold episode is still a green pass. The CLI clock is not
judged either, so a system time before the epoch gives a pass at 0.

Evidence is recorded in the commit that closes this issue.
