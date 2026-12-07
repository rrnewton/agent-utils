# Plan: a shell terminal as a vibe-talk view

Governing issue: #2865 vibe-talk-shell-terminal-view. The research, the security model and the
reasons are in the harness research report,
[A shell terminal as a vibe-talk view](https://github.com/rrnewton/dev-agent-utils/blob/main/ai_docs/reports/research/2026-12-06-vibe-talk-shell-terminal-view.md)
(the "report" below; Sections 12 to 15 are the build-facing part). The issue carries the decisions,
the build plan and the acceptance criteria. This plan adds the file-level detail per leg: which
files each leg touches, the focused tests, and the stills.

Written 2026-12-06 against agent-utils `00f829fdc9`, and revised 2026-12-07 to follow the owner's
decisions. The first version planned a separate broker with a passkey on every open, and that is
no longer the design. `vt/` stands for `vibe-talk/`.

**Status: approved design, not started.** On 2026-12-07 the owner accepted the report's defaults
("defaults ok, thanks"):

- the server's own account;
- tmux-backed sessions where tmux exists;
- a typed shell token with an idle lock now, and a passkey later;
- shell only;
- one named session;
- no literal SSH.

Each leg gets its own follow-up issue, reusing the slug `vibe-talk-shell-terminal-view` with a leg
suffix. Update this plan when a leg lands. Everything lands switched off. With `[shell]` absent
or `enabled = false`, the shell routes answer as an unconfigured feature, and no page shows the
view.

## Shape

```
phone/laptop browser ── existing web front ──▶ vibe-talk server ──────────────────────────▶ PTY ──▶ shell
  "Shell" view (xterm.js)   TLS, unchanged       /api/v1/shell/session (shell token)          setsid --ctty,
  token in memory only                           /api/v1/shell/socket  (ticket, Origin)       tmux new -A
  locked on reload                               session manager: ring, lease, limits, audit   server's account
```

The wire contract is in the report (Section 8): binary frames carry PTY bytes, and text frames
carry JSON control (`resize`, `ping` and `takeover` in; `state`, `lease`, `reset` and `exit` out).
It freezes at the end of leg 5.

## Leg 1: PTY spike

**Approach.** This is the no-unsafe path of report Section 12.1:

- Add rustix's `pty` and `termios` features to `vt/Cargo.toml`; no new crate. Check the exact
  rustix function names at implementation time.
- Open the pair, then set the size with `tcsetwinsize`.
- Spawn `setsid --ctty <argv>` with `std::process::Command`, with the three standard streams on the
  secondary side. Do not set `process_group(0)`, which would make `setsid` fork.
- End a session by signalling its process group: hang-up, then kill.
- The tmux form spawns `setsid --ctty tmux new-session -A -s <name>`, and ends with
  `tmux kill-session`.

**Files.**

- `vt/Cargo.toml` (features only). It is a manifest change, so the gate selects widely; budget
  for it.
- `vt/src/shell/pty.rs` (new), kept only if it passes the tests below.
- `vt/tests/shell_pty.rs` (new), with a `mod` line in `vt/tests/integration.rs`.

**Focused tests.** Scripted children only, such as `sh -c 'printf ready; exec cat'`, never a login
shell. Every assertion is a count or a state:

1. The child's `env` output holds the allowlisted names and no token name or value.
2. After a resize to 91x27, `stty size` prints `27 91`.
3. The exit status is read back exactly.
4. After the session ends, a pidfd on the leader and a process-group scan find no live process.
5. tmux form: attach, detach, reattach at another size (the size is reported), and after kill no
   tmux session of that name exists. Skip with a named reason when tmux is absent.

**Result.** Post it on the issue: the dependency change, the five results, and go or no-go. A
no-go means the host-side broker fallback of report Section 14 (a new `rs/` crate, Unix socket
0600, same wire contract), with the measured reason.

## Leg 2: page-bundle spike

**Approach.**

- Build xterm.js 6 and `@xterm/addon-fit` into one separate asset, `assets/terminal.<hash>.js`
  plus `.css`. Page modules import no packages (`vt/web/architecture.mjs:253-257`), and the embed
  table takes only `.js`, `.css` and `.map` (`vt/build.rs:236-246`).
- The source comes either from `vt/contract/package.json` and its lockfile, or from a vendored file
  with a README recording the URL, hash and licence (precedent: `py/wrkviz/static/vendor/README.md`).
- The asset is loaded with a script tag on first unlock. The view reaches it through a typed
  global declared in a `.d.ts`.
- Add the page's content-security policy, at least `script-src 'self'` and
  `frame-ancestors 'none'`. vibe-talk sends none today.

**Files.**

- `vt/web/build.mjs`
- `vt/build.rs` (embed the asset)
- `vt/src/http/assets.rs` (serve it, with the header)
- `vt/contract/package.json` and its lock, or the vendor directory
- `vt/web/src/view/terminal/emulator.d.ts`

**Focused tests.**

- The main bundle's bytes are unchanged before unlock; the asset's bytes are recorded.
- In a fixture page the emulator writes output, resizes, and captures a key.
- The served page carries the policy header.

**Result.** Post on the issue: the bytes before and after, and go or no-go.

## Leg 3: server auth

**Approach.**

- `[shell]` table: an absent table means off, as `[message_cache]` does
  (`vt/src/config.rs:219-225`), and `deny_unknown_fields` applies.
- `shell` joins `OVERLAY_REPLACES_WHOLE` (`vt/src/config.rs:4241`).
- `auth.shell_token`, which must differ from every other token, as the read/write pair already
  must.
- Doctor refusals.
- A shell credential extractor that only the shell routes accept.
- `POST /api/v1/shell/lock` (write token) and the kill file.
- The client-config shell fact, for write-scope pages only, reported as `discuss_available` is
  (`vt/web/src/core/api/serverfacts.ts:18`).
- Restate `vt/src/agent_backend.rs:6-11` and the README security section, including the "What v0
  does NOT do" list, in this same change (report Section 12.2).

**Files.**

- `vt/src/config.rs`
- `vt/src/auth.rs`
- `vt/src/doctor.rs`
- `vt/src/http/mod.rs` (routes and the policy comment)
- `vt/src/http/api.rs` (client-config and lock)
- `vt/src/agent_backend.rs`
- `vt/README.md`
- `vt/vibe-talk.example.toml` (a commented `# [shell]`)

**Focused tests.**

- `vt/tests/shell_auth.rs` (new) checks the scope matrix:
  - read, write, test, voice and ingest are refused on every shell route;
  - the shell token is refused on the channel, documents, settings and MCP routes;
  - with the table absent, with `enabled = false`, with the kill file present, and after a lock,
    session creation is refused;
  - doctor and startup refuse a missing, short or duplicate token.
- `vt/tests/scope_first.rs`: inventory rows for the four routes.
- `vt/tests/mcp.rs`: no tool lists or reaches a shell route.
- Unit tests in `vt/src/config.rs`: an unknown `[shell]` key is refused, and an overlay replaces
  the table whole.

## Leg 4: session manager

**Approach.**

- One named session, in the tmux and plain forms.
- A ring of numbered output chunks, bounded by `scrollback_bytes`.
- The writer lease and take-over.
- Idle and lifetime endings, driven by an injected clock.
- Audit lines: mint (hash prefix), open, lease, close with status, and byte counts. Never content.

**Files.**

- `vt/src/shell/mod.rs`
- `vt/src/shell/session.rs`
- `vt/src/shell/ring.rs`
- `vt/src/shell/audit.rs`

**Focused tests** (`vt/tests/shell_session.rs`, new; counts and states only):

- Echo comes back once, in order.
- A reconnect naming chunk N gets exactly the chunks after N, or exactly one reset when N has left
  the ring.
- Ring bytes stay at or under the bound.
- A second attach's input changes nothing the child prints.
- One take-over moves the lease once, and the former writer gets one `lease` frame.
- The idle and lifetime endings fire at the configured clock ticks, with no sleeps.
- A lock closes the live session.
- One audit line per event, with no input or output bytes in any line.

## Leg 5: socket

**Approach.**

- Tickets copy `vt/src/voice_tickets.rs`: 256 bits, single use, and a capped store, with a
  60-second life.
- The ticket rides the WebSocket subprotocol list; the server selects the fixed protocol name.
- Check `Origin` against the configured public base URL before anything else touches a session.
- Input frames are capped at 64 KiB, and the socket count is capped.
- Ping and silence rules as in the voice relay.
- Factor the voice relay's `pump` (`vt/src/http/voice_socket.rs:379`) into a module both routes
  share.
- Exempt the socket route in the bearer layer, as the voice socket is.

**Files.**

- `vt/src/http/shell_socket.rs` (new)
- the shared pump module
- `vt/src/http/voice_socket.rs`
- `vt/src/shell/tickets.rs` (new)
- `vt/src/http/bearer_layer.rs`

**Focused tests** (`vt/tests/shell_socket.rs`, new, modelled on `vt/tests/voice_relay.rs`):

- Exactly one socket per ticket.
- A second use, an expired ticket, and a foreign `Origin` each open nothing, and the foreign
  `Origin` opens zero sessions.
- No ticket in any access-log line.
- The frame cap plus one byte is refused, and the socket cap plus one is refused.
- Control frames round-trip.
- The existing `voice_relay.rs` still passes on the shared pump.

## Leg 6: the Shell view

**Approach.**

- **Selector and view.**
  - `"shell"` joins `DocViewName`, `VIEW_ORDER` and `VIEW_LABELS`, shown only with the server fact.
  - `#pane-shell` sits outside `#scroll-area` (`vt/web/voice.html:749`).
  - The `showView` branch stops read-aloud, hides the channel controls, disables Discuss and
    settles focus.
  - `uistate` accepts `shell` (`vt/web/src/core/navigation/uistate.ts:102,113`), so a reload lands
    on Shell, locked.
  - `?v=shell` opens it locked.
- **Unlock.** The token is kept in memory only. Lock is explicit, on idle, and when the page is
  hidden past a grace.
- **Status chip.** Locked, Connected, Read-only, Disconnected or Exited.
- **Focus guard.** Beside `pageCovered()` (`vt/web/src/view/shell/keydispatch.ts:70,159,171`).
  While the terminal holds focus every key goes to it, including Ctrl+C, Ctrl+[, Esc and Ctrl+S.
  One leave chord is checked first; confirm that no common terminal program uses it. Ctrl+6 opens
  the view. List both in the shortcuts glossary and the hover hints.
- **Phone controls.**
  - The 48 px key bar, with sticky Ctrl and Alt.
  - A line-input mode with a direct-typing toggle.
  - Paste, with the newline confirmation.
  - A font-size setting.
  - Grid fitting that generalises the composer's `fitComposerToKeyboard`
    (`vt/web/src/view/composer/keyboard.ts:403`) rather than copying it.
- **Terminal content.** OSC 8 links are limited to http(s) after a tap, OSC 52 writes are refused,
  and bracketed paste is on.

**Files.**

- `vt/web/src/view/documents/selector.ts` (the selector may move out of `view/documents`)
- `vt/web/src/view/shell/navigation.ts`, `keymap.ts`, `keydispatch.ts` and `viewkeys.ts`
- `vt/web/src/app/keyboard.ts` (the `showMajorView` union)
- `vt/web/src/app/main.js` (wiring; then `node web/build.mjs --write-entry-imports`)
- `vt/web/voice.html` (`#pane-shell`; then `node web/ids.mjs --write`)
- `vt/web/src/view/terminal/*.ts` (new) and its row in `vt/web/architecture.mjs`
- `vt/web/src/core/navigation/uistate.ts`
- `vt/web/src/core/api/serverfacts.ts`
- `vt/web/src/view/composer/keyboard.ts`
- `vt/web/styles/voice.json` and a new CSS part; desktop rules go in the `20-desktop-regime.css`
  block

**Focused tests.**

- `vt/tests/js/view/terminal.test.mjs` (new; add a line in `vt/tests/page_modules.rs`):
  - Shell is absent from the selector without the fact and present with it, and Ctrl+6 opens it.
  - The focus guard routes Ctrl+C, Ctrl+[, Esc and Ctrl+S to the terminal, and to the page after
    the leave chord.
  - Key-bar bytes:
    - Esc `0x1b`, Tab `0x09`;
    - Ctrl then `c` `0x03`, Ctrl then `[` `0x1b`;
    - Alt then `b` `ESC b`;
    - arrows `ESC [ D/C/A/B`;
    - PgUp and PgDn `ESC [ 5 ~` and `ESC [ 6 ~`.
  - A sticky modifier applies to exactly one key, and a second tap cancels it.
  - The line input sends the line plus `\r` once.
  - One `resize` per grid change, and none while the grid size holds (including the keyboard
    opening and closing).
  - Resume on a fake socket names the last chunk, and a `reset` renders one named line.
  - The token appears in zero storage writes, and reload presents Locked.
  - A newline paste asks once, a plain paste does not, an OSC 52 write changes no clipboard, and an
    OSC 8 non-http link opens nothing.
  - Output while scrolled up moves the view 0 px.
- `vt/tests/js/view/documents.test.mjs` and the three-view lists in `vt/scripts/screenshots.py`
  (`_PANES`, `_ensure_pane`) are updated.
- `page_build` checks ids parity, entry imports and the architecture rules.
- The full voice_page suite, all shards.
- Browser walk `vt/tests/terminal_browser.py`, with its own `vt/tests/dag.d/NNN-terminal-browser.yaml`
  step so it is gated. It runs against the real server, whose `[shell] command` is a scripted
  child, never a login shell:
  - type `echo hi` and Enter, and the output shows `hi`;
  - resize the window, and exactly one `resize` arrives;
  - reload, and Shell is back locked; unlock, and the earlier output replays from the ring;
  - the terminal asset is requested zero times before the first unlock.

**Stills** (new `Scene`s in `vt/scripts/screenshots.py`; phone and desktop profiles, light and
dark, keyboard open and closed where it applies):

- `shell-view-off`
- `shell-locked`
- `shell-connected`, with a prompt, a coloured listing and a full-screen program frame
- `shell-read-only`
- `shell-disconnected`
- `shell-exited`
- `shell-phone-keybar`
- `shell-phone-line-input`

Each comes with a build record naming the page assets and an advisory design review citing UI rule
numbers.

## Legs 7 and 8: review, gate, land, deploy disabled

- A fresh reviewer lane checks legs 3 to 6 against the issue's security rules and report Sections 5
  and 12. Findings are fixed in the owning leg, and its proofs re-run.
- The focused suites for every touched area, then one full gate on the exact tree. Credentials
  change, so the owner-UI focused path does not apply.
- Land on the gate's evidence, and deploy with `[shell]` off.
- The end-to-end phone proof runs through the public front on a test deployment. Measure the
  front's real idle limit for sockets there.
- The owner then enables the shell by setting the token.

## Leg 9 (later): the passkey step

The design is report Section 13: WebAuthn registration with the shell token plus a one-time code
printed on the host, and an assertion with `userVerification: "required"` on each unlock, verified
before the ticket is minted.

**Files.**

- `vt/src/shell/passkey.rs`
- a small credential file (mode 0600)
- `vt/src/http/api.rs`
- `vt/web/src/view/terminal/passkey.ts`

**Proofs**, from recorded assertions of a software authenticator fixture:

- A valid assertion mints one ticket.
- A replayed assertion is refused.
- A wrong origin, a wrong relying-party hash, a missing user-verified flag and a non-increasing
  counter are each refused by name.
- Registration without the one-time code is refused.

**Stills:** `shell-passkey` and `shell-passkey-refused`.

It gets its own issue and its own review.

## Security checklist (every leg)

- No route accepts the shell token except the shell routes. No other credential opens a shell.
- The shell is off by default, absent the table or with `enabled = false`, and the kill file
  works without a restart.
- `Origin` is checked on the upgrade.
- The ticket is single-use, lives 60 s, travels in the subprotocol list, and is never logged.
- No MCP tool or read-scope page reaches the shell.
- The child environment is an allowlist.
- Ending a session leaves no process behind.
- Audit lines record events, never keystrokes or output.
- `#![forbid(unsafe_code)]` stays in vibe-talk.
- The page carries a content-security policy before any deployment enables the shell.
