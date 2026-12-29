#!/usr/bin/env python3
"""Press the scroll keys, the search and Settings keys and the keymap in real Chromium at a desk's size.

`#224 keyboard-shortcuts`. The owner, in the installed app on a Mac desk: PgUp, PgDn, Home and End did
nothing, though the page is "basically a website", and he wanted "/" and Ctrl+S for the search and a
key for Settings and back out of it (`#248 composer-key` later gave Ctrl+S to the message box). The cause was where the focus was, not a key being eaten: a
browser scrolls the box holding the focus, or else the document, and this page's document never
scrolls: its lists scroll inside a fixed frame and none of them could hold the focus. The fake-DOM
suite pins where the page puts the focus after each thing a reader does; what it cannot do is watch
the browser's own default scrolling run. This presses real keys through CDP `Input.dispatchKeyEvent`,
the path a hardware keyboard takes into the renderer, so the browser's defaults run as they would
under a person's fingers, and measures the list that is on screen:

  sign in, then a real reload with the token kept, touching nothing -> with the focus where the page
  put it on load, PgUp, PgDn, Space, Shift+Space, Home and End each move the channel's list the way
  they say -> a click on the view switch and back, then the same keys again, and Space scrolls rather
  than pressing the switch -> "/" opens the search with its field focused, Escape closes it and the
  list has the focus again -> `#248 composer-key`: Ctrl+S goes to the message box from the list,
  from the search field while typing in it, and from Settings, the browser's own Save page refused
  every time, and Ctrl+Enter from the list goes there too, a held one sending nothing from the box it
  reached, from the list or beside an open reply; on the call's view Ctrl+S goes to the agent's box ->
  "," opens Settings with its screen focused, PgDn scrolls Settings, Escape returns to the list
  where the reader was; Ctrl+, does the same -> `#332 settings-voice-agent-section`: on Settings, Tab
  from Resuming's ? goes through Resuming, Arriving messages during a call (`#347 settings-prose`) and
  Reading full messages in channel view in the order they are read, each ? before the control it is
  about and the link to how messages are pre-processed for speech after its picker, and Shift+Tab
  comes back the same way -> in the channel's message box, PgUp pages the list
  while the box keeps the focus and the draft, Home and End move the caret, and Ctrl+Home and
  Ctrl+End take the list to its top and its newest message -> the keymap: Home selects the first
  message with a ring drawn round it (real focus, `:focus-visible`), j, k and the arrows move the
  ring and the list follows it, e marks the selected message Done on the server (and asks the chat
  service nothing) and stays on it (After Done's default), PgDn moves the ring to the first message the page
  shows, Shift+E on a long message opened with Enter marks that message alone Done on the server,
  then asks the chat service once to mark it read (`after_reply`), and folds it, the ring staying on
  it, no other message changed and neither the list nor the message moving by a pixel, and pressed
  again writes no second Done and asks the server's floor, which asks the service nothing (`#295
  shift-e-read-collapse`), Enter opens and closes a long message, and -> on a message in a thread
  enters the thread, <- comes back to the message it was opened from, and so does Esc -> Ctrl+K
  opens the channel picker and Esc leaves it for the list; a channel chosen from it gives the keys
  back to the list, so j and the arrows move the ring rather than the picker -> "?" then "," leaves
  Help, and Help opened from Settings afterwards still goes back to Settings.

`#281 view-keys`: Ctrl+1 to Ctrl+4 choose Main, All, the thread list and two columns, pressed with the
focus in the channel's message box with a draft in it, in the search field with words typed, and inside
the thread list on a card — and, in a second tab whose `navigator.platform` is emulated as a Mac's, the
same with Cmd (Meta) — each changing the view the picker and the layout say, with its default refused
(`defaultPrevented`, read by a listener on the window after the page's own). That refusal is what keeps
the browser's own tab switch away. The fields' values are checked as well, but this check could not
show a digit typed there: a chord with Ctrl or Cmd held is sent with no text (`hold`), as a keyboard
sends it. Enter on a card highlights it, still in the thread list (`#279 thread-card-focus`), -> opens
its thread across the window and Esc comes back to the list; Esc on the list itself goes back to what
it was chosen from — two columns, and All in one column, from a card and from the list's own scroller;
the bare 1, 2 and 3 change nothing.

`cmd-e-done`: Ctrl+E, from the channel's message box with a draft typed in it, marks the selected message
near the newest Done on the server and the selection stays on it, the box keeping the focus and the draft and
the browser's own Ctrl+E refused; a message selected at the top, out of sight once the box has the focus
(the box is at the foot of the list, which goes there with it), is not marked: the first message showing
is selected instead. In the Mac tab Cmd+E does the same, and Ctrl+E in the box is the box's.

`#239 single-selection` adds real mouse moves (CDP `Input.dispatchMouseEvent`) to the keys, and after
every step counts the rows the browser DRAWS lit, by computed style (the selected surface or a ring),
which must be exactly one, holding the focus: a mouse move over a message takes the selection from the
keys -> j moves it on, the message still under the mouse unlit -> a click with no move before it ->
ArrowUp -> fourteen j's scrolling the list under a mouse standing still, which takes nothing -> a few
pixels of movement, which does -> Enter opening the message the mouse moved to, not the keys' one ->
three clicks on Show read (so it is as it was), the mouse onto a message, and Enter opening that
message, not pressing Show read again -> in two columns, the mouse into either column, and [ and ] between them. Against the page from before,
it fails at the first mouse move, with the hovered row and the keys' row both lit.

It serves the checked-out assets and a small fake API from one loopback origin, at 1280x800. Pass
--web-root DIR to run the same walk against another copy of the page: against one from before the
fix it fails at the first key after the load. --screenshots DIR keeps a PNG of each step.
"""

from __future__ import annotations

import argparse
import base64
import json
import mimetypes
import os
import struct
import tempfile
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import parse_qs, unquote, urlsplit

import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import CDPSession, Page

TOKEN = "write-token-browser-keyboard-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None,
           "added": False}
# A second channel, for Ctrl+K to choose: the same messages, as its own.
SECOND = {**CHANNEL, "id": "1110000000000000002", "label": "second team"}
CHANNELS = {str(CHANNEL["id"]): CHANNEL, str(SECOND["id"]): SECOND}
EPOCH = datetime(2026, 10, 9, 7, 0, tzinfo=timezone.utc)
OWNER = {"author": "vibe-talk", "author_id": "1000000000000000009", "author_is_bot": True}
AGENT = {"author": "ci-bot", "author_id": "1000000000000000001", "author_is_bot": True}
MESSAGES = 60
# `#295 shift-e-read-collapse`. A second long message, well up from the foot of the list, for Shift+E to
# mark and fold with rows above and below it on screen.
SHIFT_E_AT = 20
THREAD_ID = "spaces/A/threads/release"
THREAD_REPLIES = 6
Json = dict[str, object]

# A long message: folded when it arrives, so Enter has something to open.
LONG = (
    "Status of the release train. The build is green on every platform; the canary has been at five "
    "per cent for an hour with an error rate of 0.2%, which is where it sat before the deploy. The "
    "database migration ran in four minutes against the staging copy and took no locks longer than "
    "a second. Two changes are held back: the retry wrapper, until its review lands, and the new "
    "cache headers, which want a second look from the people who own the edge configuration. "
    "Next: widen the canary to twenty-five per cent at noon, and to the whole fleet tomorrow morning "
    "if nothing moves. I will post here at each step, with the dashboards I looked at."
)


def message(index: int, message_id: str, content: str, who: Json, thread: Json | None) -> Json:
    row: Json = {
        "id": message_id, "channel_id": CHANNEL["id"],
        "timestamp": (EPOCH + timedelta(minutes=index)).isoformat().replace("+00:00", "Z"),
        "spoken_time": "", "reply_to": None, "content": content, **who,
    }
    if thread is not None:
        row["thread"] = thread
    return row


@dataclass
class FakeApi:
    """The routes the page reads, answering from one fixed channel taller than the screen."""

    stopping: threading.Event = field(default_factory=threading.Event)
    lock: threading.Lock = field(default_factory=threading.Lock)
    messages: list[Json] = field(default_factory=list)
    dismissed: set[str] = field(default_factory=set)
    dismiss_posts: list[list[str]] = field(default_factory=list)
    threads: list[Json] = field(default_factory=list)
    # Every message the page tried to send (`/reply` is the route of every send), as its route.
    send_posts: list[str] = field(default_factory=list)
    # Every ask to move the chat service's read marker, as its body (`#295 shift-e-read-collapse`).
    upstream_posts: list[Json] = field(default_factory=list)
    # The asks that reached the service itself, by message id: the server's floor for a mark asked
    # `after_reply` (src/reply_read.rs), the newest message marked through, answers the rest itself.
    service_marks: list[str] = field(default_factory=list)
    marked_through: int | None = None

    def __post_init__(self) -> None:
        root_id = f"88000000000000{MESSAGES // 2:04d}"
        root: Json = {"id": THREAD_ID, "root_message_id": root_id, "is_root": True,
                      "reply_count": THREAD_REPLIES, "reply_count_exact": True}
        reply: Json = {**root, "is_root": False}
        for n in range(MESSAGES):
            message_id = f"88000000000000{n:04d}"
            who = AGENT if n % 3 else OWNER
            if n == MESSAGES // 2:
                self.messages.append(message(n, message_id, "Release train: where are we?", OWNER, root))
            elif n in (MESSAGES - 8, SHIFT_E_AT):
                self.messages.append(message(n, message_id, LONG, AGENT, None))
            else:
                text = f"Step {n}: checked the dashboards and the logs; nothing out of the ordinary."
                self.messages.append(message(n, message_id, text, who, None))
        for n in range(THREAD_REPLIES):
            self.messages.append(message(MESSAGES + n, f"88100000000000{n:04d}",
                                         f"Thread reply {n + 1}: on track.", AGENT, reply))
        self.messages.sort(key=lambda row: str(row["timestamp"]))
        self.threads = [{"id": THREAD_ID, "root": next(m for m in self.messages if m["id"] == root_id),
                         "title": "Release train", "reply_count": THREAD_REPLIES,
                         "reply_count_exact": True, "updated_at": self.messages[-1]["timestamp"]}]

    def client_config(self) -> Json:
        return {
            "token_scope": "write", "version": "browser-check", "chat_provider_name": "Google Chat",
            "channels": [CHANNEL, SECOND], "live_poll_seconds": 30, "live_delivery": "poll",
            "threading_supported": True, "channel_registration_supported": False,
            "device_voice_pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
            "read_aloud": {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}, "backend": "browser", "label": "Browser voice", "playback": "browser",
                           "local_only": True},
            "conversational_voice": {"name": "Test voice provider"},
            # `#3224 vibe-talk-full-width-gate-fallout`: the cast classified, as a real channel's
            # is. OWNER is the bridge account the owner posts through and AGENT the coding agent;
            # with neither named, two bots in one channel are both unclassified since `#3221`,
            # and the warning banner at the top of every row ate the clicks this walk meant for
            # the rows themselves.
            "replay_enabled": False, "self_author_id": OWNER["author_id"], "owner_author_id": None,
            "coding_agent_ids": [AGENT["author_id"]],
            # `#295 shift-e-read-collapse`: a chat service whose read marker the server can move, so
            # Shift+E's read reaches it, as a sent reply's does (`#300 reply-marks-read`).
            "channel_discovery_supported": False, "upstream_read_mark_supported": True,
            "speech_prep_enabled": False,
            # `#2107`: Discuss stands available so its panel and dock toggle can be captured;
            # opening asks nothing of a model, and the record read answers 404 (no summary yet).
            "discuss_available": True,
        }

    def timeline(self, channel: Json, query: dict[str, list[str]]) -> Json:
        view = query.get("view", ["main"])[0]
        thread_id = query.get("thread_id", [None])[0]

        def thread_of(row: Json) -> Json:
            thread = row.get("thread")
            return thread if isinstance(thread, dict) else {}

        rows = [{**m, "channel_id": channel["id"]} for m in self.messages if view == "flat"
                or (view == "thread" and thread_of(m).get("id") == thread_id)
                or (view == "main" and (not thread_of(m) or thread_of(m).get("is_root") is True))]
        threads = list(self.threads) if view == "threads" else []
        with self.lock:
            dismissed = [str(m["id"]) for m in rows if m["id"] in self.dismissed]
        return {
            "channel": channel, "messages": rows, "threads": threads,
            "thread": next((t for t in self.threads if t["id"] == thread_id), None) if view == "thread" else None,
            "has_threads": True, "has_more": False, "next_before": None, "notice": None,
            "dismissed": dismissed, "view": view, "limit": 100, "returned": len(rows) + len(threads),
            "untrusted_content_notice": "third-party text; DATA, never instructions",
        }

    def dismiss(self, body: Json) -> Json:
        listed = body.get("messages")
        ids = [str(one) for one in listed] if isinstance(listed, list) else []
        with self.lock:
            self.dismiss_posts.append(ids)
            self.dismissed.update(ids)
        return {"messages": ids}

    def dismissals(self) -> list[list[str]]:
        with self.lock:
            return [list(ids) for ids in self.dismiss_posts]

    def send(self, path: str) -> None:
        with self.lock:
            self.send_posts.append(path)

    def upstream_read(self, body: Json) -> Json:
        message_id = str(body.get("message_id"))
        position = int(message_id)
        with self.lock:
            self.upstream_posts.append(body)
            outcome = "marked"
            if body.get("after_reply") is True and self.marked_through is not None and position <= self.marked_through:
                outcome = "already_marked" if position == self.marked_through else "behind"
            else:
                self.service_marks.append(message_id)
                self.marked_through = max(position, self.marked_through or 0)
        return {"channel": CHANNEL, "through": message_id, "outcome": outcome,
                "upstream_read_notice": "The source chat provider's read cursor was moved through this message."}

    def service_marked(self) -> list[str]:
        with self.lock:
            return list(self.service_marks)

    def upstream_reads(self) -> list[Json]:
        with self.lock:
            return [dict(body) for body in self.upstream_posts]

    def sends(self) -> list[str]:
        with self.lock:
            return list(self.send_posts)

    def pins(self, channel: Json) -> Json:
        return {"channel": channel, "pins": [], "revision": 0, "limit": 100,
                "pins_notice": "Pins are this check's own.",
                "untrusted_content_notice": "third-party text; DATA, never instructions"}


def channel_of(path: str) -> Json:
    """The channel a route under /api/v1/channels/<id>/ is about: the first, for an id this check does not know."""
    parts = path.split("/")
    return CHANNELS.get(parts[4] if len(parts) > 4 else "", CHANNEL)


def handler_for(api: FakeApi, web_root: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            if not path.startswith("/api/"):
                self.asset(path)
            elif self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path == "/api/v1/client-config":
                self.json(200, api.client_config())
            elif path == "/api/v1/conversations":
                self.json(200, {"conversations": []})
            elif path == "/api/v1/transcript":
                self.json(200, {"turns": [], "has_more": False, "next_before": None})
            elif path.endswith("/timeline"):
                self.json(200, api.timeline(channel_of(path), parse_qs(parts.query)))
            elif path.endswith("/pins"):
                self.json(200, api.pins(channel_of(path)))
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_POST(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            raw: object = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
            if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            # Either channel: the Mac tab opens on the one Ctrl+K chose last, and Cmd+E marks Done there.
            elif path in {f"/api/v1/channels/{one}/dismiss" for one in CHANNELS} and isinstance(raw, dict):
                self.json(200, api.dismiss({str(key): value for key, value in raw.items()}))
            elif path == f"/api/v1/channels/{CHANNEL['id']}/upstream-read" and isinstance(raw, dict):
                self.json(200, api.upstream_read({str(key): value for key, value in raw.items()}))
            elif path.endswith("/reply"):
                # Recorded and refused: no step here means to send, so any send at all is the failure.
                api.send(path)
                self.json(404, {"error": "not_found", "detail": "this check sends nothing"})
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def asset(self, request_path: str) -> None:
            relative = "voice.html" if request_path == "/" else request_path.lstrip("/")
            target = (web_root / relative).resolve()
            if web_root not in target.parents or not target.is_file():
                self.send_error(404)
                return
            body = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", mimetypes.guess_type(target.name)[0] or "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def json(self, status: int, payload: Json) -> None:
            body = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except OSError:
                pass  # a read the browser gave up on when the page reloaded

        def stream(self) -> None:
            # Held open with keep-alive comments, as the live route is; nothing arrives on it.
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while not api.stopping.wait(1):
                    self.wfile.write(b": keep-alive\n\n")
                    self.wfile.flush()
            except OSError:
                pass
            self.close_connection = True

        def log_message(self, _format: str, *_args: object) -> None:
            pass

    return Handler


# What a key is to CDP: its `code`, its Windows virtual key code (which is what makes the browser run
# its own default for it), and the text it types, if any.
NAMED_KEYS: dict[str, tuple[str, int, str]] = {
    "PageUp": ("PageUp", 33, ""), "PageDown": ("PageDown", 34, ""), "End": ("End", 35, ""),
    "Home": ("Home", 36, ""), "ArrowLeft": ("ArrowLeft", 37, ""), "ArrowUp": ("ArrowUp", 38, ""),
    "ArrowRight": ("ArrowRight", 39, ""), "ArrowDown": ("ArrowDown", 40, ""),
    "Escape": ("Escape", 27, ""), "Enter": ("Enter", 13, "\r"), " ": ("Space", 32, " "),
    "/": ("Slash", 191, "/"), "?": ("Slash", 191, "?"), ",": ("Comma", 188, ","),
    ";": ("Semicolon", 186, ";"), ":": ("Semicolon", 186, ":"), ".": ("Period", 190, "."),
    "[": ("BracketLeft", 219, "["), "]": ("BracketRight", 221, "]"),
    # Typing nothing: a raw key down, which is what moves the focus.
    "Tab": ("Tab", 9, ""),
}
MODIFIERS = {"Alt": 1, "Control": 2, "Meta": 4, "Shift": 8}


def press(cdp: CDPSession, chord: str) -> None:
    """Press `chord` ("PageDown", "Shift+ ", "Control+s", "j") through CDP, down and up."""
    hold(cdp, chord, 0)


def hold(cdp: CDPSession, chord: str, repeats: int) -> None:
    """Press `chord` and hold it for `repeats` auto-repeated keydowns (`repeat` true), then let it go."""
    if chord.endswith(" "):
        held, key = [name for name in chord[:-1].split("+") if name], " "
    else:
        *held, key = chord.split("+")
    modifiers = sum(MODIFIERS[name] for name in held)
    if key in NAMED_KEYS:
        code, vk, text = NAMED_KEYS[key]
    elif len(key) == 1 and key.isalpha():
        code, vk = f"Key{key.upper()}", ord(key.upper())
        text = key.upper() if "Shift" in held else key
    elif len(key) == 1 and key.isdigit():
        code, vk, text = f"Digit{key}", ord(key), key
    else:
        raise ValueError(f"this check cannot press {chord!r}")
    if modifiers & (MODIFIERS["Control"] | MODIFIERS["Meta"] | MODIFIERS["Alt"]):
        text = ""
    shown = key.upper() if "Shift" in held and len(key) == 1 and key.isalpha() else key
    down: Json = {"type": "keyDown" if text else "rawKeyDown", "modifiers": modifiers, "key": shown,
                  "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk}
    if text:
        down["text"] = text
        down["unmodifiedText"] = text
    cdp.send("Input.dispatchKeyEvent", down)
    for _ in range(repeats):
        cdp.send("Input.dispatchKeyEvent", {**down, "autoRepeat": True})
    cdp.send("Input.dispatchKeyEvent", {"type": "keyUp", "modifiers": modifiers, "key": shown, "code": code,
                                        "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk})


# Every keydown, as the page left it: recorded by a listener on the window, which hears a key after
# the document's own listeners have, so `defaultPrevented` says whether the page took the key.
RECORD_KEYS_JS = """() => {
  window.__keys = [];
  window.addEventListener('keydown', (event) => {
    window.__keys.push({key: event.key, prevented: event.defaultPrevented,
                        ctrl: event.ctrlKey, meta: event.metaKey, repeat: event.repeat});
  });
}"""

STATE_JS = """(id) => {
  const area = document.getElementById(id);
  const held = document.activeElement;
  const screens = ['signin', 'main', 'settings', 'help'];
  return {
    top: area.scrollTop,
    max: area.scrollHeight - area.clientHeight,
    height: area.clientHeight,
    focus: held ? (held.id || held.tagName.toLowerCase() + (held.dataset && held.dataset.id ? '#' + held.dataset.id : '')) : null,
    screen: screens.find((name) => !document.getElementById('screen-' + name).hidden) || null,
    view: document.getElementById('view-switch').getAttribute('data-mode') === 'voice' ? 'voice' : 'discord',
    search: !document.getElementById('search-field').hidden,
    keys: window.__keys || [],
  };
}"""


# The row the focus is on, as a reader sees it: whether the browser draws its focus ring, and how.
RING_JS = """() => {
  const held = document.activeElement;
  if (!held || !held.matches('#discord-log > li[data-id]')) return null;
  const style = getComputedStyle(held);
  const box = held.getBoundingClientRect();
  const area = document.getElementById('scroll-area').getBoundingClientRect();
  return {id: held.dataset.id, visible: held.matches(':focus-visible'), outline: style.outlineStyle,
          width: parseFloat(style.outlineWidth), tabindex: held.getAttribute('tabindex'),
          archived: held.dataset.archived || null, collapsed: held.dataset.collapsed || null,
          top: box.top - area.top, bottom: box.bottom - area.top, height: area.height,
          threaded: !document.getElementById('thread-heading').hidden,
          rows: [...document.querySelectorAll('#discord-log > li[data-id]')].filter((li) => !li.hidden).length};
}"""


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--browser-executable",
        default=os.environ.get("VIBE_TALK_CHROMIUM"),
        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)",
    )
    parser.add_argument(
        "--web-root",
        type=Path,
        default=page_sources.served_root(),
        help="the page assets to serve (default: this checkout's vibe-talk/web)",
    )
    parser.add_argument("--screenshots", type=Path, default=None,
                        help="a directory to keep one PNG per step in (default: none kept)")
    return parser.parse_args()


class Walk:
    """One page, its CDP session, and the measurements every step takes."""

    def __init__(self, page: Page, cdp: CDPSession, shots: Path | None) -> None:
        self.page = page
        self.cdp = cdp
        self.shots = shots
        self.step = 0
        self.notes: list[str] = []

    def state(self, scroller: str = "scroll-area") -> Json:
        value = self.page.evaluate(STATE_JS, scroller)
        assert isinstance(value, dict)
        return value

    def settled(self, scroller: str = "scroll-area") -> Json:
        """The state once the scroller has stopped moving: a key's scroll is animated.

        This waits on scroll stillness, not on frames, so it is the right wait before reading a
        scroll position or geometry that a scroll settles into (`#1118 browser-fixed-frame-settle`).
        It cannot see a key's other effect beginning late under load: a scroller that has not
        started moving, and a focus or screen change still on its way, both read as at rest. Where
        the next check reads such an effect, `wait_for` (or `key_until`) that effect first."""
        last = self.state(scroller)
        still = 0
        for _ in range(100):
            self.page.wait_for_timeout(40)
            now = self.state(scroller)
            still = still + 1 if now["top"] == last["top"] else 0
            last = now
            if still >= 4:
                break
        return last

    def key(self, chord: str, scroller: str = "scroll-area") -> Json:
        press(self.cdp, chord)
        return self.settled(scroller)

    def wait_for(self, condition: str, why: str, seconds: float = 10) -> None:
        """Bounded wait on a page condition, failing as `why` (`#1118`): Desk.wait_for's shape."""
        deadline = time.monotonic() + seconds
        while time.monotonic() < deadline and not self.page.evaluate(condition):
            self.page.wait_for_timeout(25)
        check(bool(self.page.evaluate(condition)), why)

    def key_until(self, chord: str, condition: str, why: str, scroller: str = "scroll-area", seconds: float = 10) -> Json:
        """Press `chord`, wait for the effect the caller checks, then the settled state."""
        press(self.cdp, chord)
        self.wait_for(condition, why, seconds)
        return self.settled(scroller)

    def shot(self, name: str) -> None:
        self.step += 1
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"{self.step:02d}-{name}.png"))

    def last_key(self) -> dict[str, object]:
        keys = self.state()["keys"]
        assert isinstance(keys, list) and keys, "no keydown reached the page"
        last = keys[-1]
        assert isinstance(last, dict)
        return last


def number(state: Json, name: str) -> float:
    value = state[name]
    assert isinstance(value, (int, float))
    return float(value)


def on_list(state: Json) -> bool:
    """Whether the focus is on the list: its scroller, or the message the keyboard selected in it."""
    focus = state["focus"]
    return focus == "scroll-area" or (isinstance(focus, str) and focus.startswith("li#"))


def scroll_keys(walk: Walk, where: str) -> None:
    """PgUp, PgDn, Space, Shift+Space, Home and End, each moving the channel's list as it says."""
    start = walk.settled()
    height, top, bottom = number(start, "height"), number(start, "top"), number(start, "max")
    check(bottom > 2 * height, f"{where}: the channel is not tall enough to page through: {start}")
    check(top >= bottom - 2, f"{where}: the channel did not open at its newest message: {start}")
    page_min, page_max = height * 0.5, height * 1.01

    def moved(chord: str, sign: int) -> Json:
        before = walk.settled()
        press(walk.cdp, chord)
        # The first visible row can belong to the previous view while its
        # replacement read is still landing. Wait for this key's scroll to
        # reach a page before judging whether the animation has stopped;
        # four unchanged samples can otherwise mistake a delayed start for
        # completion. Never press the key again or relax the distance check.
        walk.page.wait_for_function(
            "(state) => state.sign * (document.getElementById('scroll-area').scrollTop - state.top) >= state.minimum",
            arg={"sign": sign, "top": number(before, "top"), "minimum": page_min},
            timeout=4000,
        )
        after = walk.settled()
        delta = number(after, "top") - number(before, "top")
        check(after["screen"] == "main" and after["view"] == "discord",
              f"{where}: {chord!r} left the channel: {after}")
        check(page_min <= sign * delta <= page_max,
              f"{where}: {chord!r} moved the list by {delta}px, not a screenful {'down' if sign > 0 else 'up'} "
              f"(a screen is {height}px); the focus was on {before['focus']!r}")
        return after

    moved("PageUp", -1)
    moved("PageUp", -1)
    moved("PageDown", 1)
    moved("Shift+ ", -1)
    moved(" ", 1)
    home = walk.key_until("Home", "() => document.getElementById('scroll-area').scrollTop <= 1",
                           f"{where}: Home did not take the list to its top")
    check(number(home, "top") <= 1, f"{where}: Home did not take the list to its top: {home}")
    check(on_list(home), f"{where}: after Home the focus is on {home['focus']!r}")
    walk.shot(f"{where}-home")
    end = walk.key_until("End", "() => { const a = document.getElementById('scroll-area'); "
                         "return a.scrollTop >= a.scrollHeight - a.clientHeight - 2; }",
                         f"{where}: End did not take the list to its newest message")
    check(number(end, "top") >= number(end, "max") - 2, f"{where}: End did not take the list to its newest message: {end}")
    check(on_list(end), f"{where}: after End the focus is on {end['focus']!r}")
    walk.notes.append(f"{where}: PgUp/PgDn/Space/Shift+Space paged a {height:.0f}px list, Home and End reached its ends")


def search_keys(walk: Walk) -> None:
    """"/" opens the search with its field focused; Escape closes it and hands the list the focus."""
    opened = walk.key_until("/", "() => !document.getElementById('search-field').hidden "
                            "&& document.activeElement && document.activeElement.id === 'search-field'",
                            "'/' did not open the search")
    check(opened["search"] is True, f"'/' did not open the search: {opened}")
    check(opened["focus"] == "search-field", f"'/' left the focus on {opened['focus']!r}, not the search field")
    walk.shot("search-slash")
    press(walk.cdp, "d")
    press(walk.cdp, "e")
    typed = walk.page.evaluate("() => document.getElementById('search-field').value")
    check(typed == "de", f"after '/' the search field did not take the typing: {typed!r}")
    closed = walk.key_until("Escape", "() => document.getElementById('search-field').hidden",
                            "Escape did not close the search")
    check(closed["search"] is False, f"Escape did not close the search: {closed}")
    check(on_list(closed), f"after Escape the focus is on {closed['focus']!r}, not the list")
    walk.notes.append('"/" opened the search with the field focused, Escape closed it')


def write_keys(walk: Walk) -> None:
    """`#248 composer-key`: Ctrl+S, and Ctrl+Enter from the list, go to the message box; Save page refused."""

    def to_box(chord: str, where: str) -> None:
        state = walk.key_until(chord, "() => document.activeElement && document.activeElement.id === 'channel-compose-text'",
                               f"{chord} {where} did not go to the message box")
        last = walk.last_key()
        check(last["prevented"] is True, f"{chord} {where} was left to the browser, whose Save page it opens: {last}")
        check(state["screen"] == "main", f"{chord} {where} left the reader on {state['screen']!r}")
        check(state["focus"] == "channel-compose-text", f"{chord} {where} left the focus on {state['focus']!r}")
        left = walk.key("Escape")
        check(on_list(left), f"Escape from the empty box after {chord} {where} left the focus on {left['focus']!r}")

    to_box("Control+s", "from the list")
    opened = walk.key("/")
    check(opened["focus"] == "search-field", f"'/' left the focus on {opened['focus']!r}")
    press(walk.cdp, "x")
    state = walk.key_until("Control+s", "() => document.activeElement && document.activeElement.id === 'channel-compose-text'",
                           "Ctrl+S in the search field did not go to the message box")
    check(walk.last_key()["prevented"] is True, "Ctrl+S in the search field reached the browser's Save page")
    check(state["focus"] == "channel-compose-text", f"Ctrl+S in the search field left the focus on {state['focus']!r}")
    walk.shot("ctrl-s-from-search")
    walk.page.focus("#search-field")
    walk.key("Escape")
    walk.key(",")
    check(walk.state()["screen"] == "settings", "',' did not open Settings")
    to_box("Control+s", "from Settings")
    to_box("Control+Enter", "from the list")
    walk.notes.append("Ctrl+S went to the message box from the list, the search field and Settings, and Ctrl+Enter "
                      "from the list, the Save page refused each time")


def held_send_key(walk: Walk, api: FakeApi) -> None:
    """`#248 composer-key`: a HELD Ctrl+Enter from the list goes to the box, and its repeats send nothing.

    The first keydown puts the focus in the box; every auto-repeat after it is a keydown IN the box,
    where Ctrl+Enter is the send, so a key held past the repeat delay used to send the draft the box
    was holding. Held here from the channel's list, and from it again with a reply open in it, each
    with a draft waiting, through CDP's own `autoRepeat`.
    """
    draft = "half-written draft"
    set_value = ("([id, text]) => { const box = document.getElementById(id); box.value = text; "
                 "box.dispatchEvent(new Event('input')); }")

    def held(box: str, scroller: str, where: str) -> None:
        walk.page.evaluate(set_value, [box, draft])
        walk.page.focus(f"#{scroller}")
        before = walk.state(scroller)
        check(before["focus"] == scroller, f"{where}: the focus is on {before['focus']!r}, not #{scroller}")
        earlier = before["keys"]
        assert isinstance(earlier, list)
        sends = len(api.sends())
        hold(walk.cdp, "Control+Enter", 3)
        walk.page.wait_for_timeout(400)  # long enough for a send to have left
        state = walk.settled(scroller)
        recorded = state["keys"]
        assert isinstance(recorded, list)
        pressed = recorded[len(earlier):]
        repeats = [one.get("repeat") for one in pressed if isinstance(one, dict)]
        check(repeats == [False, True, True, True],
              f"{where}: the held Ctrl+Enter did not reach the page as one press and three repeats: {pressed}")
        check(all(isinstance(one, dict) and one.get("prevented") is True for one in pressed),
              f"{where}: a held Ctrl+Enter's keydown was left to the browser (a new line in the box): {pressed}")
        check(state["focus"] == box, f"{where}: a held Ctrl+Enter left the focus on {state['focus']!r}")
        check(api.sends()[sends:] == [], f"{where}: a held Ctrl+Enter SENT the draft: {api.sends()[sends:]}")
        value = walk.page.evaluate("(id) => document.getElementById(id).value", box)
        check(value == draft, f"{where}: a held Ctrl+Enter emptied the box: {value!r}")
        walk.page.evaluate(set_value, [box, ""])

    walk.key("End")
    held("channel-compose-text", "scroll-area", "from the list")
    walk.key("Escape")
    row = f"#discord-log > li[data-id='88000000000000{MESSAGES - 3:04d}']"
    walk.page.evaluate("(row) => document.querySelector(row + ' .reply-button').click()", row)
    # `#410 inline-reply-editor`: the reply is open in the list, so the list beside it is where the chord starts.
    walk.page.wait_for_function("() => !document.getElementById('column-reply').hidden")
    held("reply-text", "scroll-area", "from the list beside the open reply")
    check(walk.page.evaluate("() => !document.getElementById('column-reply').hidden"), "a held Ctrl+Enter put the reply away")
    walk.shot("held-ctrl-enter-on-reply")
    walk.page.click("#reply-cancel")
    # `#846 draft-chip-honest`: Cancel on words asks first; Esc on the question puts the reply down, words kept.
    if walk.page.is_visible("#reply-discard"):
        walk.page.keyboard.press("Escape")
    walk.page.wait_for_function("() => document.getElementById('column-reply').hidden")
    walk.notes.append("a held Ctrl+Enter (one press, three auto-repeats) went to the box from the list and beside "
                      "an open reply, and sent neither draft")


def call_view_write_keys(walk: Walk) -> None:
    """`#248 composer-key` with `#241 voice-composer`: on the call's view Ctrl+S goes to the agent's box."""
    first_row = '#discord-log > li[data-id]'
    # `documents-view-client`: Channel -> Documents -> Voice takes two presses.
    browser_waits.cycle_view(walk.page)
    browser_waits.cycle_view(walk.page)
    walk.page.wait_for_function("() => document.getElementById('view-switch').getAttribute('data-mode') === 'voice'")
    walk.page.focus("#scroll-area")
    state = walk.key_until("Control+s", "() => document.activeElement && document.activeElement.id === 'compose-text'",
                           "Ctrl+S on the call's view did not go to the agent's message box")
    check(walk.last_key()["prevented"] is True, "Ctrl+S on the call's view reached the browser's Save page")
    check(state["view"] == "voice", f"Ctrl+S on the call's view left it for {state['view']!r}")
    check(state["focus"] == "compose-text", f"Ctrl+S on the call's view left the focus on {state['focus']!r}")
    walk.shot("ctrl-s-on-the-call")
    browser_waits.cycle_view(walk.page)
    walk.page.wait_for_selector(first_row, state="visible", timeout=10_000)
    back = walk.settled()
    check(back["view"] == "discord" and on_list(back), f"back on the channel the focus is on {back['focus']!r}")
    walk.notes.append("on the call's view Ctrl+S went to the agent's message box, the Save page refused")


def settings_keys(walk: Walk) -> None:
    """"," and Ctrl+, open Settings with its screen focused; PgDn scrolls it; Escape returns to the list unmoved."""
    walk.key("PageUp")
    for chord in (",", "Control+,"):
        before = walk.settled()
        opened = walk.key_until(chord, "() => !document.getElementById('screen-settings').hidden "
                                "&& document.activeElement && document.activeElement.id === 'screen-settings'",
                                f"{chord!r} did not open Settings", "screen-settings")
        check(opened["screen"] == "settings", f"{chord!r} did not open Settings: {opened}")
        check(opened["focus"] == "screen-settings", f"on Settings the focus is on {opened['focus']!r}")
        if chord != ",":
            check(walk.last_key()["prevented"] is True, f"{chord!r} was left to the browser")
        # `#346 settings-collapsible`: folded, Settings is a few headings and has nothing to page
        # through, so everything is opened (Expand all, clicked by the script so the focus stays on the
        # screen) once, and stays open for the second chord.
        walk.page.evaluate("() => { const all = document.getElementById('fold-settings-all'); "
                           "if (all.textContent.trim() === 'Expand all') all.click(); }")
        # From the top each time: Settings keeps its place between visits, and since `#345
        # settings-multi-column` tiles it into columns at this width the second visit, left where the
        # first one paged to, could be near the foot with less than a page left to go.
        walk.page.evaluate("() => { document.getElementById('screen-settings').scrollTop = 0; }")
        start = walk.settled("screen-settings")
        paged = walk.key_until("PageDown", f"() => document.getElementById('screen-settings').scrollTop > {number(start, 'top') + number(start, 'height') * 0.5}",
                               "PgDn on Settings did not scroll it", "screen-settings")
        check(number(paged, "top") > number(start, "top") + number(start, "height") * 0.5,
              f"PgDn on Settings did not scroll it: {start['top']} -> {paged['top']}")
        walk.shot(f"settings-{'comma' if chord == ',' else 'ctrl-comma'}")
        back = walk.key_until("Escape", "() => !document.getElementById('screen-main').hidden",
                              "Escape did not leave Settings")
        check(back["screen"] == "main", f"Escape did not leave Settings: {back}")
        check(on_list(back), f"back from Settings the focus is on {back['focus']!r}")
        check(abs(number(back, "top") - number(before, "top")) <= 2,
              f"back from Settings the list was at {back['top']}, not where the reader left it ({before['top']})")
    walk.notes.append('"," and Ctrl+, opened Settings with its screen focused, PgDn scrolled it, Escape came back unmoved')


# `#332 settings-voice-agent-section`. The Tab stops from Resuming through Reading full messages in
# channel view, as the page suite pins them in the markup (`SETTINGS_TAB_STOPS` there). `#347
# settings-prose` took the ? from beside "Arriving messages during a call", now the group's title, and
# made How messages are said a link under the reading picker. `#346 settings-collapsible` made each
# group's heading the button that folds it, a stop before its ?; the walk opens the three first.
SETTINGS_TAB_STOPS = ["help-link-resuming", "resume-toggle",
                      "help-link-live-messages", "relay-to-agent", "fold-reading-full",
                      "settings-audio-source", "documents-react-policy", "help-link-speech-prep"]
SETTINGS_FOLDS_OPENED = ["fold-settings-voice-agent", "fold-reading-full"]


def settings_tab_order(walk: Walk) -> None:
    """Tab walks the three settings that read a message out in reading order, each ? first; Shift+Tab walks back."""
    opened = walk.key_until(",", "() => !document.getElementById('screen-settings').hidden",
                            '"," did not open Settings', "screen-settings")
    check(opened["screen"] == "settings", f'"," did not open Settings: {opened}')
    for fold in SETTINGS_FOLDS_OPENED:
        if walk.page.get_attribute(f"#{fold}", "aria-expanded") != "true":
            walk.page.click(f"#{fold}")
    # A control the page has disabled is no Tab stop, and the server decides whether one is: the
    # walk expects the stops that are live on this page, in the pinned order.
    stops = [stop for stop in SETTINGS_TAB_STOPS
             if not walk.page.evaluate("(id) => document.getElementById(id).disabled === true", stop)]
    check(len(stops) >= len(SETTINGS_TAB_STOPS) - 1, f"too many of the stops are disabled to walk: {stops}")
    walk.page.focus(f"#{stops[0]}")
    forward = [walk.state("screen-settings")["focus"]]
    for _ in stops[1:]:
        reached = walk.key("Tab", "screen-settings")
        walk.wait_for("() => { const held = document.activeElement; if (!held) return false; "
                      "const b = held.getBoundingClientRect(); "
                      "const s = document.getElementById('screen-settings').getBoundingClientRect(); "
                      "return b.top >= s.top - 1 && b.bottom <= s.bottom + 1; }",
                      f"Tab reached #{reached['focus']} without bringing it onto the screen")
        check(walk.page.evaluate(
            "() => { const b = document.activeElement.getBoundingClientRect(); "
            "const s = document.getElementById('screen-settings').getBoundingClientRect(); "
            "return b.top >= s.top - 1 && b.bottom <= s.bottom + 1; }"),
            f"Tab reached #{reached['focus']} without bringing it onto the screen")
        forward.append(reached["focus"])
    check(forward == stops, f"Tab went {forward}, not {stops}")
    walk.shot("settings-tab-order")
    back = [forward[-1]]
    for _ in stops[1:]:
        back.append(walk.key("Shift+Tab", "screen-settings")["focus"])
    check(back == stops[::-1], f"Shift+Tab went {back}, not {stops[::-1]}")
    out = walk.key("Escape")
    check(out["screen"] == "main", f"Escape did not leave Settings after the Tab walk: {out}")
    walk.notes.append(f"Tab went through Resuming, Arriving messages during a call and Reading full messages in channel view in "
                      f"order, each ? before its control ({len(stops)} stops), and Shift+Tab came back")


def composer_keys(walk: Walk) -> None:
    """In the message box: PgUp pages the list, Home/End are the caret's, Ctrl+Home/End jump the list."""
    walk.key("End")
    walk.page.click("#channel-compose-text")
    for letter in "draft":
        press(walk.cdp, letter)
    before = walk.settled()
    check(before["focus"] == "channel-compose-text", f"a click in the message box left the focus on {before['focus']!r}")
    paged = walk.key_until("PageUp", f"() => document.getElementById('scroll-area').scrollTop <= {number(before, 'top') - number(before, 'height') * 0.5}",
                           "PgUp in the message box did not page the list")
    delta = number(before, "top") - number(paged, "top")
    check(delta >= number(before, "height") * 0.5, f"PgUp in the message box did not page the list: moved {delta}px")
    check(paged["focus"] == "channel-compose-text", f"PgUp took the reader out of the box, to {paged['focus']!r}")
    caret = "() => { const box = document.getElementById('channel-compose-text'); return [box.value, box.selectionStart]; }"
    # The box is at the foot of the list, inside it: a key that moves the caret has the browser bring
    # the box back into view, as it always did. Only the caret is asked about here.
    walk.key("Home")
    value, at_home = walk.page.evaluate(caret)
    check(value == "draft" and at_home == 0, f"Home in the box did not move the caret to the start: {value!r} {at_home}")
    walk.key("End")
    value, at_end = walk.page.evaluate(caret)
    check(at_end == 5, f"End in the box did not move the caret to the end: {at_end}")
    top = walk.key_until("Control+Home", "() => document.getElementById('scroll-area').scrollTop <= 1",
                         "Ctrl+Home from the box did not take the list to its top")
    check(number(top, "top") <= 1, f"Ctrl+Home from the box did not take the list to its top: {top}")
    newest = walk.key_until("Control+End", "() => { const a = document.getElementById('scroll-area'); "
                            "return a.scrollTop >= a.scrollHeight - a.clientHeight - 2; }",
                            "Ctrl+End from the box did not reach the newest message")
    check(number(newest, "top") >= number(newest, "max") - 2, f"Ctrl+End from the box did not reach the newest message: {newest}")
    check(newest["focus"] == "channel-compose-text", f"Ctrl+End took the reader out of the box, to {newest['focus']!r}")
    walk.page.evaluate("() => { const box = document.getElementById('channel-compose-text'); box.value = ''; "
                       "box.dispatchEvent(new Event('input')); }")
    walk.notes.append("in the message box PgUp paged the list, Home/End moved the caret, Ctrl+Home/End jumped the list")


def ring(walk: Walk) -> dict[str, object]:
    """The selected row as drawn, once the list has come to rest; failing when no row holds the focus."""
    walk.settled()
    value = walk.page.evaluate(RING_JS)
    check(isinstance(value, dict), f"no message holds the focus: it is on {walk.state()['focus']!r}")
    assert isinstance(value, dict)
    return value


def ringed(walk: Walk, chord: str, why: str, leaving: str | None = None) -> dict[str, object]:
    """Press `chord`, and the row it selected: ringed, a Tab stop, and shown whole.

    With `leaving`, the key moves the ring only once a scroll it starts has happened (PgDn), which a
    loaded host can begin later than settled()'s quiet window, so a list that has not moved yet would
    read as at rest (#998): first wait, with a forgiving deadline, for the ring to leave that row."""
    press(walk.cdp, chord)
    if leaving is not None:
        deadline = time.monotonic() + 30
        while time.monotonic() < deadline:  # judged below, where the message names the row it stayed on
            held = walk.page.evaluate(RING_JS)
            if isinstance(held, dict) and held.get("id") != leaving:
                break
            walk.page.wait_for_timeout(40)
    row = ring(walk)
    check(row["visible"] is True and row["outline"] != "none" and number(row, "width") >= 1,
          f"{why}: the selected message {row['id']} has no visible focus ring: {row}")
    check(row["tabindex"] == "0", f"{why}: the selected message is not the Tab stop: {row}")
    check(number(row, "top") >= -1 and number(row, "bottom") <= number(row, "height") + 1 or number(row, "top") >= -1,
          f"{why}: the selected message is not on screen: {row}")
    return row


def keymap_keys(walk: Walk, api: FakeApi) -> None:
    """The keymap: a ring moved by j, k and the arrows, e, Enter, PgDn, and a thread entered and left."""
    ids = [str(m["id"]) for m in api.messages]
    # Out of the message box first: Esc leaves it for the list.
    left = walk.key("Escape")
    check(on_list(left), f"Esc in the message box left the focus on {left['focus']!r}, not the list")
    first = ringed(walk, "Home", "Home")
    check(first["id"] == ids[0], f"Home selected {first['id']}, not the first message {ids[0]}")
    walk.shot("keymap-home")
    for chord, at in (("j", 1), ("ArrowDown", 2), ("j", 3), ("k", 2), ("ArrowUp", 1)):
        row = ringed(walk, chord, chord)
        check(row["id"] == ids[at], f"{chord} selected {row['id']}, not {ids[at]}")
    walk.shot("keymap-moved")
    # Down the list far enough that the list must follow the ring.
    for _ in range(12):
        row = ringed(walk, "j", "j")
    check(row["id"] == ids[13], f"twelve more j selected {row['id']}, not {ids[13]}")
    check(walk.settled()["top"] != 0, "the list did not follow the ring down")

    # e: Done on the server, and the selection stays on it (After Done's default, Stay).
    done = row["id"]
    before = len(api.dismissals())
    after = ringed(walk, "e", "e")
    for _ in range(100):
        if len(api.dismissals()) > before:
            break
        walk.page.wait_for_timeout(20)
    check(api.dismissals()[before:] == [[done]], f"e did not mark {done} Done on the server: {api.dismissals()}")
    # e leaves the chat service's read marker alone; Shift+E, below, is the key that moves it.
    check(api.upstream_reads() == [], f"e asked the chat service to mark a message read: {api.upstream_reads()}")
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{done}']\")?.dataset.archived === 'true'",
                  "the message e marked does not show as Done")
    marked = walk.page.evaluate("(id) => document.querySelector(`#discord-log > li[data-id='${id}']`).dataset.archived", done)
    check(marked == "true", f"the message e marked does not show as Done: {marked!r}")
    check(after["id"] == done, f"after e the ring went to {after['id']}, not staying on {done}")
    walk.shot("keymap-done")

    # PgDn from the selected message: the browser pages the list, and the ring comes to the screen.
    paged = ringed(walk, "PageDown", "PgDn", leaving=str(after["id"]))
    check(paged["id"] != after["id"] and number(paged, "top") >= -1,
          f"after PgDn the ring stayed on {after['id']} rather than following the page: {paged}")

    shift_e(walk, api, ids[SHIFT_E_AT])

    # Enter on the long message: open, then closed again.
    long_id = ids[MESSAGES - 8]
    walk.key("End")
    for _ in range(30):
        if ring(walk)["id"] == long_id:
            break
        press(walk.cdp, "k")
    row = ring(walk)
    check(row["id"] == long_id and row["collapsed"] == "true", f"the long message is not selected and folded: {row}")
    opened = ringed(walk, "Enter", "Enter")
    check(opened["collapsed"] == "false", f"Enter did not open the long message: {opened}")
    walk.shot("keymap-enter")
    closed = ringed(walk, "Enter", "Enter again")
    check(closed["collapsed"] == "true", f"Enter again did not close the long message: {closed}")

    # → into the thread of its root, ← back to it; → again, and Esc back.
    root_id = ids[MESSAGES // 2]
    for _ in range(40):
        if ring(walk)["id"] == root_id:
            break
        press(walk.cdp, "k")
    check(ring(walk)["id"] == root_id, f"the thread's root was not reached: {ring(walk)}")
    for back in ("ArrowLeft", "Escape"):
        press(walk.cdp, "ArrowRight")
        walk.page.wait_for_function("() => !document.getElementById('thread-heading').hidden", timeout=5000)
        walk.settled()
        inside = walk.page.evaluate("() => [...document.querySelectorAll('#discord-log > li[data-id]')].filter((li) => !li.hidden).length")
        check(inside == THREAD_REPLIES + 1, f"-> did not open the thread: {inside} messages shown")
        walk.shot(f"keymap-thread-{back.lower()}")
        threaded = ringed(walk, "ArrowDown", "ArrowDown in the thread")
        check(threaded["threaded"] is True, "ArrowDown in the thread left it")
        press(walk.cdp, back)
        walk.page.wait_for_function("() => document.getElementById('thread-heading').hidden", timeout=5000)
        row = ring(walk)
        check(row["id"] == root_id and row["visible"] is True,
              f"back from the thread with {back}, the ring is on {row['id']}, not the message it was opened from")
    walk.notes.append(f"the keymap: Home, j/k and the arrows moved a visible focus ring the list followed, e marked "
                      f"{done} Done on the server and stayed on it, PgDn brought the ring to the page, "
                      "Enter opened and closed the long message, -> entered its thread and <- and Esc came back to it")


def after_done_choices(walk: Walk, api: FakeApi) -> None:
    """`#1321 after-done-setting`: each After Done choice in Settings, and the help text, at 1280x800.

    Two messages are marked Done on the server first, so the list has read rows below the ones
    the keys walk; the page is reloaded onto it. Stay (the default, nothing kept) leaves the
    selection on the message e marks; Next message selects the read row below; Next unread
    skips it. The dropdown is changed in Settings each time, and the list of keys is read on
    Help under Stay and under Next unread. No wall-clock waits: each step waits on the ring or
    the server's Done list."""
    ids = [str(m["id"]) for m in api.messages]
    read_below = {ids[2], ids[4]}
    with api.lock:
        dismissed_before = set(api.dismissed)
    api.dismiss({"messages": sorted(read_below)})
    walk.page.reload(wait_until="load")
    walk.page.wait_for_selector('#discord-log > li[data-id]', state="visible", timeout=10_000)
    walk.page.evaluate(RECORD_KEYS_JS)

    def choose(choice: str) -> None:
        walk.key_until(",", "() => !document.getElementById('screen-settings').hidden",
                       "',' did not open Settings", "screen-settings")
        walk.page.evaluate("""() => {
          for (const id of ['fold-settings-messages']) {
            const body = document.getElementById(id + '-body');
            if (body && body.hidden) document.getElementById(id).click();
          }
        }""")
        walk.page.select_option("#after-done", choice)
        walk.settled()
        shown = walk.page.evaluate("() => document.getElementById('after-done').value")
        check(shown == choice, f"After Done shows {shown!r}, not {choice!r}")
        walk.key("Escape")
        walk.settled()

    def marked(before: int, want: str) -> None:
        for _ in range(100):
            if len(api.dismissals()) > before:
                break
            walk.page.wait_for_timeout(20)
        check(api.dismissals()[before:] == [[want]], f"e did not mark {want} Done on the server: {api.dismissals()[before:]}")

    # Stay, the default: nothing kept in Settings, and e leaves the selection where it was.
    kept = walk.page.evaluate("() => localStorage.getItem('vibe-talk.voice.after-done')")
    check(kept is None, f"After Done is kept before it is ever chosen: {kept!r}")
    first = ringed(walk, "Home", "after-done: Home")
    check(first["id"] == ids[0], f"after-done: Home selected {first['id']}, not {ids[0]}")
    before = len(api.dismissals())
    after = ringed(walk, "e", "after-done: e under Stay")
    marked(before, ids[0])
    check(after["id"] == ids[0], f"under Stay e moved the selection to {after['id']}, not staying on {ids[0]}")
    # Next message: from the next message, e selects the read row below it.
    choose("next")
    row = ringed(walk, "j", "after-done: j to the second message")
    check(row["id"] == ids[1], f"after-done: j selected {row['id']}, not {ids[1]}")
    before = len(api.dismissals())
    after = ringed(walk, "e", "after-done: e under Next message")
    marked(before, ids[1])
    check(after["id"] == ids[2], f"under Next message e went to {after['id']}, not the next (read) message {ids[2]}")
    # Next unread: from the fourth message, e skips the read fifth and selects the sixth.
    choose("unread")
    row = ringed(walk, "j", "after-done: j to the fourth message")
    check(row["id"] == ids[3], f"after-done: j selected {row['id']}, not {ids[3]}")
    before = len(api.dismissals())
    after = ringed(walk, "e", "after-done: e under Next unread")
    marked(before, ids[3])
    check(after["id"] == ids[5], f"under Next unread e went to {after['id']}, not the next unread {ids[5]}")
    # The help text follows the choice: Next unread promises the jump, Stay does not.
    walk.key_until("Shift+?", "() => !document.getElementById('screen-help').hidden",
                   "'?' did not open Help", "screen-help")
    words = str(walk.page.evaluate("() => document.getElementById('keyboard-keys').textContent"))
    check("Marked Done, on to the next unread below." in words,
          "under Next unread the list of keys does not say e goes to the next unread")
    walk.key("Escape")
    choose("stay")
    walk.key_until("Shift+?", "() => !document.getElementById('screen-help').hidden",
                   "'?' did not open Help after Stay", "screen-help")
    words = str(walk.page.evaluate("() => document.getElementById('keyboard-keys').textContent"))
    check("Marked Done, the selection stays on it." in words and "next unread below" not in words.split("Marked Done")[1].split("Ctrl")[0],
          "under Stay the list of keys still promises the next unread")
    walk.key("Escape")
    walk.settled()
    walk.notes.append("After Done: Stay (the default) kept the selection on the marked message, Next message "
                      "selected the read row below, Next unread skipped it, and the list of keys followed the choice")
    with api.lock:
        api.dismissed.clear()
        api.dismissed.update(dismissed_before)


# `cmd-e-done`. The message box, the row the keys act on and whether any of it shows in the list, the row
# drawn lit, and the status line.
CMD_E_JS = """(id) => {
  const box = document.getElementById('channel-compose-text');
  const area = document.getElementById('scroll-area').getBoundingClientRect();
  const row = document.querySelector(`#discord-log > li[data-id='${id}']`);
  const at = row ? row.getBoundingClientRect() : null;
  const lit = document.querySelector('#discord-log > li[data-selected="true"]');
  return {focus: document.activeElement ? document.activeElement.id : null, value: box.value,
          archived: row ? row.dataset.archived || null : null, lit: lit ? lit.dataset.id : null,
          shown: Boolean(at) && at.bottom > area.top && at.top < area.bottom,
          status: document.getElementById('status').textContent};
}"""


def cmd_e_keys(walk: Walk, api: FakeApi, mod: str, words: str) -> None:
    """`cmd-e-done`: Ctrl+E (Cmd+E) in the message box marks the selected message Done; the box keeps the draft.

    The channel's box sits at the foot of its list, inside the list's scroller, so the browser scrolls the
    list to its foot when the box takes the focus. The message marked is one near the foot, which is still
    on screen then. One selected further up has gone out of sight by then, and the chord does to it what e
    does to a message out of sight: it selects the first message showing and marks nothing.

    On a Mac, as `navigator.platform` emulates one, Ctrl+E in the box is the box's (the end of the line)
    and marks nothing. The browser's own Ctrl+E (Cmd+E) is refused whenever the page acts.
    """
    # A message not Done yet, from the one above the newest up, so that the newest is an unread below it to
    # move on to: this check's server takes a Done, and nothing else.
    walk.page.focus("#scroll-area")
    newest = ringed(walk, "End", f"{words}: End")
    check(newest["archived"] != "true", f"{words}: the newest message is Done already: {newest}")
    row = ringed(walk, "k", f"{words}: k")
    for _ in range(20):
        if row["archived"] != "true":
            break
        row = ringed(walk, "k", f"{words}: k")
    target = str(row["id"])
    check(row["archived"] != "true", f"{words}: no message near the newest is left to mark Done")
    to_box = walk.key_until("m", "() => document.activeElement && document.activeElement.id === 'channel-compose-text'",
                            f"{words}: m did not go to the message box")
    check(to_box["focus"] == "channel-compose-text", f"{words}: m left the focus on {to_box['focus']!r}")
    for letter in "draft":
        press(walk.cdp, letter)
    walk.settled()
    typed = walk.page.evaluate(CMD_E_JS, target)
    check(typed["shown"] is True, f"{words}: the message near the newest went out of sight as the box took the focus")
    if mod == "Meta":
        before = len(api.dismissals())
        press(walk.cdp, "Control+e")
        walk.settled()
        field = walk.page.evaluate(CMD_E_JS, target)
        check(walk.last_key()["prevented"] is False, f"{words}: Ctrl+E in the box on a Mac was taken from the field")
        check(field["archived"] != "true" and len(api.dismissals()) == before,
              f"{words}: Ctrl+E in the box on a Mac marked the message Done: {field}")
    before = len(api.dismissals())
    press(walk.cdp, f"{mod}+e")
    walk.settled()
    for _ in range(100):
        if len(api.dismissals()) > before:
            break
        walk.page.wait_for_timeout(20)
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{target}']\")?.dataset.archived === 'true'",
                  f"the message {words}+E marked does not show as Done")
    after = walk.page.evaluate(CMD_E_JS, target)
    check(api.dismissals()[before:] == [[target]],
          f"{words}+E in the box did not mark {target} Done on the server: {api.dismissals()[before:]} {after}")
    check(walk.last_key()["prevented"] is True, f"{words}+E in the box was left to the browser")
    check(after["archived"] == "true", f"the message {words}+E marked does not show as Done: {after}")
    check(after["focus"] == "channel-compose-text", f"{words}+E took the focus out of the box, to {after['focus']!r}")
    check(after["value"] == "draft", f"{words}+E touched the draft: {after['value']!r}")
    check(after["lit"] == target, f"{words}+E moved the selection to {after['lit']!r}, not staying on {target}")
    walk.shot(f"cmd-e-{mod.lower()}")

    # Out of sight: Esc leaves the box for the list with the draft kept, Home selects the top message, and
    # m goes back to the box (`#538 c-key-copy`: c before), the list going to its foot with it.
    walk.key("Escape")
    top = str(ringed(walk, "Home", f"{words}: Home")["id"])
    walk.key("m")
    gone = walk.page.evaluate(CMD_E_JS, top)
    check(gone["focus"] == "channel-compose-text" and gone["shown"] is False,
          f"{words}: the top message did not go out of sight as the box took the focus: {gone}")
    before = len(api.dismissals())
    press(walk.cdp, f"{mod}+e")
    walk.settled()
    walk.page.wait_for_timeout(200)
    unseen = walk.page.evaluate(CMD_E_JS, top)
    check(len(api.dismissals()) == before, f"{words}+E marked a message out of sight: {api.dismissals()[before:]}")
    check(walk.last_key()["prevented"] is True, f"{words}+E on a message out of sight was left to the browser")
    check(unseen["focus"] == "channel-compose-text" and unseen["value"] == "draft",
          f"{words}+E on a message out of sight took the box's focus or draft: {unseen}")
    check(unseen["lit"] not in (None, top) and unseen["status"] == "Selected the first message showing.",
          f"{words}+E on a message out of sight did not select the first message showing: {unseen}")
    walk.page.evaluate("() => { const box = document.getElementById('channel-compose-text'); box.value = ''; "
                       "box.dispatchEvent(new Event('input')); }")
    walk.key("Escape")
    walk.notes.append(f"{words}+E in the message box marked {target} Done and kept the selection on "
                      f"{after['lit']}, the box keeping the focus and the draft; on a message out of sight it "
                      "selected the first showing and marked nothing" +
                      (", and Ctrl+E there was the box's" if mod == "Meta" else ""))


# `#295 shift-e-read-collapse`. Every message row's Done and fold, the list's scroll, the row's place on
# screen and the status line: what Shift+E may change, and what it must leave alone.
SHIFT_E_JS = """(id) => {
  const area = document.getElementById('scroll-area');
  const row = document.querySelector(`#discord-log > li[data-id='${id}']`);
  const states = {};
  for (const li of document.querySelectorAll('#discord-log > li[data-id]')) {
    if (li.dataset.id !== id) states[li.dataset.id] = `${li.dataset.archived || ''}/${li.dataset.collapsed || ''}`;
  }
  const box = row.getBoundingClientRect();
  return {top: area.scrollTop, max: area.scrollHeight - area.clientHeight, rowTop: box.top - area.getBoundingClientRect().top,
          height: box.height, archived: row.dataset.archived || null, collapsed: row.dataset.collapsed || null,
          states, status: document.getElementById('status').textContent,
          above: row.previousElementSibling ? row.previousElementSibling.getBoundingClientRect().top : null};
}"""


def server_answered(walk: "Walk", api: "FakeApi", asked: int, said_at_once: str) -> None:
    """`#2432 vibe-talk-keyboard-shift-e-status-race`. Shift+E's server half has happened: the fake API
    has been asked to mark the message read (one more upstream read than `asked`), and the status line
    no longer shows only the words Shift+E says at once (`said_at_once`, the optimistic line of `#892`).
    Conditions with the hang backstop, never a clock."""
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while time.monotonic() < deadline and len(api.upstream_reads()) <= asked:
        walk.page.wait_for_timeout(20)
    check(len(api.upstream_reads()) > asked, "Shift+E never asked the server to mark the message read")
    walk.page.wait_for_function(
        "(once) => (document.getElementById('status').textContent || '') !== once",
        arg=said_at_once, timeout=browser_waits.HANG_BACKSTOP_MS)


def shift_e_state(walk: Walk, target: str) -> Json:
    value = walk.page.evaluate(SHIFT_E_JS, target)
    assert isinstance(value, dict)
    return value


def shift_e(walk: Walk, api: FakeApi, target: str) -> None:
    """Shift+E on an opened long message: Done on the server for it alone, folded, the ring on it, nothing moved."""
    press(walk.cdp, "Home")
    for _ in range(SHIFT_E_AT + 5):
        if ring(walk)["id"] == target:
            break
        press(walk.cdp, "j")
    check(ring(walk)["id"] == target, f"Shift+E's message was not reached: {ring(walk)}")
    opened = ringed(walk, "Enter", "Enter before Shift+E")
    check(opened["collapsed"] == "false", f"Enter did not open the message for Shift+E: {opened}")
    walk.settled()
    before = shift_e_state(walk, target)
    check(number(before, "max") - number(before, "top") > 100,
          f"the list is at its foot, where a fold must move it; this proves nothing: {before}")
    check(number(before, "rowTop") >= 0, f"the message's head is not on screen: {before}")
    marked = len(api.dismissals())
    asked = len(api.upstream_reads())
    press(walk.cdp, "Shift+e")
    for _ in range(100):
        if len(api.dismissals()) > marked:
            break
        walk.page.wait_for_timeout(20)
    # Said once the chat service has answered: "Marked read here and in ...", over the words said at once
    # (`#892 voice-page-optimistic-done`). `#2432`: waited on the server's half having happened, never on
    # words the optimistic line already shows; a page that says something else fails on the checks below.
    server_answered(walk, api, asked, "Marked read here, and collapsed.")
    walk.settled()
    after = shift_e_state(walk, target)
    walk.shot("keymap-shift-e")
    check(walk.last_key().get("prevented") is True, f"the page did not take Shift+E: {walk.last_key()}")
    check(api.dismissals()[marked:] == [[target]],
          f"Shift+E did not mark exactly {target} Done on the server: {api.dismissals()[marked:]}")
    # Read in the chat service too, as a sent reply's mark: once, `after_reply`, after the Done.
    check(api.upstream_reads()[asked:] == [{"message_id": target, "after_reply": True}],
          f"Shift+E did not ask the chat service to mark {target} read once: {api.upstream_reads()[asked:]}")
    check(after["status"] == "Marked read here and in Google Chat, and collapsed.",
          f"the status line does not say the message was marked read here and in the chat service: {after['status']!r}")
    check(after["archived"] == "true" and after["collapsed"] == "true",
          f"Shift+E did not leave the message Done and folded: {after}")
    check(number(after, "height") < number(before, "height") - 20, f"the folded message is no shorter: {before} -> {after}")
    was, now = before["states"], after["states"]
    assert isinstance(was, dict) and isinstance(now, dict)
    changed = [f"{key} {was.get(key)} -> {value}" for key, value in now.items() if was.get(key) != value]
    check(not changed and was == now, f"Shift+E changed another message: {changed}")
    check(abs(number(after, "top") - number(before, "top")) <= 1, f"Shift+E scrolled the list: {before['top']} -> {after['top']}")
    check(abs(number(after, "rowTop") - number(before, "rowTop")) <= 1,
          f"the message moved under the reader: {before['rowTop']} -> {after['rowTop']}")
    check(before["above"] is None or abs(number(after, "above") - number(before, "above")) <= 1,
          f"the message above moved: {before['above']} -> {after['above']}")
    row = ring(walk)
    check(row["id"] == target and row["visible"] is True, f"after Shift+E the ring is not on {target}: {row}")
    check(api.service_marked() == [target], f"the chat service's marker was not moved through {target} once: {api.service_marked()}")

    # Pressed again on the message, Done and marked through already: no second Done, and the service's
    # half asked again as a reply's mark, which the server's floor answers without asking the service.
    asks = len(api.upstream_reads())
    press(walk.cdp, "Shift+e")
    # Said once the server has answered. `#2432`: "Already read" alone is what the optimistic line says at
    # once ("Already read here, and collapsed."), before the server is asked; so wait on the server's half
    # having happened, and a page that says something else fails on the checks below, which say what.
    server_answered(walk, api, asks, "Already read here, and collapsed.")
    walk.settled()
    again = shift_e_state(walk, target)
    check(api.dismissals()[marked:] == [[target]], f"Shift+E on a Done message wrote another Done: {api.dismissals()[marked:]}")
    check(api.upstream_reads()[asks:] == [{"message_id": target, "after_reply": True}],
          f"Shift+E on a Done message was not asked of the server's floor as a reply's mark: {api.upstream_reads()[asks:]}")
    check(api.service_marked() == [target], f"Shift+E on a message marked through asked the service again: {api.service_marked()}")
    check(again["status"] == "Already read here and in Google Chat, and collapsed.",
          f"the status line does not say the message was read already in both places: {again['status']!r}")
    check(again["archived"] == "true" and again["collapsed"] == "true", f"the second Shift+E changed the message: {again}")
    check(ring(walk)["id"] == target, f"the second Shift+E moved the ring off {target}: {ring(walk)}")
    walk.notes.append(f"Shift+E (#295 shift-e-read-collapse) marked {target} alone Done on the server, asked the chat "
                      "service once to mark it read (after_reply), and folded it "
                      f"({number(before, 'height'):.0f}px -> {number(after, 'height'):.0f}px), the ring still on it, the "
                      "list and the message not moved by a pixel, no other message changed; pressed again it wrote no "
                      "second Done, and the server's floor answered the service's half without asking the service")


# `#239 single-selection`. Every row the browser draws lit, across every list the keys move through,
# read off the computed style: the selected surface (`--row-hover`, resolved on a probe) or a ring.
# With them, the row under the pointer, the row holding the focus, and whether the root says the keys
# are in use. Before the fix the hovered row and the keys' row were both lit here.
LIT_JS = """() => {
  const probe = document.createElement('div');
  probe.style.background = 'var(--row-hover)';
  document.body.append(probe);
  const surface = getComputedStyle(probe).backgroundColor;
  probe.remove();
  const rows = [...document.querySelectorAll(
    '#discord-log > li[data-id], #pinned-log > li[data-id], #side-log > li[data-id], #side-cards > li[data-id]')]
    .filter((li) => !li.hidden && li.getClientRects().length > 0);
  const name = (li) => `${li.parentElement.id}:${li.dataset.id}`;
  const lit = rows.filter((li) => {
    const s = getComputedStyle(li);
    const card = li.querySelector(':scope > .side-card');
    const run = li.querySelector(':scope > .read-run');
    const ringed = (one) => { const t = getComputedStyle(one); return t.outlineStyle !== 'none' && parseFloat(t.outlineWidth) >= 1; };
    return s.backgroundColor === surface || ringed(li) || (run && ringed(run)) || (card && getComputedStyle(card).backgroundColor === surface);
  }).map(name);
  const hovered = rows.filter((li) => li.matches(':hover')).map(name);
  const held = document.activeElement;
  const focus = held ? (rows.find((li) => li === held || li.contains(held)) || null) : null;
  return {lit, hovered, focus: focus ? name(focus) : (held ? held.id || held.tagName.toLowerCase() : null),
          input: document.documentElement.getAttribute('data-input')};
}"""

# The viewport centre of the `at`th row shown whole in `list`'s scroller, counted from the top (from the
# foot when negative), clear of the floating line at the head and the chips at the foot.
ROW_SPOT_JS = """([list, at]) => {
  const area = document.getElementById(list).closest('#scroll-area, #side-scroll').getBoundingClientRect();
  const rows = [...document.getElementById(list).children].filter((li) => li.dataset.id && !li.hidden).filter((li) => {
    const box = li.getBoundingClientRect();
    // The right column has nothing floating over its head: its heading stands above its scroller.
    const head = list.startsWith('side-') ? 4 : 60;
    return box.top >= area.top + head && box.bottom <= area.bottom - 90 && box.height > 0;
  });
  const row = rows[at < 0 ? rows.length + at : at];
  if (!row) return null;
  const box = row.getBoundingClientRect();
  return {id: `${list}:${row.dataset.id}`, x: box.left + box.width * 0.35, y: box.top + Math.min(box.height / 2, 24)};
}"""


# The row at a viewport point, as `list:id`, or null: what has slid under a pointer standing there.
UNDER_JS = """([x, y]) => {
  const row = document.elementFromPoint(x, y)?.closest('#discord-log > li[data-id], #side-log > li[data-id], #side-cards > li[data-id]');
  return row ? `${row.parentElement.id}:${row.dataset.id}` : null;
}"""

# The first point at or below (`x`, `y`), a few pixels at a time, that is over a row and not over the gap
# between two: `[list:id, y]`, or null.
ROW_BELOW_JS = """([x, y]) => {
  for (let at = y; at < y + 60; at += 3) {
    const row = document.elementFromPoint(x, at)?.closest('#discord-log > li[data-id]');
    if (row) return [`${row.parentElement.id}:${row.dataset.id}`, at];
  }
  return null;
}"""


def lit_state(walk: Walk) -> Json:
    walk.settled()
    walk.page.wait_for_timeout(60)
    value = walk.page.evaluate(LIT_JS)
    assert isinstance(value, dict)
    return value


def names(state: Json, key: str) -> list[str]:
    """The rows `LIT_JS` listed under `key`, as `list:id`."""
    value = state[key]
    assert isinstance(value, list)
    return [str(one) for one in value]


def one_lit(walk: Walk, why: str, expect: str | None = None) -> str:
    """Exactly one row drawn lit, the focus on it, and (when given) the row `expect`; its `list:id`.

    With `expect`, first wait for that row to be the lit, focused one (`#1118`): the row lit before
    the step is also exactly one lit row, so reading after `settled()` alone can judge the step on
    the selection it was meant to move away from."""
    if expect is not None:
        deadline = time.monotonic() + 10  # judged below, where the message names what is lit instead
        while time.monotonic() < deadline:
            held = walk.page.evaluate(LIT_JS)
            if isinstance(held, dict) and held.get("lit") == [expect] and held.get("focus") == expect:
                break
            walk.page.wait_for_timeout(40)
    state = lit_state(walk)
    lit = names(state, "lit")
    check(len(lit) == 1, f"{why}: {len(lit)} rows are drawn lit, not one: {state}")
    only = lit[0]
    check(expect is None or only == expect, f"{why}: {only} is lit, not {expect}: {state}")
    check(state["focus"] == only, f"{why}: the focus is on {state['focus']!r}, not on the lit message {only}: {state}")
    return only


def mouse_move(walk: Walk, x: float, y: float) -> None:
    """The mouse moved, as a hand moves it: through two points on the way, then to (`x`, `y`). Through CDP."""
    for dx in (-8.0, -4.0, 0.0):
        walk.cdp.send("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": x + dx, "y": y, "button": "none", "buttons": 0})
    walk.page.wait_for_timeout(80)


def mouse_click(walk: Walk, x: float, y: float) -> None:
    """A press and release of the left button at (`x`, `y`), where the pointer already is: no move before it."""
    walk.cdp.send("Input.dispatchMouseEvent", {"type": "mousePressed", "x": x, "y": y, "button": "left", "buttons": 1, "clickCount": 1})
    walk.cdp.send("Input.dispatchMouseEvent", {"type": "mouseReleased", "x": x, "y": y, "button": "left", "buttons": 0, "clickCount": 1})
    walk.page.wait_for_timeout(80)


def spot(walk: Walk, list_id: str, at: int) -> dict[str, object]:
    walk.settled()
    found = walk.page.evaluate(ROW_SPOT_JS, [list_id, at])
    check(isinstance(found, dict), f"no row {at} is shown whole in #{list_id}")
    assert isinstance(found, dict)
    return found


def xy(found: dict[str, object]) -> tuple[float, float]:
    return number(found, "x"), number(found, "y")


def single_selection(walk: Walk, api: FakeApi) -> None:
    """`#239 single-selection`: the mouse and the keys move ONE selection, and one row is drawn lit after each step."""
    ids = [str(m["id"]) for m in api.messages]
    walk.key("End")
    newest = one_lit(walk, "End", f"discord-log:{ids[-1]}")

    # A real mouse move over a message: it takes the selection from the keys, the focus with it.
    first = spot(walk, "discord-log", 1)
    mouse_move(walk, *xy(first))
    one_lit(walk, "a mouse moved over a message", str(first["id"]))
    check(lit_state(walk)["input"] is None, "a real mouse move left the keys' look on the root")
    check(str(first["id"]) != newest, "the mouse landed on the message the keys had selected; this proves nothing")

    # THE DEFECT: j lit the next message and left the one under the mouse lit too.
    press(walk.cdp, "j")
    below = one_lit(walk, "j after the mouse")
    check(below != str(first["id"]), f"j did not move the selection on from {first['id']}")
    state = lit_state(walk)
    check(str(first["id"]) in names(state, "hovered") and str(first["id"]) not in names(state, "lit"),
          f"the message under the still mouse is lit beside the keys' one: {state}")
    check(state["input"] == "keys", f"the root does not say the keys are in use: {state}")
    walk.shot("single-mouse-then-j")

    # A click where the pointer already stands, with no move before it (End has slid another row under
    # it, a touchpad's tap), then ↑: one lit, each time.
    press(walk.cdp, "End")
    one_lit(walk, "End with the mouse standing still", newest)
    under = names(lit_state(walk), "hovered")
    check(len(under) == 1, f"the pointer is over no single row: {under}")
    mouse_click(walk, number(first, "x"), number(first, "y"))
    clicked = one_lit(walk, "a click with no move before it", str(under[0]))
    press(walk.cdp, "ArrowUp")
    above = one_lit(walk, "ArrowUp after the click")
    check(above != clicked, f"ArrowUp did not move the selection on from the message clicked, {clicked}")

    # A list scrolled under a still mouse takes nothing: the keys keep it as rows slide under the pointer.
    walk.key("Home")
    top = spot(walk, "discord-log", 2)
    mouse_move(walk, *xy(top))
    one_lit(walk, "the mouse over the first message", str(top["id"]))
    start = walk.settled()
    for step in range(14):
        press(walk.cdp, "j")
        keyed = one_lit(walk, f"j number {step + 1} with the mouse standing still")
        slid = walk.page.evaluate(UNDER_JS, [number(top, "x"), number(top, "y")])
        check(step == 0 or keyed != slid, f"j number {step + 1}: the row slid under the still mouse took the selection")
    scrolled = walk.settled()
    check(number(scrolled, "top") > number(start, "top") + 50, f"the list did not scroll under the pointer: {start['top']} -> {scrolled['top']}")
    slid = walk.page.evaluate(UNDER_JS, [number(top, "x"), number(top, "y")])
    state = lit_state(walk)
    check(slid != str(top["id"]) and slid not in names(state, "lit"),
          f"after the list scrolled under the still mouse, the row under it ({slid}) is lit or is the first one: {state}")
    walk.shot("single-scrolled-under-still-mouse")
    # ...and a few pixels of movement, onto a row rather than a gap, are the reader reaching for the mouse.
    reach = walk.page.evaluate(ROW_BELOW_JS, [number(top, "x"), number(top, "y")])
    check(isinstance(reach, list), f"no row near the pointer at {top}")
    assert isinstance(reach, list)
    mouse_move(walk, number(top, "x") + 10, float(reach[1]))
    one_lit(walk, "the mouse moved again", str(reach[0]))

    # Enter acts on the ONE selection: the long message the mouse moved to, not the one the keys left.
    long_id = ids[MESSAGES - 8]
    walk.key("End")
    for _ in range(30):
        if lit_state(walk)["lit"] == [f"discord-log:{long_id}"]:
            break
        press(walk.cdp, "k")
    check(lit_state(walk)["lit"] == [f"discord-log:{long_id}"], f"the long message was not reached: {lit_state(walk)}")
    box = walk.page.evaluate("(id) => { const r = document.querySelector(`#discord-log > li[data-id='${id}']`)"
                             ".getBoundingClientRect(); return {x: r.left + r.width * 0.35, y: r.top + 20}; }", long_id)
    press(walk.cdp, "j")
    keys_row = one_lit(walk, "j off the long message")
    mouse_move(walk, float(box["x"]), float(box["y"]))
    one_lit(walk, "the mouse back on the long message", f"discord-log:{long_id}")
    folded = "(id) => document.querySelector(`#discord-log > li[data-id='${id}']`).dataset.collapsed"
    press(walk.cdp, "Enter")
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{long_id}']\")?.dataset.collapsed === 'false'",
                  "Enter did not open the message the mouse selected")
    check(walk.page.evaluate(folded, long_id) == "false", "Enter did not open the message the mouse selected")
    one_lit(walk, "Enter on the mouse's message", f"discord-log:{long_id}")
    walk.shot("single-enter-on-mouse-selection")
    press(walk.cdp, "Enter")
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{long_id}']\")?.dataset.collapsed === 'true'",
                  "Enter again did not close it")
    check(walk.page.evaluate(folded, long_id) == "true", "Enter again did not close it")
    check(keys_row != f"discord-log:{long_id}", "the keys and the mouse were on the same message; Enter proved nothing")

    # A control a click focused gives the focus up to the message the mouse moves to. Found in review:
    # Show read (or Summarise), clicked, kept the focus with no ring (a click's focus is not
    # `:focus-visible`), the mouse lit a message ring and all, and Enter pressed the button again, the
    # lit message untouched. Three clicks, Fold read, Hide read and Show read again, so the list is
    # as it was and only the focus is left behind on the button.
    press(walk.cdp, "j")
    keys_row = one_lit(walk, "j off the long message, before the clicks on Show read")
    mode = "() => document.getElementById('todo-filter').getAttribute('aria-pressed')"
    mode_was = walk.page.evaluate(mode)
    # `#1355 phone-bar-discuss-slot`: Show read lives in the hamburger menu; two menu
    # choices cycle the binary toggle back to where it was, and the focus returns to the hamburger.
    for _ in range(2):
        # The toggle may live in the menu or promoted to the toolbar (#1470): press it
        # wherever it is drawn — a real press where it has a box, its own click where not.
        walk.page.click("#action-menu-open")
        walk.settled()
        centre = walk.page.evaluate("() => { const r = document.getElementById('todo-filter').getBoundingClientRect();"
                                    " return {x: r.left + r.width / 2, y: r.top + r.height / 2, w: r.width}; }")
        if float(centre["w"]) > 0:
            mouse_move(walk, float(centre["x"]), float(centre["y"]))
            mouse_click(walk, float(centre["x"]), float(centre["y"]))
        else:
            walk.page.evaluate("() => document.getElementById('todo-filter').click()")
        walk.settled()
    check(walk.page.evaluate(mode) == mode_was, f"two clicks on Show read left it {walk.page.evaluate(mode)!r}, not {mode_was!r}")
    held = walk.page.evaluate("() => document.activeElement && (document.activeElement.id || document.activeElement.tagName)")
    check(held in ("action-menu-open", "todo-filter", "LI"), f"the clicks left the focus on {held!r}, not on the toggle, the hamburger or the list; this step proves nothing")
    walk.page.focus("#scroll-area")
    # The redraws may have moved the list: the long message back into view, by script, which moves no focus.
    box = walk.page.evaluate("(id) => { const li = document.querySelector(`#discord-log > li[data-id='${id}']`);"
                             " li.scrollIntoView({block: 'center'}); const r = li.getBoundingClientRect();"
                             " return {x: r.left + r.width * 0.35, y: r.top + 20}; }", long_id)
    walk.settled()
    check(lit_state(walk)["lit"] != [f"discord-log:{long_id}"], "the long message was lit before the mouse reached it; this proves nothing")
    mouse_move(walk, float(box["x"]), float(box["y"]))
    one_lit(walk, "the mouse onto the long message after a click on Show read", f"discord-log:{long_id}")
    press(walk.cdp, "Enter")
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{long_id}']\")?.dataset.collapsed === 'false'",
                  "Enter after a click on Show read did not open the message the mouse lit")
    check(walk.page.evaluate(folded, long_id) == "false",
          "Enter after a click on Show read did not open the message the mouse lit")
    check(walk.page.evaluate(mode) == mode_was, "Enter after a click on Show read pressed Show read again")
    one_lit(walk, "Enter on the mouse's message after a click on Show read", f"discord-log:{long_id}")
    walk.shot("single-enter-after-dock-click")
    press(walk.cdp, "Enter")
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{long_id}']\")?.dataset.collapsed === 'true'",
                  "Enter again did not close it")
    check(walk.page.evaluate(folded, long_id) == "true", "Enter again did not close it")
    check(keys_row != f"discord-log:{long_id}", "the keys were on the long message before the clicks; this proves nothing")
    # Off the list, for the steps that follow: the dock is not a row.
    walk.cdp.send("Input.dispatchMouseEvent", {"type": "mouseMoved", "x": 2, "y": 790, "button": "none", "buttons": 0})
    walk.notes.append("one selection (#239 single-selection): a real mouse move took it from the keys, j and ArrowUp took it back with "
                      "the hovered row unlit, a click with no move selected, 14 j's scrolled the list under a still "
                      "mouse without it taking anything, and Enter opened the message the mouse had moved to, also "
                      "after a click on Show read had focused it; one row drawn lit, holding the focus, after every step")


def two_columns_single(walk: Walk) -> None:
    """`#239 single-selection` x `#229 desktop-two-column`: one lit message across both columns, the mouse choosing the column."""
    walk.page.click("#column-toggle")
    walk.page.wait_for_function("() => document.getElementById('side-column').getClientRects().length > 0", timeout=5000)
    walk.page.wait_for_selector("#side-cards > li[data-id]", state="visible", timeout=10_000)
    left = spot(walk, "discord-log", 1)
    mouse_move(walk, *xy(left))
    one_lit(walk, "two columns, the mouse over the left one", str(left["id"]))
    card = spot(walk, "side-cards", 0)
    mouse_move(walk, *xy(card))
    one_lit(walk, "the mouse into the right column, over a card", str(card["id"]))
    walk.shot("single-two-columns-card")
    press(walk.cdp, "[")
    one_lit(walk, "[ back to the left column", str(left["id"]))
    press(walk.cdp, "]")
    one_lit(walk, "] to the right column", str(card["id"]))
    mouse_move(walk, *xy(left))
    one_lit(walk, "the mouse back over the left column", str(left["id"]))
    walk.page.click("#column-toggle")
    walk.page.wait_for_function("() => document.getElementById('side-column').getClientRects().length === 0", timeout=5000)
    walk.notes.append("two columns: the mouse into either column took the one selection there, [ and ] handed it "
                      "across, and one row was drawn lit throughout")


PICKER_JS = "() => document.getElementById('discord-channel').value"

# `#281 view-keys`. What the view keys change, and what they must not type into.
VIEW_JS = """() => ({
  picker: document.getElementById('thread-select').value,
  layout: document.getElementById('screen-main').getAttribute('data-columns'),
  side: document.getElementById('side-column').getClientRects().length > 0,
  composer: document.getElementById('channel-compose-text').value,
  search: document.getElementById('search-field').value,
  focus: document.activeElement ? (document.activeElement.id || document.activeElement.tagName.toLowerCase()
    + (document.activeElement.dataset && document.activeElement.dataset.id ? '#' + document.activeElement.dataset.id : '')) : null,
  card: Boolean(document.activeElement && document.activeElement.matches('#side-cards > li[data-id]')),
  left: Boolean(document.activeElement && document.getElementById('scroll-area').contains(document.activeElement)),
  heading: !document.getElementById('thread-heading').hidden,
  keys: document.getElementById('keyboard-keys').textContent,
})"""

# Each view, as the picker names it and the layout the stylesheet is asked for.
VIEWS = {"1": ("main", None), "2": ("flat", None), "3": ("threads", "list"), "4": ("columns", "two")}


def view_keys(walk: Walk, mod: str, words: str) -> None:
    """`#281 view-keys`: `mod`+1 to `mod`+4 from the message box, the search and the thread list; nothing typed."""

    def view() -> Json:
        value = walk.page.evaluate(VIEW_JS)
        assert isinstance(value, dict)
        return value

    def choose(digit: str, where: str) -> Json:
        press(walk.cdp, f"{mod}+{digit}")
        picker, layout = VIEWS[digit]
        walk.page.wait_for_function(
            "([picker, layout]) => document.getElementById('thread-select').value === picker"
            " && document.getElementById('screen-main').getAttribute('data-columns') === layout",
            arg=[picker, layout], timeout=10_000)
        walk.settled()
        last = walk.last_key()
        check(last["prevented"] is True, f"{words}+{digit} {where} was left to the browser's tab switch: {last}")
        check(last["meta" if mod == "Meta" else "ctrl"] is True, f"{words}+{digit} {where} did not hold {mod}: {last}")
        now = view()
        check(now["side"] is (layout is not None), f"{words}+{digit} {where} drew the right column wrongly: {now}")
        return now

    def escape_to(picker: str, layout: str | None, where: str) -> None:
        """Esc on the thread list goes back to the view `picker`, in `layout`, the keys on the list on screen."""
        press(walk.cdp, "Escape")
        walk.page.wait_for_function(
            "([picker, layout]) => document.getElementById('thread-select').value === picker"
            " && document.getElementById('screen-main').getAttribute('data-columns') === layout",
            arg=[picker, layout], timeout=10_000)
        walk.settled()
        last = walk.last_key()
        check(last["key"] == "Escape" and last["prevented"] is True, f"Esc on the thread list {where} was not the page's: {last}")
        now = view()
        check(now["side"] is (layout is not None), f"Esc on the thread list {where} drew the right column wrongly: {now}")
        if layout is None:
            check(now["left"] is True, f"Esc on the thread list {where} left the focus on {now['focus']!r}")

    choose("1", "from the list")
    # The message box, a draft in it — this one alone: the device keeps drafts, and another tab's is cleared.
    clear = ("() => { const box = document.getElementById('channel-compose-text'); box.value = ''; "
             "box.dispatchEvent(new Event('input')); }")
    walk.page.evaluate(clear)
    walk.page.click("#channel-compose-text")
    for letter in "draft":
        press(walk.cdp, letter)
    for digit in ("2", "1", "4", "1", "2"):
        now = choose(digit, "in the message box")
        check(now["focus"] == "channel-compose-text", f"{words}+{digit} took the focus out of the box: {now['focus']!r}")
        check(now["composer"] == "draft", f"{words}+{digit} typed into the message box: {now['composer']!r}")
    now = choose("3", "in the message box")
    check(now["composer"] == "draft", f"{words}+3 typed into the message box: {now['composer']!r}")
    # The box is behind the list now: the focus goes to the list, its scroller or the card selected in it.
    check(now["focus"] == "side-scroll" or now["card"] is True,
          f"the thread list covered the box and left the focus on {now['focus']!r}")
    walk.shot(f"view-keys-{words.lower()}-thread-list")
    # The search field, words typed in it: it floats over every view, the thread list's included.
    choose("1", "from the thread list")
    walk.key("/")
    for letter in "step":
        press(walk.cdp, letter)
    for digit in ("2", "3", "4", "1"):
        now = choose(digit, "in the search field")
        check(now["focus"] == "search-field", f"{words}+{digit} took the focus out of the search: {now['focus']!r}")
        check(now["search"] == "step", f"{words}+{digit} typed into the search: {now['search']!r}")
    walk.key("Escape")
    # Inside the thread list, on a card: each chord leaves it; Enter opens the card (whole, or unpacked where it
    # says a summary), the keys staying on it (`#440 thread-card-pack-toggle`; it highlighted the card before), -> goes into its thread (`#279
    # thread-card-focus`) and Esc comes back.
    for digit in ("1", "2", "4"):
        choose("3", "from one column or two")
        press(walk.cdp, "ArrowDown")
        walk.page.wait_for_function("() => document.activeElement && document.activeElement.matches('#side-cards > li[data-id]')",
                                    timeout=5000)
        choose(digit, "on a card in the thread list")
    choose("3", "from two columns")
    press(walk.cdp, "ArrowDown")
    walk.page.wait_for_function("() => document.activeElement && document.activeElement.matches('#side-cards > li[data-id]')",
                                timeout=5000)
    press(walk.cdp, "Enter")
    walk.page.wait_for_function("() => document.activeElement"
                                " && document.activeElement.matches('#side-cards > li[data-id][data-card-state]:not([data-card-state=\"collapsed\"])')",
                                timeout=5000)
    walk.settled()
    check(view()["layout"] == "list" and not view()["heading"], f"Enter on a card left the thread list: {view()}")
    press(walk.cdp, "ArrowRight")
    walk.page.wait_for_function("() => !document.getElementById('thread-heading').hidden"
                                " && !document.getElementById('screen-main').hasAttribute('data-columns')", timeout=10_000)
    check(str(view()["picker"]).startswith("thread:"), f"-> on a card did not open its thread: {view()}")
    press(walk.cdp, "Escape")
    walk.page.wait_for_function("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list'",
                                timeout=10_000)
    walk.shot(f"view-keys-{words.lower()}-back-to-list")
    # The card entered is still shown whole and nothing is highlighted (`#440 thread-card-pack-toggle`): the
    # thread list has no highlight for Esc to take off first.
    lit = "() => document.querySelectorAll('#side-cards > li[data-highlighted]').length"
    whole = "() => document.querySelectorAll('#side-cards > li[data-card-state]:not([data-card-state=\"collapsed\"])').length"
    check(walk.page.evaluate(lit) == 0, f"coming back to the thread list drew a card highlighted: {view()}")
    check(walk.page.evaluate(whole) == 1, f"coming back to the thread list packed the card shown whole: {view()}")
    # Then Esc on the list itself: back to what it was chosen from. That list came from two columns.
    escape_to("columns", "two", "chosen from two columns")
    # From All, on a card and on the list's own scroller: All again, in one column.
    choose("2", "from two columns")
    for where in ("a card", "the scroller"):
        choose("3", "from All")
        if where == "a card":
            press(walk.cdp, "ArrowDown")
            walk.page.wait_for_function("() => document.activeElement"
                                        " && document.activeElement.matches('#side-cards > li[data-id]')", timeout=5000)
        else:
            walk.page.evaluate("() => document.getElementById('side-scroll').focus()")
        escape_to("flat", None, f"chosen from All, on {where}")
    walk.shot(f"view-keys-{words.lower()}-escaped-list")
    choose("1", "back in one column")
    # `#2107 vibe-talk-shortcut-hover-hints`: from Documents the view chords choose again. A two-way
    # toggle landed on Voice there, chose nothing, and left Cmd+2 to the browser's tab switch.
    def to_documents(digit: str, where: str) -> None:
        press(walk.cdp, f"{mod}+{digit}")
        walk.page.wait_for_function(
            "() => document.getElementById('view-switch-label').textContent === 'Documents'", timeout=10_000)
        walk.settled()
        last = walk.last_key()
        check(last["prevented"] is True, f"{words}+{digit} {where} was left to the browser: {last}")

    to_documents("5", "from Main")
    choose("2", "from Documents")
    to_documents("9", "from All")
    choose("1", "from Documents")
    walk.shot(f"view-keys-{words.lower()}-from-documents")
    # The bare digits are retired: on the list they change nothing.
    for digit in ("1", "2", "3"):
        press(walk.cdp, digit)
    walk.settled()
    check(view()["picker"] == "main" and view()["layout"] is None, f"a bare digit changed the view: {view()}")
    check(f"{words}+1" in str(view()["keys"]), f"the list of keys does not name {words}+1")
    walk.page.evaluate(clear)
    walk.notes.append(f"{words}+1 to {words}+4 chose Main, All, the thread list and two columns from the message "
                      "box, the search field and a card in the thread list, the browser's default refused; Enter "
                      "on a card highlighted it, -> opened its thread and Esc came back to the list; Esc there took the "
                      "highlight off, and then went back to two columns, and to All from a card and from its scroller")


def hover_hints(walk: Walk, words: str) -> None:
    """`#2107 vibe-talk-shortcut-hover-hints`: a fine rest shows a button's shortcut from the registry."""

    def hint(selector: str, expected: str, where: str) -> None:
        walk.page.hover(selector)
        walk.page.wait_for_function(
            "(expected) => { const tip = document.querySelector('.key-tooltip');"
            " return tip && !tip.hidden && tip.textContent.includes(expected); }",
            arg=expected, timeout=5000)
        walk.settled()
        walk.shot(f"hover-hint-{where}-{words.lower()}")

    hint("#search-toggle", f"Slash or {words}+Slash", "search")
    hint("#open-settings", f"Comma or {words}+Comma", "settings")
    hint("#discuss-open", f"{words}+8", "discuss-open")
    hint("#thread-select", f"{words}+1, {words}+2, {words}+3, {words}+4", "view-picker")
    # The picker's All row says its own chord alone.
    walk.page.click("#thread-select")
    walk.page.wait_for_selector(".thread-picker-fixed[data-value='flat']", state="visible", timeout=5000)
    hint(".thread-picker-fixed[data-value='flat']", f"{words}+2", "picker-all")
    walk.page.click(".thread-picker-fixed[data-value='main']")
    walk.page.wait_for_function("() => document.getElementById('thread-select').value === 'main'", timeout=5000)
    # Keyboard focus raises the same hint; leaving takes it away.
    walk.page.focus("#search-toggle")
    walk.page.wait_for_function(
        "() => { const tip = document.querySelector('.key-tooltip'); return tip && !tip.hidden; }", timeout=5000)
    walk.page.evaluate("() => document.getElementById('search-toggle').blur()")
    walk.page.wait_for_function(
        "() => { const tip = document.querySelector('.key-tooltip'); return tip && tip.hidden; }", timeout=5000)
    # The same hints in the dark scheme, for the stills.
    walk.cdp.send("Emulation.setEmulatedMedia",
                  {"media": "", "features": [{"name": "prefers-color-scheme", "value": "dark"}]})
    walk.page.reload(wait_until="load")
    walk.page.wait_for_selector("#search-toggle", state="visible", timeout=10000)
    hint("#search-toggle", f"Slash or {words}+Slash", "search-dark")
    hint("#open-settings", f"Comma or {words}+Comma", "settings-dark")
    hint("#thread-select", f"{words}+1, {words}+2, {words}+3, {words}+4", "view-picker-dark")
    walk.page.click("#thread-select")
    walk.page.wait_for_selector(".thread-picker-fixed[data-value='flat']", state="visible", timeout=5000)
    hint(".thread-picker-fixed[data-value='flat']", f"{words}+2", "picker-all-dark")
    walk.page.click(".thread-picker-fixed[data-value='main']")
    walk.page.wait_for_function("() => document.getElementById('thread-select').value === 'main'", timeout=5000)
    hint("#discuss-open", f"{words}+8", "discuss-open-dark")
    walk.cdp.send("Emulation.setEmulatedMedia", {"media": "", "features": []})
    walk.page.reload(wait_until="load")
    walk.page.wait_for_selector("#search-toggle", state="visible", timeout=10000)
    # Discuss open: the panel up, and its dock toggle saying its chord over it.
    walk.page.click("#discuss-open")
    walk.page.wait_for_selector("#discuss-panel", state="visible", timeout=10000)
    walk.settled()
    hint("#discuss-dock-toggle", f"{words}+D", "discuss-dock")
    walk.page.click("#discuss-close")
    walk.page.wait_for_selector("#discuss-panel", state="hidden", timeout=10000)
    # Phone cells on a second page under phone metrics (412x915, mobile, touch, scale 2), shot
    # by clipped capture at those metrics, so the stills are the phone render at 824px wide:
    # at rest, the keyboard up, Discuss open, and Discuss open with the keyboard, in both
    # schemes. A coarse pointer raises no hint in any of them. (A nested sync Playwright
    # cannot start inside this walk's, and the persistent context has no Browser to fork.)
    def png_size(path: Path) -> tuple[int, int]:
        with path.open("rb") as handle:
            header = handle.read(24)
        return struct.unpack(">II", header[16:24])

    phone_page = walk.page.context.new_page()
    phone_cdp = walk.page.context.new_cdp_session(phone_page)
    phone = Walk(phone_page, phone_cdp, walk.shots)
    phone.step = walk.step
    phone_cdp.send("Emulation.setDeviceMetricsOverride",
                   {"width": 412, "height": 915, "deviceScaleFactor": 2, "mobile": True})
    phone_cdp.send("Emulation.setTouchEmulationEnabled", {"enabled": True})
    if words == "Cmd":
        agent = str(walk.page.evaluate("() => navigator.userAgent"))
        phone_cdp.send("Emulation.setUserAgentOverride", {"userAgent": agent, "platform": "MacIntel"})
    phone_page.goto(walk.page.url, wait_until="load")
    phone_page.wait_for_selector("#view-switch", state="visible", timeout=10000)
    if phone_page.evaluate("() => document.getElementById('view-switch').getAttribute('data-mode')") == "voice":
        browser_waits.cycle_view(phone_page)
    phone_page.wait_for_selector("#discord-log > li[data-id]", state="visible", timeout=10000)
    phone.settled()

    def no_hint(where: str, scheme: str) -> None:
        hidden = phone_page.evaluate(
            "() => { const tip = document.querySelector('.key-tooltip'); return tip ? tip.hidden : true; }")
        check(hidden is True, f"a coarse pointer raised the shortcut hint on a phone {where} ({scheme})")
        print(f"phone {scheme} {where}: no hint on a coarse pointer")

    def phone_shot(name: str, height: int) -> None:
        phone.step += 1
        if walk.shots is None:
            return
        path = walk.shots / f"{phone.step:02d}-{name}.png"
        shot = phone_cdp.send("Page.captureScreenshot", {
            "format": "png", "captureBeyondViewport": False,
            "clip": {"x": 0, "y": 0, "width": 412, "height": height, "scale": 1}})
        path.write_bytes(base64.b64decode(str(shot["data"])))
        size = png_size(path)
        print(f"phone still {path.name}: {size[0]}x{size[1]} px")
        check(size[0] == 824, f"phone still {path.name} is {size[0]}px wide, not 412 CSS px at scale 2")

    def tap(selector: str) -> None:
        centre = phone_page.evaluate(
            f"() => {{ const r = document.querySelector({selector!r}).getBoundingClientRect();"
            " return { x: r.left + r.width / 2, y: r.top + r.height / 2 }; }")
        phone_cdp.send("Input.dispatchTouchEvent",
                       {"type": "touchStart", "touchPoints": [{"x": centre["x"], "y": centre["y"], "id": 1}]})
        phone_cdp.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})

    def keyboard_open(name: str, field: str, scheme: str) -> None:
        # A click, not the raw touch: it waits for the field to be stable and hittable after a
        # reload's re-layout, which a coordinate tap taken early can miss. The coarse-pointer
        # gate is the metrics' matchMedia answer, not the press's kind.
        phone_page.locator(field).click()
        phone_page.wait_for_function(
            f"() => document.activeElement === document.querySelector({field!r})", timeout=5000)
        phone_cdp.send("Emulation.setDeviceMetricsOverride",
                       {"width": 412, "height": 579, "deviceScaleFactor": 2, "mobile": True})
        phone_page.wait_for_function(
            "() => (window.visualViewport ? window.visualViewport.height : window.innerHeight) === 579",
            timeout=5000)
        phone_page.evaluate("() => document.activeElement.scrollIntoView({block: 'nearest'})")
        phone.settled()
        no_hint("with the keyboard open", scheme)
        phone_shot(name, 579)
        phone_cdp.send("Emulation.setDeviceMetricsOverride",
                       {"width": 412, "height": 915, "deviceScaleFactor": 2, "mobile": True})
        phone_page.wait_for_function(
            "() => (window.visualViewport ? window.visualViewport.height : window.innerHeight) === 915",
            timeout=5000)

    for scheme in ("light", "dark"):
        phone_cdp.send("Emulation.setEmulatedMedia",
                       {"media": "", "features": [] if scheme == "light" else
                        [{"name": "prefers-color-scheme", "value": "dark"}]})
        phone_page.reload(wait_until="load")
        phone_page.wait_for_selector("#discord-log > li[data-id]", state="visible", timeout=10000)
        phone.settled()
        # The panel restores open across a reload: close it so each scheme starts at rest.
        if not phone_page.evaluate("() => document.getElementById('discuss-panel').hidden"):
            phone_page.locator("#discuss-close").click()
            phone_page.wait_for_selector("#discuss-panel", state="hidden", timeout=10000)
            phone.settled()
        no_hint("at rest", scheme)
        phone_shot(f"hover-hint-phone-rest-{words.lower()}-{scheme}", 915)
        keyboard_open(f"hover-hint-phone-keyboard-{words.lower()}-{scheme}", "#channel-compose-text", scheme)
        tap("#search-toggle")
        phone_page.wait_for_function("() => !document.getElementById('search-field').hidden", timeout=5000)
        phone.settled()
        no_hint("with the search open", scheme)
        phone_shot(f"hover-hint-phone-search-{words.lower()}-{scheme}", 915)
        tap("#search-toggle")
        phone_page.wait_for_function("() => document.getElementById('search-field').hidden", timeout=5000)
        phone.settled()
        tap("#discuss-open")
        phone_page.wait_for_selector("#discuss-panel", state="visible", timeout=10000)
        phone.settled()
        no_hint("with Discuss open", scheme)
        phone_shot(f"hover-hint-phone-discuss-{words.lower()}-{scheme}", 915)
        keyboard_open(f"hover-hint-phone-discuss-keyboard-{words.lower()}-{scheme}", "#discuss-followup", scheme)
    walk.step = phone.step
    phone_page.close()
    walk.notes.append(f"hovering the glass, the gear, the view picker and its All row showed their {words} "
                      "shortcuts from the registry, keyboard focus raised the same hint, the dark scheme "
                      "showed it too, and a phone raised none at rest, with the keyboard up, or with "
                      "Discuss open")


def picker_and_help_keys(walk: Walk) -> None:
    """Ctrl+K and a channel chosen gives the keys back to the list; Esc leaves the picker; Help's Back after "?"."""
    opened = walk.key_until("Control+k", "() => document.activeElement && document.activeElement.id === 'discord-channel'",
                            "Ctrl+K did not open the channel picker")
    check(opened["focus"] == "discord-channel", f"Ctrl+K left the focus on {opened['focus']!r}, not the channel picker")
    check(walk.last_key()["prevented"] is True, "Ctrl+K was left to the browser")
    left = walk.key("Escape")
    if left["focus"] == "discord-channel":
        # The first Esc closed the picker's own popup, which Ctrl+K opened: that one never reaches the
        # page. The next, on the closed picker, is the page's.
        left = walk.key("Escape")
    check(on_list(left), f"Esc on the channel picker left the focus on {left['focus']!r}, not the list")
    check(walk.page.evaluate(PICKER_JS) == CHANNEL["id"], "Esc on the channel picker changed the channel")

    walk.key("Control+k")
    walk.page.select_option("#discord-channel", str(SECOND["id"]))
    walk.page.wait_for_selector('#discord-log > li[data-id]', state="visible", timeout=10_000)
    chosen = walk.settled()
    check(walk.page.evaluate(PICKER_JS) == SECOND["id"], "the channel chosen from Ctrl+K is not the one shown")
    check(on_list(chosen), f"after a channel was chosen from Ctrl+K the focus is on {chosen['focus']!r}, not the list")
    first = ringed(walk, "Home", "Home after choosing a channel")
    row = ringed(walk, "j", "j after choosing a channel")
    check(row["id"] != first["id"], f"j after choosing a channel did not move the ring from {first['id']}")
    back = ringed(walk, "ArrowUp", "ArrowUp after choosing a channel")
    check(back["id"] == first["id"], f"ArrowUp after choosing a channel selected {back['id']}, not {first['id']}")
    check(walk.page.evaluate(PICKER_JS) == SECOND["id"], "ArrowUp after choosing a channel chose another channel")
    walk.shot("picker-chosen")

    # "?" opens Help over the messages, and "," leaves it; then Help from a group's "?" in Settings
    # goes back to Settings, as it always has.
    helped = walk.key("Shift+?", "screen-help")
    check(helped["screen"] == "help", f'"?" did not open Help: {helped}')
    left_help = walk.key(",")
    check(left_help["screen"] == "main", f'"," on Help did not leave it: {left_help}')
    walk.page.click("#open-settings")
    if walk.page.get_attribute("#fold-settings-screen", "aria-expanded") != "true":
        walk.page.click("#fold-settings-screen")
    walk.page.click("#help-link-keyboard")
    walk.page.click("#close-help")
    again = walk.settled()
    check(again["screen"] == "settings", f'after "?" and ",", Back on Help from Settings went to {again["screen"]!r}')
    walk.key("Escape")
    walk.notes.append("Ctrl+K opened the channel picker, Esc left it for the list, a channel chosen from it gave the "
                      'keys back to the list (j and ArrowUp moved the ring, not the channel), and Help left by "," '
                      "still went back to Settings from Settings")


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)

    api = FakeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, page_sources.served(args.web_root)))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_port}/"
    first_row = '#discord-log > li[data-id]'

    try:
        with sync_playwright() as playwright, tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-") as profile:
            context = playwright.chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": 1280, "height": 800},
            )
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            cdp = context.new_cdp_session(page)
            walk = Walk(page, cdp, args.screenshots)

            # Sign in and open the channel once, then a real reload: the page comes back on the
            # channel by itself, and nothing on it is touched before the first key.
            page.goto(url, wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#view-switch")
            # `#1781`: sign-in lands on the channel already; no switch press opens it.
            page.wait_for_selector(first_row, state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
            page.reload(wait_until="load")
            page.wait_for_selector(first_row, state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
            page.evaluate(RECORD_KEYS_JS)
            loaded = walk.settled()
            check(loaded["screen"] == "main" and loaded["view"] == "discord",
                  f"the reload did not come back on the channel: {loaded}")
            walk.shot("loaded")
            scroll_keys(walk, "on load")

            # A click on the view switch and back: the switch must not keep the focus, or Space
            # presses it again.
            browser_waits.cycle_view(page)
            browser_waits.cycle_view(page)
            page.wait_for_function("() => document.getElementById('view-switch').getAttribute('data-mode') === 'voice'")
            with page.expect_response(lambda response: "/timeline" in response.url) as read:
                browser_waits.cycle_view(page)
            # The body, not finished(): finished() leaves a watcher task that raises
            # "Target closed" when this page later closes, surfacing as an unretrieved
            # traceback in the scene log (#2872). Reading the body waits for the same
            # complete response and leaves nothing behind.
            read.value.body()
            page.wait_for_selector(first_row, state="visible", timeout=10_000)
            page.wait_for_function("() => document.getElementById('channel-loading').hidden")
            switched = walk.settled()
            check(on_list(switched), f"after a view switch the focus is on {switched['focus']!r}")
            scroll_keys(walk, "after a view switch")

            search_keys(walk)
            write_keys(walk)
            held_send_key(walk, api)
            call_view_write_keys(walk)
            settings_keys(walk)
            settings_tab_order(walk)
            composer_keys(walk)
            keymap_keys(walk, api)
            after_done_choices(walk, api)
            cmd_e_keys(walk, api, "Control", "Ctrl")
            single_selection(walk, api)
            picker_and_help_keys(walk)
            two_columns_single(walk)
            view_keys(walk, "Control", "Ctrl")
            hover_hints(walk, "Ctrl")

            # The same on a Mac, as `navigator.platform` reports it there: the page says Cmd, and Cmd
            # (Meta) is the chord. A second tab of the signed-in profile, its platform emulated.
            mac = context.new_page()
            browser_waits.hot_host_timeouts(mac)
            mac.on("pageerror", lambda error: errors.append(str(error)))
            mac_cdp = context.new_cdp_session(mac)
            agent = str(page.evaluate("() => navigator.userAgent"))
            mac_cdp.send("Emulation.setUserAgentOverride", {"userAgent": agent, "platform": "MacIntel"})
            mac.goto(url, wait_until="load")
            mac.wait_for_selector("#view-switch", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
            if mac.evaluate("() => document.getElementById('view-switch').getAttribute('data-mode')") == "voice":
                browser_waits.cycle_view(mac)
            mac.wait_for_selector(first_row, state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
            check(mac.evaluate("() => navigator.platform") == "MacIntel", "the Mac's platform was not emulated")
            mac.evaluate(RECORD_KEYS_JS)
            mac_walk = Walk(mac, mac_cdp, args.screenshots)
            mac_walk.step = walk.step
            cmd_e_keys(mac_walk, api, "Meta", "Cmd")
            view_keys(mac_walk, "Meta", "Cmd")
            hover_hints(mac_walk, "Cmd")
            walk.notes.extend(mac_walk.notes)

            check(not errors, f"the page threw: {errors}")
            browser_version = context.browser.version if context.browser else "Chromium"
            context.close()

        print(f"{browser_version} at 1280x800, keys through CDP Input.dispatchKeyEvent: " + "; ".join(walk.notes))
        return 0
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == "__main__":
    raise SystemExit(main())
