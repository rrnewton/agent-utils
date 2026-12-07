---
title: 'vibe-talk-shell-terminal-view: a shell terminal as a fourth vibe-talk view, through the existing web front'
status: open
priority: 0
issue_type: feature
labels:
- vibe-talk
- owner-ui
created_at: 2026-12-06T20:27:13-05:00
updated_at: 2026-12-07T13:53:37-05:00
---

# Description

The owner (2026-11-24, 12:18 PM ET), verbatim: "Here's something random -- did we ever do any pre-research or write up any library/related-work search on the topic of exposing a SHELL as one of our vibe-talk views.  I.e. give an actual ssh shell with a rendered terminal onto the same machine the vibe-talk server is running on.   There are many existing shell apps on mobile, but they wouldn't be able to reach production so doing it through the existing web proxy would be great." One minute later the owner asked what other top-level views had been brainstormed beyond voice, channel, and documents. This issue makes Shell the next top-level view. It is a direct owner UI request, so it is priority 0.

The library survey already exists: the harness report on terminal-to-web bridges of 2026-10-28, written for viewing Herdr panes from a phone. It covers xterm.js, ghostty-web, ttyd, GoTTY, WeTTY, tmux control mode, the zellij web client, sshx, mosh, Eternal Terminal, VS Code's pty host, and the Herdr web clients. The vibe-talk-specific design was the missing piece. It is now the harness research report for this issue (2026-12-06, revised 2026-12-07; link in Notes). This issue carries its decisions, so an implementation lane needs no other brief.

"An actual ssh shell" is read as the ssh experience: an interactive shell with a rendered terminal on the server's machine. It is not the SSH wire protocol, SSH credentials in the browser, or port forwarding. Those are non-goals here; if the owner wants them, they are a separate design.

The owner settled the design's six open questions on 2026-12-07 (1:24 PM ET), verbatim: "defaults ok, thanks". The settled defaults, exactly as the research report wrote them:

1. The shell runs as the server's own OS account, with full access to the owner's files and agent slots.
2. The session stays alive across page close and server restart, tmux-backed where tmux exists.
3. Unlock is a typed shell token with an idle lock now, and a passkey later.
4. Shell only for now, with no Herdr agent panes in this view.
5. One named session, with the session id kept in the API so more can follow.
6. No literal SSH extras: no port forwarding and no file transfer.

These are decisions, not options: the implementation builds them as written.

# Design

A fourth major view, Shell, beside Voice, Channel, and Documents. The server owns a pseudo-terminal (PTY) running the owner's shell on the vibe-talk host. The page renders the byte stream with xterm.js and talks to the server on one WebSocket, through the same web front that already serves the page. No new public port and no phone SSH app is involved.

Session form: one named session. Where tmux exists on the host, the PTY attaches to a tmux session created for this view, so the shell survives the page closing, the phone sleeping, and the server restarting, and a reattach redraws at the new size. Where tmux does not exist, the PTY runs the shell directly and the page says so on its status chip.

Herdr agent panes are not part of this issue: watching agents stays with the Transcripts view and Herdr's own clients. Any later pane mode starts read-only and routes input only through agentctl's per-pane admission point, never around it.

Security is the design's center. A shell is arbitrary code execution as a host user, so:

- **A separate credential.** `auth.shell_token` must differ from the read, write, voice, ingest, and test tokens. Only the shell routes accept it, and they accept nothing else. It is refused on every other route, including MCP, so the voice agent and MCP callers never gain a shell. The write token is never enough: phones, pairing links, and posting agents hold it, and stealing it must not run commands.
- **Off by default.** `[shell] enabled = false` is the shipped state, and an absent `[shell]` table means the same. A disabled shell answers its routes as an unconfigured feature does, indistinguishable to an unauthenticated caller. Startup and `vibe-talk doctor` refuse an enabled shell with a missing, short, or duplicated token.
- **Write-scope pages only.** The page learns the shell exists only from a write-scope client-config answer. A read-scope page never shows the Shell view.
- **Re-authentication on the phone.** Opening Shell asks for the shell token, keeps it in page memory only, and never stores or syncs it. Lock is explicit, automatic after a configured idle span, and automatic when the page is hidden past a short grace. A reload starts locked. The `?v=shell` deep link opens the view locked and carries no session or ticket.
- **Socket auth copies the voice-socket relay.** A browser WebSocket cannot carry an Authorization header, so a bearer-authenticated session call mints a single-use ticket: 256 bits, 60 seconds, capped store.
  - The ticket travels in the WebSocket subprotocol list, not the URL, so it stays out of proxy logs.
  - The upgrade checks Origin against the configured public base URL. Nothing in the server checks Origin today.
  - Input frames are capped at 64 KiB and output is coalesced. Sockets are capped, and the ping and silence rules copy the relay's.
- **One writer at a time.** The first attach holds the writer lease. A second device is a read-only mirror with a clear chip and an explicit take-over control. Input from a non-writer is dropped and counted, never queued. Nothing typed while disconnected is replayed later.
- **The shell process.** The command and start directory come from configuration as an argv list, defaulting to the account's login shell and home.
  - The child environment is an allowlist: `PATH`, `HOME`, `USER`, `SHELL`, `TERM`, `LANG`, plus configured additions. The server's token-bearing environment is never inherited.
  - The child runs in its own session and process group with resource limits: no core dumps, plus process and file-size limits.
  - Ending a session kills the group, or the tmux session in the tmux form. Sessions end on close, idle timeout, absolute lifetime cap, server shutdown, and the kill switch.
- **Audit.** One audit line per session event: ticket minted (by hash prefix), opened, lease moved, closed with exit status, and byte counts. Keystrokes and terminal output are never logged at any level, and session recording is off.
- **Kill switch.** Any of these works:
  - `enabled = false` with a restart;
  - a configured kill file, checked on every shell request;
  - `POST /api/v1/shell/lock` with the write token, which closes every session and burns every ticket.

  The write token can lock the shell but never open or type in it.
- **Terminal-content rules on the page.** Output renders only through the emulator, never as HTML. OSC 8 links open only http and https, after a tap. OSC 52 clipboard writes are refused; copying is a page action on selected text. A paste containing a newline asks first. Bracketed paste is on. The server never filters escape sequences.
- **Failure caps.** Failed mints and socket opens are capped per client address and globally, copying the pairing limits. Past the global cap, live tickets burn.
- **Security headers.** vibe-talk sends no content-security or frame-ancestors header today. The page gains a policy, at least `script-src 'self'` and `frame-ancestors 'none'`, before any deployment enables the shell.

Sync fit: the shell is not upstream data.

- It touches none of the message cache, the live hub, the SSE streams, synced settings, drafts, or the offline outbox. It is never searched, summarised, or read aloud.
- Reconnect uses a bounded server ring of numbered output chunks. The page names the last chunk it rendered, and the server replays the gap or answers with one reset. A mirror that falls too far behind is reset, never buffered without bound.
- Output follows the tail only when the view is at the bottom.
- The writer's grid size wins, and resize is a control frame.
- The socket closes when the view is left, so a background tab holds no lease.

API:

- `POST /api/v1/shell/session`, with the shell credential: opens or attaches, and mints the socket ticket.
- `GET /api/v1/shell/socket`, with the ticket subprotocol. Binary frames are PTY bytes. Text frames are JSON control: `resize`, `ping`, and `takeover` in; `state`, `lease`, `reset`, and `exit` out.
- `GET /api/v1/shell/session`, with the shell credential: the state for the chip and for tests.
- `POST /api/v1/shell/lock`, with the write credential.

The upgrade is accepted by hand with hyper and tokio-tungstenite, as the voice relay does, so no second tungstenite major enters the tree. The relay's frame pump is shared, not copied.

Configuration `[shell]`: `enabled`, `backend` (`auto`, `tmux`, `pty`), `command`, `cwd`, `env` additions, `idle_seconds`, `max_session_seconds`, `scrollback_bytes`, `kill_file`, and `tmux_session`. `shell` joins `OVERLAY_REPLACES_WHOLE`, so a host overlay never inherits half a shell configuration.

The PTY layer is one small module. It opens the pair, sets the window size, spawns in a new session with the scrubbed environment, and runs one reader task and one writer task.

The code constrains how the PTY is opened:

- The server is `#![forbid(unsafe_code)]`, so the child can't get its session and controlling terminal from a `pre_exec` hook.
- The server's rustix is built without the `pty` and `termios` features.

The path that needs no unsafe code:

- Add those two features to the existing rustix dependency. No new crate is needed.
- Open and size the PTY with rustix's safe calls.
- Start the child as `setsid --ctty <argv>` (util-linux), with its standard streams on the PTY. Don't also use `process_group(0)`, which makes `setsid` fork.
- Signal the session's process group to end it.

If that path fails, the fallback is a small host-side broker under `rs/` that owns the PTYs behind a Unix socket and speaks the same wire contract. vibe-talk's socket route then relays to it, and the API and page are unchanged. The fallback also serves a container deployment, where an in-server PTY would be a shell inside the container rather than on the host.

The server's own documentation says it must "never gain a shell on a workstation" (`vibe-talk/src/agent_backend.rs`). Decision 1 overrides that. The auth leg rewrites that comment and the README security section in the same change: the server runs a shell only when the operator enables `[shell]` and sets `auth.shell_token`, and only behind the shell credential.

Page: a `view/terminal/` module beside `view/documents/`.

- **Selector.** The selector gains `shell` only when client-config enables it for a write-scope page. With it off, rotation stays Voice, Channel, Documents.
- **`showView`.** It gains the `pane-shell` branch: read-aloud stops, channel controls hide, Discuss disables as it does over Documents, and focus settles into the terminal. `#pane-shell` sits outside `#scroll-area`. The saved UI state learns `shell`, so a reload returns to Shell locked.
- **States.** Locked, Connected, Read-only, Disconnected, and Exited show as a status chip, with one primary control per state.
- **Loading the emulator.** xterm.js loads lazily on first unlock, so the channel page pays nothing for it.
  - It comes as a separately built JS and CSS asset, because page modules import no packages and the embedded asset table takes only `.js`, `.css`, and `.map`.
  - The view reaches the emulator through a typed global.
  - The lane proves the page build supports the lazy asset and measures the added bytes before building the view on it.
- **Phone controls.**
  - A 48 px key bar: Esc, Tab, Ctrl, Alt, arrows, pipe, slash, tilde, and Ctrl-C. Ctrl and Alt are sticky for one key.
  - The paste control, with its newline confirmation.
  - A font-size setting, and Lock.
  - A composer-style line input as a phone mode, with a toggle back to direct typing for full-screen programs. This is because of xterm.js's open phone-keyboard issues.
- **Keyboard capture.** While the terminal holds focus, page shortcuts yield to it, except one named chord that leaves the terminal. Today the page takes Ctrl+[, Ctrl+], Ctrl+S, Ctrl+C, and Esc before any element sees them. The focus guard sits beside the existing `pageCovered()` stand-down in `keydispatch.ts`. Ctrl+6, which is unused, opens the view.
- **UI rules.** R3, R5, R9, R11, and R12 apply by number.

Build plan, in dependency order. Two spikes come first. Each spike ends with a written result and a go or no-go for its leg. Spike code is evidence, and only spike code that meets the leg's tests is kept. The file-level plan (files, focused tests, and scene names per leg) is `ai_docs/plans/2026-12-06-vibe-talk-shell-terminal-view-plan.md`.

1. **PTY spike.** Prove the PTY layer on its own, with no page and no socket, through the no-unsafe path above:
   - open a PTY pair;
   - spawn a deterministic test command as an argv list in a new session with the scrubbed environment;
   - set the window size and see the command report the new columns;
   - read its exit status;
   - end it with no spawned process left running.

   The spike also proves the tmux form: attach, detach, reattach at a different size, and kill the tmux session. It reports what the dependency change adds to the tree. No-go outcome: if the path cannot give a clean PTY without unsafe code or a second async or TLS stack, the leg takes the host-side broker fallback, with the measured reason, before any server code is written on it.
2. **Page-bundle spike.** Prove the page can carry the emulator:
   - build xterm.js into the page as a lazily loaded asset;
   - measure the bytes the channel page pays before unlock (the target is zero) and after;
   - drive the emulator in a fixture page: write output, resize, capture keys;
   - add the page's content-security policy, and name any further tightening the terminal needs.

   No-go outcome: if the page build cannot lazy-load, the measured bundle cost goes back for a decision before the view is built on an always-loaded emulator.
3. **Server auth leg.**
   - Configuration (`[shell]`, `auth.shell_token`, and the `OVERLAY_REPLACES_WHOLE` entry) and the doctor refusals.
   - The shell credential extractor, the lock route, and the kill file.
   - The client-config shell fact for write-scope pages.
   - The restated `agent_backend.rs` comment and README security section.

   Depends on neither spike. Ends with the scope-matrix and disabled proofs green.
4. **Session leg.** The session manager over the spike's PTY layer: one named session, the tmux and plain forms, the numbered output ring, the writer lease, idle and lifetime endings, and the audit lines. Depends on the PTY spike and the auth leg. Ends with the process, replay, and writer proofs green.
5. **Socket leg.** Ticket mint and redemption, the subprotocol ticket, the origin check, frame caps, ping and silence, and the control frames, over the shared relay pump. Depends on the auth and session legs. Ends with the ticket proofs green. The wire contract (frame and control shapes) is frozen at the end of this leg, and the page leg builds against the frozen contract.
6. **Page leg.** The `view/terminal/` module: the selector entry, `pane-shell`, the unlock and lock states, the status chip, the key bar and line input, the paste and clipboard rules, keyboard capture with its leave chord, and `?v=shell`. Depends on the bundle spike and the frozen wire contract. Ends with the page proofs and stills.
7. **Security review.** A fresh reviewer lane reads the auth, session, socket, and page legs against this issue's security rules and the research report, and files findings. Fixes land in the leg that owns them, and the affected proofs re-run. The review is a gate to landing, not advice after it.
8. **Gate, land, deploy disabled.** Focused suites for every touched area, then one full gate on the exact tree. Land on the gate's evidence. Deploy with `[shell] enabled = false`. The end-to-end phone proof through the public front runs on a test deployment before the owner enables the shell on the live one by setting the token.
9. **Passkey step, later.** This is decision 3's "later", designed in the research report so it changes nothing after the ticket. WebAuthn registration takes the shell token plus a one-time code printed on the host. Each unlock then verifies an assertion with user verification required before the ticket is minted. It is its own leg and its own issue, with its own review.

Landing: this changes auth and credentials, so it lands only after a full gate on the exact tree, never on the focused owner-UI path. A reviewer lane reviews the security legs before the gate. Deploy follows the gate, with the shell still disabled until the owner enables it and sets the shell token on the deployment.

# Acceptance Criteria

- **PTY spike result**, written before the session leg starts:
  - It names the dependency change and what it adds to the tree. `#![forbid(unsafe_code)]` stays in vibe-talk.
  - A deterministic test command proves, in both the plain and tmux forms: spawn with the scrubbed environment, a resize reported at the new column count, exit status delivery, and no spawned process left after the session ends.
  - A no-go result takes the broker fallback, with the measured reason.
- **Page-bundle spike result**, written before the page leg starts:
  - the lazy asset's byte cost before unlock and after;
  - the emulator driven in a fixture page (output, resize, key capture);
  - the page served with a content-security policy, including `frame-ancestors 'none'`, with any further tightening named.

  A no-go result returns the measured always-loaded cost for a decision.
- **Scope matrix, by test:**
  - read, write, test, voice, and ingest credentials are refused on every shell route;
  - the shell credential is refused on channel, documents, settings, and MCP routes;
  - every shell handler settles its credential before reading its body, and the route inventory is updated;
  - with `enabled = false`, with the `[shell]` table absent, with the kill file present, and after a write-token lock, session creation and socket opens are refused;
  - a lock closes a live session and burns its tickets, with counts of sessions and tickets asserted and no sleeps as synchronization;
  - an unknown `[shell]` key is refused, and a host overlay replaces the `[shell]` table whole.
- **Ticket proofs:**
  - exactly one socket opens per ticket;
  - a second redemption, an expired ticket, and an origin mismatch each open nothing;
  - the ticket appears in no URL the page or server logs;
  - startup and doctor refuse an enabled shell whose token is missing, under the minimum length, or equal to any other configured token.
- **Process proofs**, with a deterministic test command:
  - its environment holds the allowlisted names and no server token name or value;
  - a resize is reported by the command at the new column count;
  - its exit status arrives as an `exit` frame;
  - ending the session leaves none of its spawned processes running;
  - output beyond the ring bound resets a laggard instead of buffering, with ring bytes counted at or under the configured bound.
- **Replay and writer proofs, by counts:**
  - output chunks are numbered;
  - a reconnect naming chunk N receives exactly the chunks after N, or exactly one reset when N is older than the ring;
  - a second attach is read-only: its input changes nothing the test command prints;
  - one take-over moves the lease exactly once, and the former writer is told.
- **Page proofs, in fixture walks:**
  - the selector offers Shell only when client-config enables it for a write-scope page, and rotation is three views when it does not;
  - unlock, explicit lock, idle lock, and reload all present the locked state, and the shell token appears in zero storage writes;
  - terminal keys reach the emulator, including Ctrl+C, Ctrl+[, Esc, and Ctrl+S, while channel shortcuts do not fire;
  - the leave chord returns focus to the page;
  - the key bar sends the expected bytes (Esc `0x1b`, Ctrl then `c` `0x03`, the arrows `ESC [ D/C/A/B`), and a sticky modifier applies to one key;
  - a newline paste asks once, and a plain paste does not;
  - an OSC 52 write changes no clipboard, and an OSC 8 non-http link opens nothing;
  - output at the bottom follows, and output while scrolled up moves the view 0 px;
  - the emulator asset is requested zero times before the first unlock.
- **Stills** on phone and desktop, light and dark, keyboard open and closed, in the Locked, Connected, Read-only, Disconnected, and Exited states, plus the key bar and line input. They come with a build record naming the page assets, and an advisory design review citing UI rule numbers. Stills prove layout; the walks above prove behavior.
- **Server documentation:** the `agent_backend.rs` rule and the README security section are restated in the auth leg's change, so no shipped text still says the server never runs a shell.
- **End to end**, on a test deployment through its public front: unlock on the phone, run a command, sleep the phone, return to the same session with its history (tmux form), and lock it from a second signed-in device. This proves the WebSocket upgrade and hold through the deployed front.
- **Gate:** focused suites for every touched area pass: the server auth and shell suites, and the touched page-test slices including the full voice_page suite for the page change and the touched browser walks. Then one full gate on the exact tree passes before landing. The owner-UI path does not waive the gate, because credentials change.

# Notes

Owner request 2026-11-24 (12:18 PM ET), quoted in the Description; direct owner UI requests are priority 0. Staffed 2026-12-06 after the owner-UI request scorecard found it unstaffed.

Design: the harness research report, https://github.com/rrnewton/dev-agent-utils/blob/main/ai_docs/reports/research/2026-12-06-vibe-talk-shell-terminal-view.md. It carries the full security model, the sync-model fit, the prior-art table, and the six questions the owner settled on 2026-12-07 (1:24 PM ET) with "defaults ok, thanks", quoted in the Description. Its 2026-12-07 revision does two things:

- It records those decisions.
- It folds in a second draft written in parallel for this issue, so there is one report. The second draft added what the code requires of the build (no unsafe code, the restated server rule, configuration shape, page key collisions, emulator packaging, phone layout), the passkey step, the fallback broker, and per-leg tests and stills.

The file-level plan is `ai_docs/plans/2026-12-06-vibe-talk-shell-terminal-view-plan.md`. The settled defaults are built as written: the server's own OS user, tmux-backed where available, a typed token with an idle lock, shell only, one named session, and no literal SSH. A later change to any of them is a new owner decision, recorded here before the affected leg changes.

Related:

- The 2026-10-28 harness survey of terminal-to-web bridges and Herdr web activity, https://github.com/rrnewton/dev-agent-utils/blob/main/ai_docs/reports/research/2026-10-28-herdr-web-research.md. It is the library record this design builds on, and includes a local-scrollback proposal for Herdr clients.
- The voice-socket relay and its single-use tickets, whose browser-socket auth this copies.
- #1022 documents-view-client, the non-channel major view whose page shape this follows.
- #1608 agent-transcripts-timeline and #2153 vibe-talk-transcript-view-reload-and-scroll, the Transcripts view that keeps agent watching.
- agentctl's per-pane admission, which any later Herdr pane input must route through.

Non-goals: literal SSH and port forwarding, file transfer, session recording, multiple simultaneous writers, Herdr pane input, predictive echo, and any shell access for the voice agent or MCP callers.
