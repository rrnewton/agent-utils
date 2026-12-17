---
title: 'interactive-to-headless: convert a running lane in place, carrying token, queue and bindings'
status: open
priority: 1
issue_type: feature
assignee: unassigned
labels:
- agentctl
created_at: 2026-12-17T22:36:03.000000000+00:00
updated_at: 2026-12-17T22:36:03.000000000+00:00
---

# Description

[galaxy wrkbox] No command turns a running interactive lane headless, and the support matrix says so plainly. `takeover` and `handback` (#591 headless-takeover) move a headless Claude Code session into a tab and back, `turnover` continues headless work under a handoff, `replace` starts a fresh session on purpose, and `start --mode headless --resume SESSION` only registers a new record under a name that isn't taken. So an operator who wants a lane headless has to stop it and start it again, and everything the stop archives becomes hand work.

A timed conversion on 2026-12-17 did exactly that for a live Muse lane whose owner was talking to it, and the move worked. The conversion took 57 seconds from stopping the TUI to an idle wrapper, the context proof finished 14m05s after the ask and 12m10s after the lane's turn boundary, and the same session answered from its prior conversation with its workspace tools and profile environment intact. What's worth recording here is what those 57 seconds didn't carry, because each item below was a person noticing in time rather than a command keeping a promise.

## What the stop dropped

- **The record token changed.** A new start mints a new token, so anything that proved identity by name and token points at an earlier generation. Six processed prompts stayed in the archive beside the old record as well, which means the lane's receipts don't span the move.
- **The queue didn't follow.** The lane's one pending prompt was archived as cancelled by the stop. The mover had preserved its text and hash first, so it went back in verbatim under its original message id and ran as the next turn, but a mover who hadn't looked would have lost another sender's work silently.
- **A chat binding ended mid-move.** The owner bound a thread while automated input was paused for the conversion, so the bridge held the message as queue-held and the stop then ended the binding and marked the request uncertain. Rebinding that exact thread, delivering the owner's words, and settling the bridge copy as abandoned with its reason recorded all happened by hand, and bridge health still read degraded afterwards for the old request's reply reader.
- **The record's own facts were restated, not carried.** Manager, purpose, profile and working directory went back on the start command line from what the mover had read earlier. Goal, standing flag, masked paths, children and the coordinator designation weren't in play for this lane, and nothing checked them.
- **Waiting for the session to have no writer was a script.** The mover polled `/proc` for a process carrying the session id before starting the wrapper. That's the guard `takeover-hold` and the wrapper already reason about, re-derived under time pressure.

None of this is a complaint about `stop`, which archived what it says it archives. The gap is that a routine operation — the owner asked for it, and coordinators are being told headless is where a lane should live — has no command whose journal can be interrupted and resumed.

## What a conversion command owes

`agentctl convert NAME --mode headless` is one possible spelling, and the spelling matters less than the contract. It should wait for a turn boundary rather than interrupt a live turn by default, hold deliveries while it decides, and refuse up front, before anything stops, when the lane can't make the trip: a slot lane, a harness with no headless adapter, a record whose native session can't be proved, a profile that won't launch under the wrapper. This lane's profile refused at 17:18:31 ET for its own `GIT_*` entries (#3154 headless-muse-workspace-roots), and an operator should learn that while the TUI still runs, not after stopping it.

The same record should come out the other side, with its token, manager edge, purpose, goal and standing flag intact, because a presentation change isn't a new agent. Pending queue items keep their ids, senders and order and run under the wrapper; a chat binding survives, including one admitted while the conversion holds deliveries, and a message the bridge is holding gets delivered once rather than settled as uncertain. The console tab opens in the workspace the TUI used, the wrapper runs under its systemd unit from a service snapshot, and the command proves the harness resumed the named session with a workspace before it calls the lane converted. A journal makes an interrupted conversion resumable by rerunning the command, the way `move` and `replace` already behave, and a failure after the TUI stops leaves the lane recoverable in one stated direction rather than half-registered.

Claude Code and Muse are the harnesses with wrapper adapters, so they're the ones a conversion can serve. Codex, agy, agentcloud, tmux, relay, adopted foreign and unrecognised panes should refuse by name, and the matrix gains its row in the same commit. The reverse direction is `takeover`'s for Claude Code, so this issue doesn't need to grow a permanent headless-to-interactive conversion beside it, though a design that shares the journal should say which command owns which direction.

# Acceptance Criteria

- One command converts a running interactive Claude Code or Muse lane to headless on the same native session, waiting for a turn boundary by default, and it refuses before touching anything when the lane can't make the trip.
- The record keeps its token, manager edge, purpose, goal and standing flag, and its receipts span the move.
- Pending queue items run under the wrapper under their original ids and senders, and a chat binding active before the conversion, or admitted while deliveries are held, still delivers afterwards without a manual rebind or an uncertain settlement.
- No process writes the session beside the wrapper, proved by the command rather than by an operator's `/proc` poll, and the command reports the workspace the harness itself reported.
- An interrupted conversion finishes on a rerun, and a hermetic test covers the queue, binding and token across a conversion beside the up-front refusals.
- The harness support matrix records the row for every harness, including the refusals.

# Notes

[galaxy wrkbox, 2026-12-17] Nothing already covered this when I filed it. #3154 headless-muse-workspace-roots carries the profile-environment fix the conversion needed and keeps its own drill, #3176 headless-muse-bypass covers the bypass rule on headless paths, #1232 headless-harness-adapters is the adapter epic, and #1234 headless-muse asked for session identity to round-trip through takeover and handback once headless Muse existed, which isn't this direction and closed with the adapter. The matrix's takeover section also still says Muse has no headless session to take over, which hasn't been true since the adapter landed; whoever writes the conversion row should correct that paragraph beside it rather than leaving two claims standing.

Slots stay out of scope here. Movers keep asking for slot lanes, and #3154 already names why that isn't this command: slots refuse headless mode, and nothing carries a slot's cgroup, environment or wrapper unit across.
