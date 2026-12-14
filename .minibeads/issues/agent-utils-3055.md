---
title: 'chat-reply-harvesting-default: marker lines are the default and the reply command is only a fallback'
status: closed
priority: 1
issue_type: bug
labels:
- agentctl
created_at: 2026-12-14T21:51:19+00:00
updated_at: 2026-12-14T22:40:56+00:00
closed_at: 2026-12-14T22:09:25+00:00
---

# Description

[spacecraft-preview] The Rust chat bridge captured `CHAT_REPLY` blocks from
an unknown harness, a known harness whose transcript was not found, and a
headless agent whose event log appeared after the prompt, but the prompt in
each case said that nothing printed reached the chat and gave only
`agentctl chat reply ID --file FILE`. Capture and prompt disagreed. Provider
was not the cause: Slack and Discord share the provider-independent prompt,
whose only provider word is the subscription plugin in the header.
`--offer-reply-command` alone could not remove the markers either. It did,
however, put `reply: CHAT_REPLY_ID or agentctl chat reply ID` in the header,
so the command read as an equal alternative to harvesting.

The number was free across 912 refs and 355 worktree heads when checked
(951 unique tips, 618 unique issue trees). #3054 was left for the suggested
inbox-state-failures audit, #3051 kill-pid-state-failures, #3052
lean-hook-shell-escapes and #3053 lineage-state-failures were in flight, and
the reserved 3200 block was left alone. The base is local `origin/main`
`742fc3ced`. No live message body or token is quoted here.

# Design

Marker lines are the default for every target the bridge itself reads:

- Muse, Claude Code and Codex with a transcript found, not looked for yet,
  not found or lost. Without a transcript the screen is read, and the reader
  keeps looking.
- Another named harness and an exact `unknown` harness, from the screen.
- A headless agent with its event log followed, and one whose log is not
  followed yet or cannot be read now. The pending log directory is rechecked
  on every poll and a first open reads the recent tail, so a log that appears
  after the prompt can still yield that request's blocks.
- An agentcloud session, from its session history, including an unknown pane
  viewing one.

`AGENTCTL_CHAT_REPLY_TEXT=screen` keeps a pane target on screen text, but it
no longer removes a headless target's only source: the event-log reader is
installed when the bridge starts on that target, and on a repoint to one
where a screen-setting pane start left no reader to retarget. The recorded
reply path names the screen, the transcript, the session history, or the
headless log when it appears, so `chat status` does not claim a source the
bridge does not have. The headless no-log evidence and log lines say the
same, instead of saying replies come only through the command.

A `--file` prompt is now only for a bound-thread agent, which the bridge
never reads (#3073 bound-thread-reply-reader files that reader separately),
and for operator-forced command-only replies, by `chat run
--command-only-replies` or `command_only_replies: true`. Forced mode still
captures nothing, its reason still outranks a binding in the recorded reply
path, and a prompt whose command cannot be printed safely is still refused.
Outbound off still asks for neither.

`--offer-reply-command` is reminder-and-notice-only. A marker prompt never
names the command, discoverable or not. With the flag, a reply reminder and
a mid-turn notice print the exact command only as a fallback for a reply the
bridge did not capture, or one that must land before the turn ends; without
it they name the command `chat help` gives in the same fallback terms, never
a command the prompt printed. Under forced command-only replies the reminder
and notice say that nothing printed is captured and give the command as the
way to reply, rather than asking for marker lines capture would refuse. The
command itself still works un-offered, and the wake socket is unchanged.

`chat help` with no recorded prompt mode defaults to marker lines for a
headless or unknown target, while forced bridge configuration from the
inspected state still applies and a bound request still gets the command.
A recorded mode is followed where capture is still on, so a request prompted
command-only by an older build keeps matching help. Forced bridge
configuration outranks a recorded marker mode, because nothing printed is
captured then. A `chat run --command-only-replies` flag is not in the
inspected state, so help cannot see that switch; that limit is pre-existing.

The Python bridge already defaults to tagged harvesting for every pane it
can serve. Its quickstart now says `reply_mode: "file"` is the
operator-forced exception, not an automatic switch. It has no headless or
bound-thread target and needs no code change.

# Notes

## Limits

Harvesting can still miss or delay one reply. An unknown or screen-only pane
may collapse, mangle, scroll or redraw a block before a capture reads it. A
headless log that never appears or stays unreadable captures nothing. A
Claude Code block written before a tool call may be in the transcript while
no closing line is visible, so capture can wait for a settled or recovery
read. Those are per-reply recovery cases for the reminder, the notice and
`chat help`, not reasons to switch every prompt to a file.
`--command-only-replies` remains the explicit escape while capture is
distrusted.

A bound request's reminder and notice lifecycle belongs to #3073
bound-thread-reply-reader with its reader. Under the screen-text setting, a
repoint to a headless agent installs its event-log reader where none is
there, and a headless state with no reader at all gives the command rather
than promising a log no poll opens. A repoint back to a pane keeps that
reader, so that pane gives transcript text until the bridge restarts under
the setting.

A live marker block written as commentary before a tool call was reported
missed, with a later reprint captured. Read-only state, transcript and log
timing, with no body quoted, shows it was delayed, not missed, and the
reported clock was about a minute early. The followed Muse transcript holds
exactly two exact blocks for reply ID 126: a commentary block recorded at
2026-12-14T21:45:25.920Z, before tool calls at 21:45:27Z, 21:45:37Z and
21:45:42Z, and a final block at 21:45:45.912Z. Both stored replies match
those blocks in length and hash. The first was captured at 21:45:44.441Z
and sent at 21:45:46.454Z; the second was captured at 21:46:12.696Z. The
bridge log explains both delays: `slow owner-loop step: owner alarm and
reply source checks took 37.8s; the loop did nothing else meanwhile`, ending
at 21:45:43Z, with the capture-miss notice for 126 reaching the coordinator
in that step, then `reconciliation took 25.3s`, ending at 21:46:11Z. Capture
followed each step within about a second. So no marker, transcript or
dedup rule refused the commentary, but the stale notice still caused a
duplicate: the original posted at 21:45:46Z, and the reprint, with another
paragraph, posted at 21:46:14Z. Exact dedup cannot catch that, and
contained-text dedup could suppress a distinct reply, so none is added.
A never-printed miss is instead rechecked against a fresh transcript poll
and the request record before its warning is built, and again immediately
before the coordinator notice is typed. A timed block printed while a slow
step ran, with capture still behind it, settles the warning. A block with no
time defers it by one grace from when the watch first saw it, and no more.
The sources were checked. A headless log always stamps its text, but a Muse,
Claude Code or Codex line can have a missing or unreadable time, and
transcript capture skips that block. Its ID alone could name an old block, so
settling on it would erase the only recovery when the screen never shows it.
The grace outlasts the screen fallback. Forced command-only replies defer
nothing. Making the slow steps stop blocking pane capture remains a separate
loop-latency change.

## Validation

Focused Rust tests passed, 16 then 10: unknown, lost transcript, headless
before and after its log, recorded and unrecorded help, cloud repoint, Slack
and Discord prompts for Muse, Claude Code and Codex found and not found,
offered markers, bound, forced flag and config, reminder, notice, the
headless screen-setting reader and log capture, then CLI, health, transcript,
repoint, forced service and mid-turn notice tests. `cargo clippy -p agentctl
--all-targets -- -D warnings`, rustfmt, client and confidential names,
documented defaults, issue numbers and parse, site, editions, embedded guides
and `git diff --check` were clean. The review and reply-126 fixes were red
first, then 10 focused tests passed: forced configuration over a recorded
marker mode, a headless state with no reader, a real screen-setting pane
repoint to a headless agent reading its event log, a block printed while a
never-printed warning was prepared, and the warning, forced, uncaptured,
screen-reader and serving neighbours. Clippy was clean again. The next
review's untimed case was red first, then 8 focused tests passed: a timed
block at the coordinator-typing recheck, a distinct later reply holding the
first text and another paragraph, an untimed block deferring a pending and a
told warning but erasing neither, and the warning, forced and uncaptured
neighbours. Clippy, rustfmt, issue numbers, embedded guides, client names and
documented defaults were clean again. Agentctl is
0.10.0 in every copy, renumbered at the fold after 0.9.1. No broad gate was run here; the
landing gate is still to run.

Filed and closed here. #3073 bound-thread-reply-reader stays open.
