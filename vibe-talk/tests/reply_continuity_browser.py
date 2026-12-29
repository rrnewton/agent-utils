#!/usr/bin/env python3
"""Press Reply in real Chromium and measure what moved, at 1280x800 and 412x915.

`#247 reply-continuity`. The owner: "Reply jumps to a different view with different FONT SIZE. This is
jarring ... I'd rather the top of the message I press Reply on to stay still on the screen. Expand it
below and truncate below that (moving up the text entry box underneath)." Since `#410
inline-reply-editor` there is no reply screen at all: Reply opens the reply's box in the list, under
the message, the message staying the row it was. The fake-DOM suite (tests/js/voice_page.test.mjs)
holds the rules; it lays nothing out, so it cannot say where the box really ends up, or whether the
message moved. This does, in the engine.

It serves the checked-out page and a small fake API from one loopback origin: a channel of forty
messages, short and long, from the agent and from another person, one of them a reply and one taller
than a phone's screen. At a desk (mouse) and a phone (touch), in the dark scheme, at three of the text
sizes Settings offers, for a message whose top is in the middle of the list, just under where the
title bar will be, half under the list's top edge, low on the screen, and taller than the screen:

  scroll the row there and measure it -> press its Reply -> still the main screen, the channel's own
  box hidden, the reply's box open on its tint directly under the row, as wide as the list; the row
  not moved by a pixel, the row above it neither; low on the screen, and for a row taller than the
  screen, the box is docked at the foot of the list instead of moving it (`#2063
  vibe-talk-quote-reply-view-stability`) -> Cancel, and nothing moves but the box, which goes: the
  row where it is, the list where it was before Reply, the channel's box back.

Then, at 100%: Reply open while the phone is turned and turned back, or the desk window is made
shorter, taller, narrower and as it was, and after each the box is still directly under its row ->
Reply and Send, and the reply leaves with its reference, the message it answers is marked Done
(`#256 reply-marks-read`), the box goes and the channel's comes back, and the list has not moved, or,
sent from the foot of the list, is still at its foot.

Then `#267 quote-reply`: words of a message selected as a reader selects them -- dragged over with
the mouse at the desk, which neither folds the row nor takes the selection, and left as a long press
leaves them on the phone -- make its Reply "Quote reply", in the accent and within its row; r (desk)
and a tap (phone, once as Chromium taps and once as a phone that clears the selection when the finger
lands) open the reply with the words quoted line by line, the box focused with the caret under the
quote; a quote cancelled untouched leaves no draft, and Send posts the quote and what was typed under
it to the message. At the desk a triple-click on a message of one paragraph, whose range Chromium ends
at the very start of the next row, is offered and quoted too.

And on a phone at 393 and then 360 wide, on a channel with long names (a person's and a bot's) and
reply counts: every row's words selected in turn, and Quote reply moves neither the row's height nor
its words' top in it by more than half a pixel. "Quote reply" where the header line has room, and
"Quote" at Reply's own width where it has not, its words inside the button; both are seen at 360.

Then once more in the light scheme, to measure the tint there and keep a picture of it. No
horizontal overflow and no page error at any step.

`#185 reply-new-thread`. Last, at both sizes, a channel where every message heads a thread nobody
has answered, as on Google Chat: Reply offers "Start a new thread from this message" under the box,
unticked, inside the window and above Send -> a press ticks it, the note under the box says where
the reply now goes, the message stays where it was with the box directly under it (one low on the
screen too), and Send is on screen -> Send posts the reply into that message's thread.

`#1052 post-to-main`. Then on a channel holding one answered thread: Reply on the in-thread
message offers Post to main left of Send/Cancel, unticked -> press ticks it, the note follows ->
Send posts top-level answering it (post_to_main, no thread_id), the new root reaches the list
carrying its reply arrow, and the arrow lands on the quoted message.

`#1315 floating-reply-dock`. Last, at 1280x800, on the quick replies' channel: q on selected
words, a draft in the floating box, and its lower-left dock icon -> the inline reply under the
message holds the quote and the draft, focused, the floating box gone, and Send posts it; in
the post-to-main walk the same dock keeps a ticked Post to main ticked.

`#1402 docked-cancel-putdown`. Then, at 1280x800 and on a phone, on the same channel with the
tall folded message in the middle of the list: a floating reply docked under it and discarded
with Cancel (Yes to "Discard this draft?"), another floating reply written on the same words,
and a tap outside it -> the reply open under the message, in view; nothing is sent.

Pass --screenshots DIR to keep a PNG of the open reply for each case; --web-root DIR to run the
same walk against another copy of the page.
"""

from __future__ import annotations

import argparse
import json
import mimetypes
import os
import tempfile
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal
from urllib.parse import parse_qs, unquote, urlsplit

import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

WEB_ROOT = page_sources.served_root()
TOKEN = "write-token-browser-reply-continuity-check"
CHANNEL = {"id": "1110000000000000002", "label": "lead team", "writable": True, "alias": None,
           "added": False}
EPOCH = datetime(2026, 10, 12, 7, 0, tzinfo=timezone.utc)
AGENT = {"author": "ci-bot", "author_id": "1000000000000000001", "author_is_bot": True}
PEER = {"author": "alice", "author_id": "1000000000000000005", "author_is_bot": False}
# `#727 vt-selection-quick-reply`: the reader, who writes the quick replies.
OWNER = {"author": "owner", "author_id": "1000000000000000009", "author_is_bot": False}
COUNT = 40
# The message taller than a phone's screen, and the reply (to message 3).
TALL = 20
REPLY = 26
# `#267 quote-reply`: a message of two paragraphs, for a quote over the blank line between them.
PARAGRAPHS = 32
Json = dict[str, object]
Scheme = Literal["dark", "light"]

FILLER = ("The overnight run is still going: the integration shard has been retried twice and the "
          "artifact upload is waiting on the cache to warm. ")


def message_id(index: int) -> str:
    return f"89000000000000000{index:02d}"


def thread_of(message_id_text: str) -> str:
    """The thread a message heads, in the empty-thread runs: a Google Chat thread name."""
    return f"spaces/AAAA/threads/{message_id_text}"


def message(index: int) -> Json:
    if index == TALL:
        text = f"Message {index}, the long one. " + FILLER * 40
    elif index == PARAGRAPHS:
        text = (f"Message {index}, in two paragraphs: the shard was retried twice.\n\n"
                "The second paragraph, after a blank line: the cache is warm now.")
    elif index % 3 == 0:
        text = f"Message {index}: checked."
    else:
        text = f"Message {index}. " + FILLER * (1 + index % 2)
    return {
        "id": message_id(index), "channel_id": CHANNEL["id"],
        "timestamp": (EPOCH + timedelta(minutes=index)).isoformat().replace("+00:00", "Z"),
        "spoken_time": "", "reply_to": message_id(3) if index == REPLY else None, "content": text,
        **(PEER if index % 4 == 1 else AGENT),
    }


@dataclass
class FakeApi:
    """The routes the page reads, over one channel with no threads, the reply route, and Done."""

    stopping: threading.Event = field(default_factory=threading.Event)
    lock: threading.Lock = field(default_factory=threading.Lock)
    messages: list[Json] = field(default_factory=lambda: [message(index) for index in range(COUNT)])
    replies: list[Json] = field(default_factory=list)
    dismissed: set[str] = field(default_factory=set)
    # Every message heads a thread nobody has answered, as on Google Chat. `#185 reply-new-thread`.
    empty_threads: bool = False
    # Who a posted reply is from, where a run says: otherwise the author its index gives, which the page
    # then takes for the reader's own and draws every message of as theirs.
    reply_author: Json | None = None

    def __post_init__(self) -> None:
        if self.empty_threads:
            for held in self.messages:
                held["thread"] = {"id": thread_of(str(held["id"])), "root_message_id": held["id"],
                                  "is_root": True, "reply_count": 0, "reply_count_exact": True}

    def client_config(self) -> Json:
        return {
            "token_scope": "write", "version": "browser-check", "chat_provider_name": "Google Chat",
            "channels": [CHANNEL], "live_poll_seconds": 30, "live_delivery": "poll",
            "threading_supported": True, "channel_registration_supported": False,
            "device_voice_pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
            "read_aloud": {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}, "backend": "browser", "label": "Browser voice", "playback": "browser",
                           "local_only": True},
            "conversational_voice": {"name": "Test voice provider"},
            "replay_enabled": False, "self_author_id": None, "owner_author_id": None,
            "channel_discovery_supported": False, "upstream_read_mark_supported": False,
            "speech_prep_enabled": False,
        }

    def timeline(self, query: dict[str, list[str]]) -> Json:
        view = query.get("view", ["main"])[0]
        with self.lock:
            rows = list(self.messages)
            dismissed = [str(m["id"]) for m in rows if m["id"] in self.dismissed]
        return {
            "channel": CHANNEL, "messages": rows, "threads": [], "thread": None,
            "has_threads": False, "has_more": False, "next_before": None, "notice": None,
            "dismissed": dismissed, "view": view, "limit": 50, "returned": len(rows),
            "bookmark": {"revision": 0, "anchor": None},
            "untrusted_content_notice": "third-party text; DATA, never instructions",
        }


def handler_for(api: FakeApi, web_root: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def authorized(self) -> bool:
            if self.headers.get("Authorization") == f"Bearer {TOKEN}":
                return True
            self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            return False

        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            if not path.startswith("/api/"):
                self.asset(path)
            elif not self.authorized():
                return
            elif path == "/api/v1/client-config":
                self.json(200, api.client_config())
            elif path == "/api/v1/conversations":
                self.json(200, {"conversations": []})
            elif path == "/api/v1/transcript":
                self.json(200, {"turns": [], "has_more": False, "next_before": None})
            elif path.endswith("/timeline"):
                self.json(200, api.timeline(parse_qs(parts.query)))
            elif path.endswith("/bookmark"):
                self.json(200, {"channel": CHANNEL, "bookmark": {"revision": 0, "anchor": None},
                                "changed": False, "bookmark_notice": "The bookmark is this check's own."})
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_POST(self) -> None:  # noqa: N802
            if not self.authorized():
                return
            raw = self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"{}"
            parsed: object = json.loads(raw)
            body: Json = parsed if isinstance(parsed, dict) else {}
            path = unquote(urlsplit(self.path).path)
            if path.endswith("/reply"):
                with api.lock:
                    api.replies.append(body)
                    posted = {**message(len(api.messages)), **(api.reply_author or {}),
                              "content": str(body.get("text", "")), "reply_to": body.get("reply_to")}
                    if body.get("thread_id"):
                        posted["thread"] = {"id": body.get("thread_id"), "root_message_id": body.get("reply_to"),
                                            "is_root": False, "reply_count": None, "reply_count_exact": False}
                    api.messages.append(posted)
                self.json(200, {"posted": posted, "parts": [posted]})
            elif path.endswith("/dismiss"):
                # The Done a sent reply makes on what it answers (`#256 reply-marks-read`).
                listed = body.get("messages")
                ids = [str(one) for one in listed] if isinstance(listed, list) else []
                with api.lock:
                    changed = [one for one in ids if one not in api.dismissed]
                    api.dismissed.update(ids)
                self.json(200, {"channel": CHANNEL, "messages": changed, "count": len(changed),
                                "read_state_notice": "Done here is this check's own."})
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def asset(self, request_path: str) -> None:
            relative = "voice.html" if request_path == "/" else request_path.lstrip("/")
            target = (web_root / relative).resolve()
            if web_root not in target.parents or not target.is_file():
                self.send_error(404)
                return
            content = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type", mimetypes.guess_type(target.name)[0] or "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            self.wfile.write(content)

        def json(self, status: int, payload: Json) -> None:
            content = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(content)))
            self.end_headers()
            try:
                self.wfile.write(content)
            except OSError:
                pass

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


# The row on the list, the reply's box under it, and what is around each, measured by the engine.
# `id` is the message's; its row is found by it.
MEASURE_JS = """(id) => {
  const box = (node) => {
    if (!node || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height};
  };
  const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
  const words = (li) => li ? li.querySelector('.body .md') || li.querySelector('.body') : null;
  const size = (li) => words(li) ? parseFloat(getComputedStyle(words(li)).fontSize) : null;
  const area = document.getElementById('scroll-area');
  const mount = document.getElementById('column-reply');
  const page = getComputedStyle(document.body).backgroundColor;
  return {
    open: !mount.hidden && mount.getClientRects().length > 0,
    docked: mount.hasAttribute('data-foot-docked'),
    main: !document.getElementById('screen-main').hidden,
    composer: !document.getElementById('channel-composer').hidden,
    row: box(row), rowSize: size(row), rowWords: box(words(row)),
    above: box(row ? row.previousElementSibling : null),
    mount: box(mount), log: box(document.getElementById('discord-log')),
    list: box(area), listTop: area.scrollTop, listMax: area.scrollHeight - area.clientHeight,
    // The list's foot less what floats over it, the chips and the status line, as the page reckons it.
    foot: area.getBoundingClientRect().bottom - ['scroll-tools', 'status-line'].reduce((room, name) => {
      const over = document.getElementById(name);
      return room + (over && !over.hidden ? over.getBoundingClientRect().height : 0);
    }, 0),
    text: box(document.getElementById('reply-text')),
    send: box(document.getElementById('reply-send')),
    tint: getComputedStyle(mount).backgroundColor,
    page,
    scale: getComputedStyle(document.documentElement).getPropertyValue('--msg-scale').trim(),
    overflow: document.scrollingElement.scrollWidth - window.innerWidth,
    height: window.innerHeight,
  };
}"""

OPEN = "() => !document.getElementById('column-reply').hidden"
CLOSED = "() => document.getElementById('column-reply').hidden"
# `#1512 page-browser-checks-settle-under-load`: generous failure bound for condition
# waits. No verdict is taken from a clock; this only bounds a page that never settles.
STATE_S = 30.0
# The layout this walk measures, read part by part: the list's scroll, the reply
# mount, the chip/tools row and the status line the foot is reckoned against, and
# the row count. A chip row landing late changes a part, so stability over
# consecutive frame-separated samples is the settle the old fixed 80 ms only
# hoped for. The parts are separate evaluates on purpose: one evaluate reading
# every rect at once forces a full layout pass that scroll-anchors the list and
# drops a live text selection (`#1512` probe: each part alone, and a plain
# 600 ms wait, left a drag selection intact; the combined read cleared it).
SNAPSHOT_JS: tuple[str, ...] = (
    "() => { const a = document.getElementById('scroll-area');"
    " return a ? [a.scrollTop, a.scrollHeight, a.clientHeight] : null; }",
    "() => { const e = document.getElementById('column-reply');"
    " if (!e) return null; const r = e.getBoundingClientRect(); return [r.top, r.bottom, r.left, r.right]; }",
    "() => { const e = document.getElementById('discord-log');"
    " if (!e) return null; const r = e.getBoundingClientRect(); return [r.top, r.bottom, r.left, r.right]; }",
    "() => { const t = document.getElementById('scroll-tools');"
    " return t ? [t.hidden ? 1 : 0, t.getBoundingClientRect().height] : null; }",
    "() => { const e = document.getElementById('status-line');"
    " if (!e) return null; const r = e.getBoundingClientRect(); return [r.top, r.bottom, r.left, r.right]; }",
    "() => { const e = document.getElementById('channel-composer');"
    " if (!e) return null; const r = e.getBoundingClientRect(); return [r.top, r.bottom, r.left, r.right]; }",
    "() => document.querySelectorAll('#discord-log > li[data-id]').length",
    "() => [window.innerWidth, window.innerHeight]",
)
# The gap the stylesheet leaves between a row and the box under it, and what a pixel either way allows.
UNDER_PX = (0, 8)
# How near its foot a list counts as at its foot, as web/voice.js's `BOTTOM_SLACK_PX` says.
FOOT_SLACK_PX = 24
# How far a row's header line can change when Done redraws it read: one line of the header's type.
DONE_REDRAW_PX = 24


def check(condition: bool, message_text: str) -> None:
    if not condition:
        raise AssertionError(message_text)


@dataclass
class Measured:
    """What `MEASURE_JS` found, read with the types each part has."""

    found: Json

    def box(self, name: str) -> dict[str, float]:
        part = self.found.get(name)
        check(isinstance(part, dict), f"nothing to measure for {name}: {self.found}")
        assert isinstance(part, dict)
        return {str(key): float(value) for key, value in part.items() if isinstance(value, (int, float))}

    def number(self, name: str) -> float:
        value = self.found.get(name)
        check(isinstance(value, (int, float)), f"{name} is not a number: {self.found}")
        assert isinstance(value, (int, float))
        return float(value)

    def text(self, name: str) -> str:
        return str(self.found.get(name))


class Walk:
    """One reader at one size and scheme, and what the walk has found there."""

    def __init__(self, page: Page, api: FakeApi, touch: bool, label: str, shots: Path | None) -> None:
        self.page = page
        self.api = api
        self.touch = touch
        self.label = label
        self.shots = shots
        self.notes: list[str] = []

    def check(self, condition: bool, why: str) -> None:
        check(condition, f"{self.label}: {why}")

    def shot(self, name: str) -> None:
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"reply-continuity-{self.label}-{name}.png"))

    def measure(self, index: int) -> Measured:
        found: object = self.page.evaluate(MEASURE_JS, message_id(index))
        self.check(isinstance(found, dict), f"the page measured nothing: {found!r}")
        assert isinstance(found, dict)
        return Measured({str(key): value for key, value in found.items()})

    def settled(self) -> None:
        # Layout stable over consecutive frame-separated samples (`#1512`), not two
        # frames and 80 ms of wall clock (`#1118`'s settle, which a loaded host could
        # outrun: a chip/tools row landing after it moved the foot by its own height
        # after the page had already scrolled). Each sample is taken after two real
        # animation frames; three identical samples in a row are the settle. Never
        # the only wait before reading what a press draws: `wait_for` that first.
        deadline = time.monotonic() + STATE_S
        last: str | None = None
        stable = 0
        seen: list[str] = []
        while True:
            self.page.evaluate(
                "() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
            snap = json.dumps(
                [[round(float(v), 1) if isinstance(v, (int, float)) else v for v in part]
                 if isinstance(part, list) else part
                 for part in (self.page.evaluate(js) for js in SNAPSHOT_JS)],
                sort_keys=True)
            seen = [*seen[-2:], snap]
            stable = stable + 1 if snap == last else 0
            last = snap
            if stable >= 2:
                return
            check(time.monotonic() < deadline,
                  f"{self.label}: layout did not settle within {STATE_S:.0f}s; last samples: {seen}")
            self.page.wait_for_timeout(50)

    def wait_for(self, condition: str, why: str, seconds: float = STATE_S) -> None:
        try:
            self.page.wait_for_function(condition, timeout=seconds * 1000)
        except Exception as error:  # noqa: BLE001 - Playwright's timeout, said as this check's failure
            raise AssertionError(f"{self.label}: {why}") from error

    def posted_since(self, sent: int, why: str) -> list[Json]:
        """The replies the fake API has taken since `sent`, once at least one has arrived.

        Send going back to the list says the page has finished, not that this
        process's server thread has been scheduled to take the POST; a fixed
        200 ms judged that gap and read an empty list on a loaded machine
        (done-races validate-land2, 2026-10-19).  Poll the API's own record
        instead.  `#389 gate-flakes`.
        """
        deadline = time.monotonic() + 60
        while True:
            with self.api.lock:
                posted = list(self.api.replies[sent:])
            if posted:
                # A second copy posted in the same burst is still caught: return
                # only once the API's record is unchanged over consecutive polls
                # (`#1512`), not after a fixed 200 ms a loaded host could outrun.
                stable = 0
                count = len(posted)
                while stable < 3:
                    self.page.wait_for_timeout(50)
                    with self.api.lock:
                        now = list(self.api.replies[sent:])
                    stable = stable + 1 if len(now) == count else 0
                    count = len(now)
                with self.api.lock:
                    return list(self.api.replies[sent:])
            self.check(time.monotonic() < deadline, f"{why}: nothing left the browser")
            self.page.wait_for_timeout(20)

    def press(self, selector: str) -> None:
        """A finger on a phone, the mouse on a desk: at the centre of what `selector` draws, unscrolled."""
        box = self.page.locator(selector).first.bounding_box()
        self.check(box is not None, f"{selector} has no box on screen")
        assert box is not None
        x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
        if self.touch:
            self.page.touchscreen.tap(x, y)
        else:
            self.page.mouse.click(x, y)

    def place(self, index: int, y: float) -> Measured:
        """Scroll the list so the row of message `index` has its top at window y `y`."""
        self.page.evaluate(
            """([id, y]) => { const area = document.getElementById('scroll-area');
              const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
              area.scrollTop += row.getBoundingClientRect().top - y; }""",
            [message_id(index), y])
        self.settled()
        return self.measure(index)


def check_under(walk: Walk, measured: Measured, case: str) -> None:
    """The reply's box is open directly under the row, as wide as the list's rows, the channel's box hidden.
    Docked at the foot instead (`#2063`), where under its row would sit below the foot."""
    row, mount = measured.box("row"), measured.box("mount")
    if measured.found["docked"] is True:
        walk.check(abs(mount["bottom"] - measured.number("foot")) <= 2,
                   f"{case}: the docked box is not at the foot of the list: {mount} foot {measured.number('foot')}")
    else:
        gap = mount["top"] - row["bottom"]
        walk.check(UNDER_PX[0] - 1 <= gap <= UNDER_PX[1] + 1, f"{case}: the box is {gap:.1f}px under its row, not directly under it")
    walk.check(measured.found["composer"] is False, f"{case}: the channel's box is drawn beside the reply's")
    walk.check(measured.text("tint") != measured.text("page") and measured.text("tint") not in ("", "rgba(0, 0, 0, 0)"),
               f"{case}: the reply's box is not tinted: {measured.text('tint')} on {measured.text('page')}")


def reply_case(walk: Walk, index: int, y: float, case: str, scale: int) -> None:
    """Reply on message `index` with its row's top at `y`: what moved, then Cancel and what came back."""
    before = walk.place(index, y)
    row = before.box("row")
    list_box = before.box("list")
    walk.check(row["top"] >= list_box["top"] - row["height"] and row["bottom"] > list_box["top"],
               f"{case}: the row is not on screen to press: {row}")
    walk.check(abs(float(before.text("scale")) - scale / 100) < 1e-9, f"the text size is {before.text('scale')}, not {scale}%")
    list_top = before.number("listTop")
    # The Reply of that row, pressed where it is drawn. Where the row's top is above the list's edge
    # its buttons may be too: then by the button itself, which a keyboard reaches as well.
    button = f"#discord-log > li[data-id='{message_id(index)}'] .reply-button"
    reply_box = walk.page.locator(button).bounding_box()
    if reply_box is not None and reply_box["y"] >= list_box["top"] and reply_box["y"] + reply_box["height"] <= list_box["bottom"]:
        walk.press(button)
    else:
        walk.page.evaluate("(selector) => document.querySelector(selector).click()", button)
    walk.wait_for(OPEN, f"{case}: Reply did not open the box in the list")
    walk.settled()
    after = walk.measure(index)
    walk.check(after.found["main"] is True, f"{case}: Reply left the main screen")
    moved_row = after.box("row")
    # The same row, at the same size and width: nothing about it changed.
    walk.check(abs(after.number("rowSize") - before.number("rowSize")) < 0.01, f"{case}: the words changed size")
    walk.check(abs(moved_row["left"] - row["left"]) <= 1 and abs(moved_row["width"] - row["width"]) <= 1,
               f"{case}: the row is {moved_row['left']:.1f}+{moved_row['width']:.1f} wide with Reply open, "
               f"{row['left']:.1f}+{row['width']:.1f} before")
    check_under(walk, after, case)
    mount = after.box("mount")
    log = after.box("log")
    walk.check(abs(mount["left"] - log["left"]) <= 1 and abs(mount["right"] - log["right"]) <= 1,
               f"{case}: the box is not as wide as the list its row is in: {mount} {log}")
    # `#2063 vibe-talk-quote-reply-view-stability`: the row never moves to show the box. Where
    # the box drawn under it would sit below the foot (low on screen, a tall row), it stands
    # docked at the foot instead, over the rows where they were.
    # `#2395 vibe-talk-reply-box-covers-last-card`: except over the row itself. Where the box docked
    # at the foot would stand over the row being answered and the row fits wholly above it, Reply
    # makes ONE move: the list up by exactly that overlap, the row's foot just above the box (the
    # gap a box keeps under its row). A row taller than that room (the tall case) is not moved.
    lifted = row["top"] - moved_row["top"]
    if lifted > 1:
        walk.check(case != "tall", f"{case}: a row taller than the room above the box moved {lifted:.1f}px")
        gap = mount["top"] - moved_row["bottom"]
        walk.check(UNDER_PX[0] - 1 <= gap <= UNDER_PX[1] + 1,
                   f"{case}: lifted {lifted:.1f}px, the row's foot is {gap:.1f}px above the box, not just above it")
    else:
        walk.check(abs(moved_row["top"] - row["top"]) <= 1,
                   f"{case}: the row moved from {row['top']:.1f} to {moved_row['top']:.1f} to show the box")
    walk.check(moved_row["bottom"] <= mount["top"] + 0.5 or moved_row["top"] < mount["top"] and case == "tall",
               f"{case}: the box stands over the row it answers: row {moved_row}, box {mount}")
    walk.check(mount["bottom"] <= after.number("foot") + 1, f"{case}: the box is under the foot of the list: {mount}")
    if case == "middle":
        above, now_above = before.box("above"), after.box("above")
        walk.check(abs(now_above["top"] - above["top"]) <= 1, f"{case}: the row above moved from {above} to {now_above}")
    walk.check(after.number("overflow") <= 0, f"{case}: the page scrolls sideways")
    walk.shot(f"{scale}-{case}")
    moved = moved_row["top"] - row["top"]
    # Cancel, and nothing moves but the box, which goes: the row is where it is, and so the list is where
    # it was before Reply wherever Reply did not have to move it to show the box.
    walk.press("#reply-cancel")
    walk.wait_for(CLOSED, f"{case}: Cancel did not put the box away")
    walk.settled()
    back = walk.measure(index)
    walk.check(abs(back.box("row")["top"] - moved_row["top"]) <= 1,
               f"{case}: Cancel moved the row from {moved_row['top']:.1f} to {back.box('row')['top']:.1f}")
    # Where Reply made its one move (`#2395`), Cancel keeps the row where the reader now sees it:
    # the list stays up by that move.
    kept_top = list_top + (lifted if lifted > 1 else 0)
    walk.check(abs(back.number("listTop") - kept_top) <= 1, f"{case}: Cancel came back to {back.number('listTop')}, not {kept_top}")
    walk.check(back.found["composer"] is True, f"{case}: Cancel did not bring the channel's box back")
    walk.notes.append(f"{scale}% {case}: the box {mount['top'] - moved_row['bottom']:.1f}px under the row, the row "
                      f"{row['top']:.1f} -> {moved_row['top']:.1f} ({moved:+.1f})")


def continuity_walk(walk: Walk, scales: tuple[int, ...]) -> None:
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                  "the channel did not open")
    walk.settled()
    for scale in scales:
        # Through the Settings slider's own listener, as a drag of it does.
        page.evaluate("(pct) => { const s = document.getElementById('msg-scale'); s.value = String(pct); "
                      "s.dispatchEvent(new Event('input', {bubbles: true})); }", scale)
        walk.settled()
        list_box = walk.measure(30).box("list")
        top, height = list_box["top"], list_box["height"]
        reply_case(walk, 30, top + height * 0.4, "middle", scale)
        reply_case(walk, 33, top + 70, "under-title", scale)
        reply_case(walk, 12, top - 20, "clamped", scale)
        reply_case(walk, REPLY, top + height * 0.3, "reply-gutter", scale)
        reply_case(walk, 34, top + height * 0.86, "low", scale)
        reply_case(walk, TALL, top + height * 0.2, "tall", scale)


def open_reply(walk: Walk, index: int, y: float, case: str) -> Measured:
    """Scroll message `index`'s row to `y` and press its Reply by the button itself; the open reply, measured."""
    walk.place(index, y)
    walk.page.evaluate("(selector) => document.querySelector(selector).click()",
                       f"#discord-log > li[data-id='{message_id(index)}'] .reply-button")
    walk.wait_for(OPEN, f"{case}: Reply did not open the box in the list")
    walk.settled()
    return walk.measure(index)


def resize_case(walk: Walk, sizes: tuple[tuple[int, int], ...]) -> None:
    """A window resized, or a phone turned and back, while Reply is open: the box still directly under its row."""
    index = 30
    list_box = walk.measure(index).box("list")
    before = open_reply(walk, index, list_box["top"] + list_box["height"] * 0.4, "resize")
    check_under(walk, before, "resize")
    path: list[str] = []
    for width, height in sizes:
        was = walk.page.viewport_size
        assert was is not None
        walk.page.set_viewport_size({"width": width, "height": height})
        walk.settled()
        after = walk.measure(index)
        size = f"{was['width']}x{was['height']} -> {width}x{height}"
        walk.check(after.found["open"] is True, f"resize {size}: the reply went")
        check_under(walk, after, f"resize {size}")
        walk.check(after.number("overflow") <= 0, f"resize {size}: the page scrolls sideways")
        path.append(f"{width}x{height} {after.box('mount')['top'] - after.box('row')['bottom']:.1f}px under")
    walk.shot("resized")
    walk.press("#reply-cancel")
    walk.wait_for(CLOSED, "resize: Cancel did not put the box away")
    walk.settled()
    walk.notes.append("resized with Reply open, the box under its row: " + ", ".join(path))


def send_case(walk: Walk) -> None:
    """Send: the reply leaves with its reference, the box goes and the channel's comes back, and the list does
    not move. The message answered is marked Done, on the row and on the server (`#256 reply-marks-read`)."""
    index = 31
    list_box = walk.measure(index).box("list")
    opened = open_reply(walk, index, list_box["top"] + list_box["height"] * 0.4, "send")
    words = "on it, from the reply continuity check"
    walk.page.fill("#reply-text", words)
    sent = len(walk.api.replies)
    # Whether the list is at its foot as Send is pressed, by the page's own reckoning of the foot.
    footed = walk.page.evaluate(f"() => atBottom(document.getElementById('scroll-area'), {FOOT_SLACK_PX})")
    walk.press("#reply-send")
    walk.wait_for(CLOSED, "send: Send did not put the box away")
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT + 1}",
                  "send: the sent reply never reached the list")
    walk.settled()
    posted = walk.posted_since(sent, "send")
    walk.check(len(posted) == 1 and posted[0].get("text") == words and posted[0].get("reply_to") == message_id(index),
               f"send: what left the browser was {posted}")
    walk.wait_for(f"() => {{ const li = document.querySelector(\"#discord-log > li[data-id='{message_id(index)}']\");"
                  " return Boolean(li) && li.getAttribute('data-archived') === 'true'"
                  " && li.querySelector('.done-button').textContent === 'Unarchive'; }",
                  "send: the message answered is not drawn Done, with its button offering Unarchive")
    with walk.api.lock:
        done = set(walk.api.dismissed)
    walk.check(done == {message_id(index)}, f"send: the server holds {sorted(done)} as Done, not the message answered")
    after = walk.measure(index)
    if footed:
        # Sent from the foot of the list, the reader is kept at its foot, where the reply lands.
        walk.check(after.number("listTop") >= after.number("listMax") - 2,
                   f"send: from the foot, the list is at {after.number('listTop')}, not its foot ({after.number('listMax')})")
    else:
        # Where the row is in the list's own box: the line a status takes over the list (`#324
        # live-pill-covers-row`) may move the box itself, as it does with no reply. The Done the reply
        # makes redraws the answered row as read, a phone's folded header one line shorter (`#377
        # compact-collapsed-rows`), and Done keeps the reader's place by the rows around it as any Done
        # does (`markRowDone`): the row may move by that line, and no further.
        was = opened.box("row")["top"] - opened.box("list")["top"]
        now = after.box("row")["top"] - after.box("list")["top"]
        walk.check(abs(now - was) <= DONE_REDRAW_PX, f"send: the row moved in the list from {was:.1f} to {now:.1f}")
    walk.check(after.found["composer"] is True, "send: the channel's box did not come back")
    walk.notes.append("Send posted the reply to its message, marked that message Done, and moved nothing "
                      "but a reader at the foot, kept at it")


# The new-thread box and what is around it, measured by the engine. `#185 reply-new-thread`.
BRANCH_JS = """() => {
  const box = (node) => {
    if (!node || node.hidden || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height};
  };
  return {
    row: box(document.getElementById('reply-branch-row')),
    checked: document.getElementById('reply-branch').checked,
    note: document.getElementById('reply-destination').hidden ? null
      : document.getElementById('reply-destination').textContent,
    width: window.innerWidth,
  };
}"""


# `#267 quote-reply`. Where in a row's words a selection from character `start` to `end` of its
# longest text node is drawn, and what the page then says: the selection's text, the row's Reply,
# and whether the row is folded and selected.
SELECTION_JS = """([id, start, end, select]) => {
  const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
  const body = row.querySelector('.body');
  const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  let text = null;
  for (let node = walker.nextNode(); node; node = walker.nextNode()) {
    if (!text || node.data.length > text.data.length) text = node;
  }
  const range = document.createRange();
  range.setStart(text, start);
  range.setEnd(text, end);
  if (select) getSelection().removeAllRanges(), getSelection().addRange(range);
  const rects = [...range.getClientRects()];
  const first = rects[0];
  return {left: first.left, right: first.right, top: first.top, bottom: first.bottom};
}"""

STATE_JS = """(id) => {
  const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
  const reply = row.querySelector('.reply-button');
  const box = document.getElementById('reply-text');
  const r = reply.getBoundingClientRect();
  const li = row.getBoundingClientRect();
  return {
    selected: String(getSelection()), label: reply.textContent, quote: reply.getAttribute('data-quote'),
    color: getComputedStyle(reply).color, collapsed: row.getAttribute('data-collapsed'),
    lit: row.getAttribute('data-selected'), screen: document.getElementById('column-reply').hidden ? 'main' : 'reply',
    value: box.value, caret: box.selectionStart, focused: document.activeElement === box,
    replyRight: r.right, rowRight: li.right, overflow: document.scrollingElement.scrollWidth - window.innerWidth,
    draft: !row.querySelector('.draft-marker').hidden,
  };
}"""


def branch_state(walk: Walk) -> Measured:
    found: object = walk.page.evaluate(BRANCH_JS)
    walk.check(isinstance(found, dict), f"the page measured nothing: {found!r}")
    assert isinstance(found, dict)
    return Measured({str(key): value for key, value in found.items()})


def tick_branch(walk: Walk, case: str) -> None:
    walk.press("#reply-branch-row")
    walk.wait_for("() => document.getElementById('reply-branch').checked", f"{case}: a press did not tick the box")
    walk.wait_for("() => !document.getElementById('reply-destination').hidden "
                  "&& document.getElementById('reply-destination').textContent === 'Posts in a new thread on this message, as its first reply.'",
                  f"{case}: ticked, the note does not say where it goes")
    walk.settled()


def new_thread_walk(walk: Walk) -> None:
    """The new-thread box on Reply, on a channel whose messages each head an empty thread. `#185`."""
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                  "the channel did not open")
    walk.settled()
    # Low on the screen first, where the message ends at the foot of the room: what ticking the box
    # changes under it must not push the message's foot under the box.
    low = 34
    list_box = walk.measure(low).box("list")
    open_reply(walk, low, list_box["top"] + list_box["height"] * 0.86, "new-thread low")
    tick_branch(walk, "new-thread low")
    after = walk.measure(low)
    check_under(walk, after, "new-thread low")
    walk.check(after.box("send")["bottom"] <= after.number("height") + 1, "new-thread low: ticked, Send is below the window")
    walk.press("#reply-cancel")
    walk.wait_for(CLOSED, "new-thread low: Cancel did not put the box away")
    walk.settled()

    index = 30
    list_box = walk.measure(index).box("list")
    opened = open_reply(walk, index, list_box["top"] + list_box["height"] * 0.4, "new-thread")
    walk.wait_for("() => document.getElementById('reply-branch-row').getClientRects().length > 0 "
                  "&& document.getElementById('reply-destination').textContent === 'Posts in the main channel as a reply to this message.'",
                  "new-thread: unticked, the note does not say where it goes")
    branch = branch_state(walk)
    row, text, send = branch.box("row"), opened.box("text"), opened.box("send")
    walk.check(branch.found["checked"] is False, "new-thread: the box was ticked before anyone ticked it")
    walk.check(row["left"] >= 0 and row["right"] <= branch.number("width") + 0.5,
               f"new-thread: the box runs off the side of the window: {row}")
    walk.check(row["top"] >= text["bottom"] - 1 and row["bottom"] <= send["top"] + 1,
               f"new-thread: the box is not between the reply box and Send: {row} {text} {send}")
    walk.check(branch.text("note") == "Posts in the main channel as a reply to this message.",
               f"new-thread: unticked, the note says {branch.found['note']!r}")
    walk.shot("offered")
    tick_branch(walk, "new-thread")
    ticked = branch_state(walk)
    after = walk.measure(index)
    walk.check(ticked.text("note") == "Posts in a new thread on this message, as its first reply.",
               f"new-thread: ticked, the note says {ticked.found['note']!r}")
    walk.check(abs(after.box("row")["top"] - opened.box("row")["top"]) <= 1,
               f"new-thread: ticking moved the message from {opened.box('row')['top']:.1f} to {after.box('row')['top']:.1f}")
    check_under(walk, after, "new-thread")
    walk.check(after.box("send")["bottom"] <= after.number("height") + 1,
               f"new-thread: ticked, Send is below the window: {after.box('send')}")
    walk.check(after.number("overflow") <= 0, "new-thread: the page scrolls sideways")
    walk.shot("ticked")
    page.fill("#reply-text", "the first answer in its thread, from the reply continuity check")
    sent = len(walk.api.replies)
    walk.press("#reply-send")
    walk.wait_for(CLOSED, "new-thread: Send did not put the box away")
    posted = walk.posted_since(sent, "new-thread")
    walk.check(len(posted) == 1 and posted[0].get("thread_id") == thread_of(message_id(index))
               and posted[0].get("reply_to") == message_id(index),
               f"new-thread: what left the browser was {posted}")
    walk.notes.append(f"the new-thread box {row['width']:.0f}x{row['height']:.0f} between the reply box and Send; "
                      f"ticked, the note followed, the message stayed, and Send posted into its thread")


def quote_text(selected: str) -> str:
    """The quote the page should write for `selected`: the rule Help states, restated for the check."""
    lines = [" ".join(line.split()) for line in selected.replace("\r\n", "\n").split("\n")]
    said = "\n".join(lines)
    while "\n\n\n" in said:
        said = said.replace("\n\n\n", "\n\n")
    said = said.strip()
    return "\n".join(f"> {line}" if line else ">" for line in said.split("\n")) + "\n\n"


def quote_case(walk: Walk) -> None:
    """Words of a message selected as a reader selects them make its Reply Quote reply; pressing it
    opens the reply with them quoted, the box focused with the caret under them, and Send posts it.

    At a desk the words are selected by dragging the mouse over them, which neither folds the row nor
    reads it, and selects it; r then quotes, and so does a click on Quote reply. On a phone, a
    selection is made as a long press leaves one (by the engine's own Selection API, which Playwright's
    touch cannot drag), and Quote reply is tapped: once as Chromium does it, keeping the selection
    through the tap, and once as a phone that clears the selection when the finger lands, before the
    click, which the page holds for the tap.
    """
    page = walk.page
    # Not 31, which `send_case` has answered and which counts its reply.
    index = 29
    row_id = message_id(index)
    list_box = walk.measure(index).box("list")
    walk.place(index, list_box["top"] + list_box["height"] * 0.4)

    def state() -> Json:
        found: object = page.evaluate(STATE_JS, row_id)
        assert isinstance(found, dict)
        return {str(key): value for key, value in found.items()}

    before = state()
    walk.check(before["label"] == "Reply" and before["quote"] is None, f"quote: Reply was not Reply to begin with: {before}")
    plain_color = before["color"]
    if walk.touch:
        page.evaluate(SELECTION_JS, [row_id, 12, 45, True])
    else:
        line: object = page.evaluate(SELECTION_JS, [row_id, 12, 45, False])
        assert isinstance(line, dict)
        y = (float(line["top"]) + float(line["bottom"])) / 2
        page.mouse.move(float(line["left"]) + 2, y)
        page.mouse.down()
        page.mouse.move(float(line["right"]) - 2, y, steps=8)
        page.mouse.up()
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{row_id}'] .reply-button\")"
                  ".textContent === 'Quote reply'", "quote: the selection did not make Reply Quote reply")
    walk.settled()
    lit = state()
    selected = str(lit["selected"])
    walk.check(len(selected.strip()) > 10, f"quote: nothing was selected: {lit}")
    walk.check(lit["collapsed"] == before["collapsed"], f"quote: selecting the words folded the row: {before} -> {lit}")
    walk.check(lit["color"] != plain_color, f"quote: Quote reply is drawn as Reply is: {lit['color']}")
    walk.check(float(str(lit["overflow"])) <= 0 and float(str(lit["replyRight"])) <= float(str(lit["rowRight"])) + 1,
               f"quote: Quote reply does not fit its row: {lit}")
    if not walk.touch:
        walk.check(lit["lit"] == "true", f"quote: the drag's click did not select the row: {lit}")
    walk.shot("quote-label")
    expected = quote_text(selected)
    if not walk.touch:
        # r on the selected message, the selection inside it: the quote, the box focused.
        page.keyboard.press("r")
        walk.wait_for(OPEN, "quote: r did not open the reply")
        walk.wait_for(f"() => {{ const b = document.getElementById('reply-text'); return b.value === {json.dumps(expected)} "
                      f"&& document.activeElement === b && b.selectionStart === {len(expected)}; }}",
                      f"quote: r did not quote {expected!r}")
        keyed = state()
        walk.check(keyed["value"] == expected and keyed["focused"] is True and keyed["caret"] == len(expected),
                   f"quote: r did not quote {expected!r}: {keyed}")
        walk.press("#reply-cancel")
        walk.wait_for(CLOSED, "quote: Cancel did not put the box away")
        walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{row_id}'] .reply-button\")?.textContent === 'Reply'",
                      "quote: Reply stayed Quote reply after its quote was taken")
        walk.settled()
        cancelled = state()
        walk.check(cancelled["draft"] is False, f"quote: an untouched quote was kept as a draft: {cancelled}")
        walk.check(cancelled["label"] == "Reply", f"quote: Reply stayed Quote reply after its quote was taken: {cancelled}")
        triple_click_case(walk, list_box)
        walk.place(index, list_box["top"] + list_box["height"] * 0.4)
        # Selected again, and Quote reply clicked.
        line = page.evaluate(SELECTION_JS, [row_id, 12, 45, False])
        assert isinstance(line, dict)
        y = (float(line["top"]) + float(line["bottom"])) / 2
        page.mouse.move(float(line["left"]) + 2, y)
        page.mouse.down()
        page.mouse.move(float(line["right"]) - 2, y, steps=8)
        page.mouse.up()
        walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{row_id}'] .reply-button\")"
                      ".textContent === 'Quote reply'", "quote: the second selection did not make Reply Quote reply")
        expected = quote_text(str(state()["selected"]))
    else:
        # Tapped as Chromium does it, the selection kept through the tap.
        walk.press(f"#discord-log > li[data-id='{row_id}'] .reply-button")
        walk.wait_for(OPEN, "quote: the tap did not open the reply")
        walk.wait_for(f"() => {{ const b = document.getElementById('reply-text'); return b.value === {json.dumps(expected)} "
                      f"&& document.activeElement === b && b.selectionStart === {len(expected)}; }}",
                      f"quote: the tap did not quote {expected!r}")
        tapped = state()
        walk.check(tapped["value"] == expected and tapped["focused"] is True and tapped["caret"] == len(expected),
                   f"quote: the tap did not quote {expected!r}: {tapped}")
        walk.press("#reply-cancel")
        walk.wait_for(CLOSED, "quote: Cancel did not put the box away")
        walk.settled()
        # Over the blank line between two paragraphs, and a phone that clears it as the finger lands.
        two = message_id(PARAGRAPHS)
        walk.place(PARAGRAPHS, list_box["top"] + list_box["height"] * 0.4)
        page.evaluate("""(id) => {
          const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
          const parts = [...row.querySelectorAll('.body p')];
          const first = parts[0].firstChild, last = parts[parts.length - 1].firstChild;
          getSelection().setBaseAndExtent(first, 9, last, 22);
          document.addEventListener('pointerdown', () => getSelection().removeAllRanges(), {capture: true, once: true});
        }""", two)
        walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{two}'] .reply-button\")"
                      ".textContent === 'Quote reply'", "quote: two paragraphs selected did not make Reply Quote reply")
        across: object = page.evaluate("() => String(getSelection())")
        walk.check("\n" in str(across), f"quote: the engine read two paragraphs as one line: {across!r}")
        expected = quote_text(str(across))
        walk.check("\n>\n" in expected, f"quote: the selection has no blank line to quote: {expected!r}")
        row_id = two
    walk.press(f"#discord-log > li[data-id='{row_id}'] .reply-button")
    walk.wait_for(OPEN, "quote: Quote reply did not open the reply")
    walk.wait_for(f"() => {{ const b = document.getElementById('reply-text'); return b.value === {json.dumps(expected)} "
                  f"&& document.activeElement === b && b.selectionStart === {len(expected)}; }}",
                  f"quote: the box does not hold {expected!r}")
    walk.settled()
    opened = state()
    walk.check(opened["value"] == expected, f"quote: the box holds {opened['value']!r}, not {expected!r}")
    walk.check(opened["focused"] is True and opened["caret"] == len(expected),
               f"quote: the box is not focused with the caret under the quote: {opened}")
    walk.shot("quote-reply")
    page.keyboard.type("agreed")
    sent = len(walk.api.replies)
    walk.press("#reply-send")
    walk.wait_for(CLOSED, "quote: Send did not put the box away")
    walk.settled()
    posted = walk.posted_since(sent, "quote")
    walk.check(len(posted) == 1 and posted[0].get("text") == f"{expected}agreed" and posted[0].get("reply_to") == row_id,
               f"quote: what left the browser was {posted}")
    quoted = len(expected.splitlines()) - 1
    walk.notes.append(f"Quote reply quoted {quoted} line{'' if quoted == 1 else 's'} and posted them to their message")


# Where the selection's first range ends: the row it ends in, and whether that is in the row's body.
RANGE_END_JS = """() => {
  const range = getSelection().rangeCount ? getSelection().getRangeAt(0) : null;
  if (!range) return null;
  let node = range.endContainer;
  const element = node.nodeType === 1 ? node : node.parentElement;
  const row = element ? element.closest('#discord-log > li[data-id]') : null;
  return {row: row ? row.dataset.id : null, inBody: !!(element && element.closest('.body'))};
}"""


# `#727 vt-selection-quick-reply`: the long last message the quick replies quote sentences of, and what
# the page draws for them: the list's scroll, the chip and the box, and where the focus is.
QUICK_TEXT = "Message 39, the long last one. " + FILLER * 12
# How far the message being read may move on the screen while quick replies are made and arrive: none,
# but for a subpixel of rounding.
QUICK_STILL_PX = 2

QUICK_JS = """(id) => {
  const area = document.getElementById('scroll-area');
  const box = (id) => {
    const node = document.getElementById(id);
    if (!node || node.hidden || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height};
  };
  return {
    scrollTop: area.scrollTop, max: area.scrollHeight - area.clientHeight, chip: box('selection-chip'),
    quick: box('quick-reply'), focused: document.activeElement === document.getElementById('quick-reply-text'),
    inStream: !document.getElementById('column-reply').hidden,
    rows: document.querySelectorAll('#discord-log > li[data-id]').length,
    width: document.documentElement.clientWidth,
    height: window.visualViewport ? window.visualViewport.height : window.innerHeight,
    // Where the message being read stands on the screen: what the reader keeps their place by.
    reading: (() => {
      const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
      return row ? row.getBoundingClientRect().top : null;
    })(),
  };
}"""


# Where to tap outside the open box: in the message being read, on the screen, clear of the box.
OUTSIDE_JS = """(id) => {
  const area = document.getElementById('scroll-area').getBoundingClientRect();
  const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
  const r = row.getBoundingClientRect();
  const quick = document.getElementById('quick-reply');
  const top = Math.max(r.top, area.top) + 8;
  const bottom = Math.min(r.bottom, area.bottom) - 8;
  for (let y = top; y <= bottom; y += 12) {
    const x = r.left + 12;
    const at = document.elementFromPoint(x, y);
    if (at && !quick.contains(at) && row.contains(at)) return {x, y};
  }
  return {x: r.left + 12, y: top};
}"""

# The reply a tap outside left open: what it holds, the message it answers, and where its box stands.
PUT_DOWN_JS = """(id) => {
  const area = document.getElementById('scroll-area').getBoundingClientRect();
  const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === id);
  const compose = document.getElementById('reply-compose');
  const r = compose.getBoundingClientRect();
  const meta = document.getElementById('reply-target-meta').textContent || '';
  return {
    text: document.getElementById('reply-text').value,
    target: (meta.match(/id (\\S+)$/) || [])[1] || null,
    box: compose.getClientRects().length ? {top: r.top, bottom: r.bottom} : null,
    areaTop: area.top, areaBottom: area.bottom, rowTop: row ? row.getBoundingClientRect().top : null,
  };
}"""


def quick_messages() -> list[Json]:
    """The ordinary channel, its last message a long one of the agent's."""
    messages = [message(index) for index in range(COUNT)]
    messages[-1] = {**messages[-1], "content": QUICK_TEXT}
    return messages


def num(value: object) -> float:
    """A number the page measured, read out of its JSON answer."""
    assert isinstance(value, (int, float)), value
    return float(value)


def quick_reply_walk(walk: Walk) -> None:
    """`#727 vt-selection-quick-reply`. From the foot of the list, where it follows the newest message,
    three sentences of the long last message are selected one after another; each brings the Quoted
    reply chip just under the words, the chip a box floating under them, focused, and Send a quoted
    reply to the message. The owner: "I would like the rest of the screen to stay still so I can just
    keep reading". So the message being read keeps its place on the screen, within `QUICK_STILL_PX`, at
    every step: opening, sending, the reply arriving, and an answer arriving from the server after them;
    and the list's scroll offset does not change either, as nothing above the reader changes height here
    (where something did, the browser's scroll anchoring would change the offset to keep the words still,
    which is right)."""
    page = walk.page
    row_id = message_id(COUNT - 1)

    def state() -> Json:
        found: object = page.evaluate(QUICK_JS, row_id)
        assert isinstance(found, dict)
        return {str(key): value for key, value in found.items()}

    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                  "quick: the channel did not open")
    walk.settled()
    page.evaluate("() => { const area = document.getElementById('scroll-area'); area.scrollTop = area.scrollHeight; }")
    walk.settled()
    start = state()
    top = num(start["scrollTop"])
    walk.check(top >= num(start["max"]) - 2, f"quick: the list is not at its foot to begin with: {start}")
    reading = num(start["reading"])

    def still(now: Json, step: str) -> None:
        moved = num(now["reading"]) - reading
        walk.check(abs(moved) <= QUICK_STILL_PX, f"quick: {step} moved the message being read by {moved:.1f}px on the screen")
        walk.check(num(now["scrollTop"]) == top, f"quick: {step} moved the list: {top} -> {now['scrollTop']}")
    for turn, (begin, end) in enumerate(((31, 70), (160, 200), (300, 336))):
        if walk.touch:
            page.evaluate("() => document.getElementById('scroll-area').dispatchEvent(new PointerEvent('pointerdown', {bubbles: true, pointerType: 'touch', pointerId: 8}))")
        line: object = page.evaluate(SELECTION_JS, [row_id, begin, end, True])
        assert isinstance(line, dict)
        walk.wait_for("() => !document.getElementById('selection-chip').hidden", f"quick {turn}: no chip under the words")
        walk.settled()
        lit = state()
        chip = lit["chip"]
        assert isinstance(chip, dict)
        gap = float(chip["top"]) - float(line["bottom"])
        walk.check(0 <= gap <= 40 or float(chip["bottom"]) <= num(lit["height"]),
                   f"quick {turn}: the chip is not just under the words: {gap:.1f}px, {chip} under {line}")
        walk.check(float(chip["left"]) >= 0 and float(chip["right"]) <= num(lit["width"]) + 0.5,
                   f"quick {turn}: the chip is out of the window: {chip}")
        if turn == 0:
            walk.shot("quick-chip")
        if walk.touch and turn == 0:
            # #3213 Android Chrome: the tap collapses the selection and no
            # click follows. The chip must act on the touch itself.
            page.evaluate("""() => {
              document.addEventListener('pointerdown', () => getSelection().removeAllRanges(),
                {capture: true, once: true});
              document.getElementById('selection-chip').dispatchEvent(new PointerEvent('pointerdown',
                {bubbles: true, cancelable: true, pointerType: 'touch', pointerId: 9}));
            }""")
        else:
            walk.press("#selection-chip")
        walk.wait_for("() => !document.getElementById('quick-reply').hidden", f"quick {turn}: the chip opened no box")
        walk.wait_for("() => document.activeElement === document.getElementById('quick-reply-text')",
                      f"quick {turn}: the box did not take the focus")
        walk.settled()
        opened = state()
        quick = opened["quick"]
        assert isinstance(quick, dict)
        still(opened, f"turn {turn}, opening the box,")
        walk.check(opened["focused"] is True, f"quick {turn}: the box did not take the focus: {opened}")
        walk.check(opened["inStream"] is False, f"quick {turn}: the reply in the stream opened as well: {opened}")
        walk.check(float(quick["top"]) >= -0.5 and float(quick["bottom"]) <= num(opened["height"]) + 0.5
                   and float(quick["right"]) <= num(opened["width"]) + 0.5,
                   f"quick {turn}: the box is out of the window: {quick} in {opened['width']}x{opened['height']}")
        if turn == 0:
            walk.shot("quick-reply")
        words = f"quick answer {turn}"
        page.fill("#quick-reply-text", words)
        sent = len(walk.api.replies)
        rows = int(num(opened["rows"]))
        walk.press("#quick-reply-send")
        walk.wait_for("() => document.getElementById('quick-reply').hidden", f"quick {turn}: Send did not close the box")
        walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length > {rows}",
                      f"quick {turn}: the reply never reached the list")
        walk.settled()
        posted = walk.posted_since(sent, f"quick {turn}")
        text = str(posted[0].get("text", "")) if posted else ""
        walk.check(len(posted) == 1 and posted[0].get("reply_to") == row_id and text.startswith("> ")
                   and text.endswith(f"\n\n{words}"), f"quick {turn}: what left the browser was {posted}")
        landed = state()
        still(landed, f"turn {turn}, sending or the reply arriving,")
    # An answer from the server, read at the next poll, which the page is asked for now.
    with walk.api.lock:
        answer = {**message(len(walk.api.messages)), "content": "An answer to the quick replies.", **PEER}
        walk.api.messages.append(answer)
    rows = int(num(state()["rows"]))
    page.evaluate("() => scheduleDiscordPoll(0)")
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length > {rows}",
                  "quick: the answer never arrived")
    walk.settled()
    after = state()
    still(after, "the answer arriving")
    # The owner, 2026-11-02: a tap anywhere else must never hide what was written. With words in the box,
    # a tap outside it puts them, under their quote, in the message's reply, open and shown under it.
    page.evaluate(SELECTION_JS, [row_id, 31, 70, True])
    walk.wait_for("() => !document.getElementById('selection-chip').hidden", "quick, put down: no chip under the words")
    walk.press("#selection-chip")
    walk.wait_for("() => !document.getElementById('quick-reply').hidden", "quick, put down: the chip opened no box")
    walk.settled()
    page.fill("#quick-reply-text", "half a thought")
    before = len(walk.api.replies)
    point: object = page.evaluate(OUTSIDE_JS, row_id)
    assert isinstance(point, dict)
    page.mouse.click(num(point["x"]), num(point["y"]))
    walk.wait_for("() => document.getElementById('quick-reply').hidden", "quick, put down: a tap outside left the box up")
    walk.wait_for("() => !document.getElementById('column-reply').hidden",
                  "quick, put down: a tap outside hid the draft: no reply open under the message")
    walk.wait_for(f"() => {{ const t = document.getElementById('reply-text').value; "
                  f"return t.startsWith('> ') && t.endsWith('\\n\\nhalf a thought') "
                  f"&& document.getElementById('reply-target-meta').textContent.endsWith('id {row_id}'); }}",
                  "quick, put down: the reply under the message does not hold the words")
    walk.settled()
    put: object = page.evaluate(PUT_DOWN_JS, row_id)
    assert isinstance(put, dict)
    written = str(put.get("text", ""))
    walk.check(written.startswith("> ") and written.endswith("\n\nhalf a thought"),
               f"quick, put down: the reply under the message holds {written!r}")
    walk.check(put.get("target") == row_id, f"quick, put down: the reply is under another message: {put}")
    box = put.get("box")
    walk.check(isinstance(box, dict) and float(box["top"]) >= num(put["areaTop"]) - 0.5
               and float(box["bottom"]) <= num(put["areaBottom"]) + 0.5,
               f"quick, put down: the reply's box is not on the screen: {put}")
    walk.check(isinstance(box, dict) and float(box["top"]) >= num(put["rowTop"]),
               f"quick, put down: the reply's box is not under its message: {put}")
    walk.check(len(walk.api.replies) == before, "quick, put down: the tap sent something")
    walk.shot("quick-put-down")
    walk.notes.append("three quick replies from the foot of the list, each from the chip under its words, posted "
                      "quoted with the list's scroll unchanged through opening, sending and two arrivals; a "
                      "fourth, written and tapped away from, open with its quote under the message")


def dock_reply_walk(walk: Walk) -> None:
    """`#1315 floating-reply-dock`. At a desk, from the foot of the list: q on selected words, a
    draft with its quote, and the dock icon at the floating box's lower-left — named for a screen
    reader and pointed at alike — turns it back into the inline reply under its message: the same
    draft, focused, the floating box gone, and Send from there posts it to the message."""
    page = walk.page
    row_id = message_id(COUNT - 1)
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                  "dock: the channel did not open")
    walk.settled()
    page.evaluate("() => { const area = document.getElementById('scroll-area'); area.scrollTop = area.scrollHeight; }")
    walk.settled()
    page.evaluate(SELECTION_JS, [row_id, 31, 70, True])
    walk.wait_for("() => !document.getElementById('selection-chip').hidden", "dock: no chip under the words")
    page.keyboard.press("q")
    walk.wait_for("() => !document.getElementById('quick-reply').hidden", "dock: q opened no floating box")
    walk.wait_for("() => document.activeElement === document.getElementById('quick-reply-text')",
                  "dock: the floating box did not take the focus")
    walk.settled()
    dock: object = page.evaluate("""() => {
      const dock = document.getElementById('quick-reply-dock');
      const box = document.getElementById('quick-reply').getBoundingClientRect();
      const r = dock.getBoundingClientRect();
      return {label: dock.getAttribute('aria-label'), title: dock.getAttribute('title'),
        left: r.left, boxLeft: box.left,
        cancelLeft: document.getElementById('quick-reply-cancel').getBoundingClientRect().left};
    }""")
    assert isinstance(dock, dict)
    walk.check(dock.get("label") == "Dock this reply under its message"
               and dock.get("title") == "Dock this reply under its message",
               f"dock: the icon is unnamed: {dock}")
    walk.check(abs(float(dock["left"]) - float(dock["boxLeft"])) <= 24
               and float(dock["left"]) < float(dock["cancelLeft"]),
               f"dock: the icon is not at the box's lower-left: {dock}")
    page.fill("#quick-reply-text", "docked thought")
    walk.press("#quick-reply-dock")
    walk.wait_for("() => document.getElementById('quick-reply').hidden", "dock: the floating box stayed up")
    walk.wait_for("() => !document.getElementById('column-reply').hidden",
                  "dock: no reply open under the message")
    walk.wait_for("() => document.activeElement === document.getElementById('reply-text')",
                  "dock: the focus did not stay with the draft")
    walk.settled()
    docked: object = page.evaluate(PUT_DOWN_JS, row_id)
    assert isinstance(docked, dict)
    docked_text = str(docked.get("text", ""))
    walk.check(docked_text.startswith("> ") and docked_text.endswith("\n\ndocked thought"),
               f"dock: the reply under the message holds {docked_text!r}")
    walk.check(docked.get("target") == row_id, f"dock: the reply is under another message: {docked}")
    dock_box = docked.get("box")
    walk.check(isinstance(dock_box, dict) and float(dock_box["top"]) >= num(docked["areaTop"]) - 0.5
               and float(dock_box["bottom"]) <= num(docked["areaBottom"]) + 0.5,
               f"dock: the reply's box is not on the screen: {docked}")
    walk.check(isinstance(dock_box, dict) and float(dock_box["top"]) >= num(docked["rowTop"]),
               f"dock: the reply's box is not under its message: {docked}")
    walk.shot("dock-reply")
    sent = len(walk.api.replies)
    walk.press("#reply-send")
    walk.wait_for("() => document.getElementById('column-reply').hidden",
                  "dock: Send did not put the docked reply away")
    posted = walk.posted_since(sent, "dock")
    walk.check(len(posted) == 1 and posted[0].get("reply_to") == row_id
               and str(posted[0].get("text", "")).endswith("\n\ndocked thought"),
               f"dock: what left the browser was {posted}")
    walk.notes.append("q and a quoted draft, docked by the icon at the floating box's lower-left "
                      "into the focused reply under its message, and sent from there")


def docked_cancel_putdown_walk(walk: Walk) -> None:
    """`#1402 docked-cancel-putdown`. The tall folded message in the middle of the list: a floating
    reply docked under it, discarded with Cancel, then another floating reply on the same words
    put down by a tap outside it. The put-down's reply is open under its message and in view:
    the tap that puts it down is the put-down's own, and does not also unfold the tall row and
    carry the box below the list's foot with it."""
    page = walk.page
    row_id = message_id(TALL)
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                  "docked-cancel: the channel did not open")
    walk.settled()
    walk.place(TALL, 200)
    page.evaluate(SELECTION_JS, [row_id, 4, 20, True])
    walk.wait_for("() => !document.getElementById('selection-chip').hidden",
                  "docked-cancel: no chip under the words")
    if walk.touch:
        walk.press("#selection-chip")
    else:
        page.keyboard.press("q")
    walk.wait_for("() => !document.getElementById('quick-reply').hidden",
                  "docked-cancel: no floating box")
    walk.settled()
    page.fill("#quick-reply-text", "docked thought")
    walk.press("#quick-reply-dock")
    walk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "docked-cancel: the floating box stayed up")
    walk.wait_for("() => !document.getElementById('column-reply').hidden",
                  "docked-cancel: no reply open under the message")
    walk.settled()
    docked: object = page.evaluate(PUT_DOWN_JS, row_id)
    assert isinstance(docked, dict)
    dock_box = docked.get("box")
    walk.check(isinstance(dock_box, dict) and float(dock_box["top"]) >= num(docked["areaTop"]) - 0.5
               and float(dock_box["bottom"]) <= num(docked["areaBottom"]) + 0.5,
               f"docked-cancel: the docked reply's box is not on the screen: {docked}")
    walk.press("#reply-cancel")
    walk.wait_for("() => !document.getElementById('reply-discard').hidden",
                  "docked-cancel: Cancel asked nothing about the draft")
    walk.press("#reply-discard-yes")
    walk.wait_for(CLOSED, "docked-cancel: discarding did not put the docked reply away")
    walk.settled()
    page.evaluate(SELECTION_JS, [row_id, 4, 20, True])
    walk.wait_for("() => !document.getElementById('selection-chip').hidden",
                  "docked-cancel, put down: no chip under the words")
    walk.press("#selection-chip")
    walk.wait_for("() => !document.getElementById('quick-reply').hidden",
                  "docked-cancel, put down: the chip opened no box")
    walk.settled()
    page.fill("#quick-reply-text", "second thought")
    before = len(walk.api.replies)
    point: object = page.evaluate(OUTSIDE_JS, row_id)
    assert isinstance(point, dict)
    if walk.touch:
        page.touchscreen.tap(num(point["x"]), num(point["y"]))
    else:
        page.mouse.click(num(point["x"]), num(point["y"]))
    walk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "docked-cancel, put down: a tap outside left the box up")
    walk.wait_for("() => !document.getElementById('column-reply').hidden",
                  "docked-cancel, put down: a tap outside hid the draft: no reply open under the message")
    walk.wait_for(f"() => {{ const t = document.getElementById('reply-text').value; "
                  f"return t.startsWith('> ') && t.endsWith('\\n\\nsecond thought') "
                  f"&& document.getElementById('reply-target-meta').textContent.endsWith('id {row_id}'); }}",
                  "docked-cancel, put down: the reply under the message does not hold the words")
    walk.settled()
    put: object = page.evaluate(PUT_DOWN_JS, row_id)
    assert isinstance(put, dict)
    box = put.get("box")
    walk.check(isinstance(box, dict) and float(box["top"]) >= num(put["areaTop"]) - 0.5
               and float(box["bottom"]) <= num(put["areaBottom"]) + 0.5,
               f"docked-cancel, put down: the reply's box is not on the screen: {put}")
    walk.check(isinstance(box, dict) and float(box["top"]) >= num(put["rowTop"]),
               f"docked-cancel, put down: the reply's box is not under its message: {put}")
    walk.check(len(walk.api.replies) == before, "docked-cancel, put down: the tap sent something")
    walk.shot("docked-cancel-put-down")
    walk.notes.append("a floating reply docked under the tall folded message and discarded with "
                      "Cancel; a later one, tapped away from, open with its words under the "
                      "message and in view")


# `#819 voice-page-quoted-reply-and-draft-chip`: what the Draft chip says, what is focused, and its words.
DRAFT_JS = """() => {
  const chip = document.getElementById('draft-chip');
  const focused = document.activeElement;
  const quick = document.getElementById('quick-reply');
  return {
    chip: chip.hidden || !chip.getClientRects().length ? null : document.getElementById('draft-chip-label').textContent,
    focused: focused ? focused.id : null,
    value: focused && 'value' in focused ? focused.value : null,
    quick: !quick.hidden,
    reply: !document.getElementById('column-reply').hidden,
  };
}"""


def drafts_walk(walk: Walk) -> None:
    """`#819 voice-page-quoted-reply-and-draft-chip`. A draft in each place a reply is written: the box at the
    channel's foot, a reply under its message, a quick reply closed by Esc. The Draft chip counts the ones whose
    box is off screen (`#846 draft-chip-honest`: never the box at the foot while it is drawn); after a reload it
    still does; and each draft opens focused, with its words: the reply, the quick reply, the box (off screen
    while the reply stands in its place), and the reply again. With more than one draft offered the chip opens
    the Drafts list (`#2884 vibe-talk-scheduled-send-and-drafts-list`) and the draft is its row; with one, the
    chip opens it at once."""
    page = walk.page

    def state() -> Json:
        found: object = page.evaluate(DRAFT_JS)
        assert isinstance(found, dict)
        return {str(key): value for key, value in found.items()}

    def open_channel() -> None:
        page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
        if page.evaluate("() => document.getElementById('discord-log').closest('[hidden]') !== null"):
            browser_waits.cycle_view(page)
        walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                      "drafts: the channel did not open")
        walk.settled()

    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    open_channel()
    walk.check(state()["chip"] is None, f"drafts: a chip with no draft: {state()}")
    # The box at the channel's foot.
    page.click("#channel-compose-text")
    page.keyboard.type("composer draft")
    walk.settled()
    walk.check(state()["chip"] is None, f"drafts: a chip for the draft in the box on screen: {state()}")
    page.evaluate("() => document.activeElement && document.activeElement.blur()")
    # A quick reply, closed by Esc with words in it.
    quick_row = message_id(COUNT - 2)
    page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{quick_row}']\").scrollIntoView({{block: 'center'}})")
    walk.settled()
    page.evaluate(SELECTION_JS, [quick_row, 4, 20, True])
    walk.wait_for("() => !document.getElementById('selection-chip').hidden", "drafts: no Quoted reply chip")
    walk.press("#selection-chip")
    walk.wait_for("() => !document.getElementById('quick-reply').hidden", "drafts: the chip opened no quick reply")
    page.keyboard.type("quick draft")
    page.keyboard.press("Escape")
    walk.wait_for("() => document.getElementById('quick-reply').hidden", "drafts: Esc left the quick reply up")
    walk.wait_for("() => !document.getElementById('draft-chip').hidden"
                  " && document.getElementById('draft-chip-label').textContent === 'Draft'",
                  "drafts: the chip did not count the quick reply's draft alone")
    # A reply under its message, put away: Cancel asks to discard it, and Esc on the question keeps it.
    reply_row = message_id(30)
    walk.place(30, page.viewport_size["height"] * 0.3 if page.viewport_size else 200)
    walk.press(f"#discord-log > li[data-id='{reply_row}'] .reply-button")
    walk.wait_for(OPEN, "drafts: Reply did not open")
    page.keyboard.type("reply draft")
    walk.press("#reply-cancel")
    walk.wait_for("() => !document.getElementById('reply-discard').hidden", "drafts: Cancel on words did not ask")
    page.keyboard.press("Escape")
    walk.wait_for(CLOSED, "drafts: Esc on the question did not put the reply away")
    walk.wait_for("() => document.getElementById('draft-chip-label').textContent === 'Drafts (2)'",
                  "drafts: the chip did not count the reply's draft")
    walk.shot("drafts-chip")
    # A reload: every draft is still found.
    page.reload(wait_until="load")
    open_channel()
    walk.wait_for("() => document.getElementById('draft-chip-label').textContent === 'Drafts (2)'"
                  " && !document.getElementById('draft-chip').hidden",
                  f"drafts: after a reload the chip says {state()['chip']!r}")
    # Each draft in turn, opened and focused with its words: through the list where it opens.
    expected = (("reply-text", "reply draft"), ("quick-reply-text", "quick draft"),
                ("channel-compose-text", "composer draft"), ("reply-text", "reply draft"))
    listed = 0
    for turn, (box, words) in enumerate(expected):
        walk.press("#draft-chip")
        walk.wait_for("() => !document.getElementById('drafts-list').hidden"
                      " || (document.activeElement && document.activeElement.id.endsWith('-text'))",
                      f"drafts, tap {turn + 1}: the chip opened neither the list nor a draft: {state()}")
        if page.evaluate("() => !document.getElementById('drafts-list').hidden"):
            listed += 1
            if listed == 1:
                walk.shot("drafts-list")
            # A box may hold more than the typed words (a quote above them): the row whose words hold them.
            walk.press(f"#drafts-list-rows .drafts-list-open:has(.drafts-list-words:has-text({json.dumps(words)}))")
            walk.wait_for("() => document.getElementById('drafts-list').hidden",
                          f"drafts, tap {turn + 1}: the row left the list up")
        walk.wait_for(f"() => document.activeElement && document.activeElement.id === '{box}'",
                      f"drafts, tap {turn + 1}: #{box} did not take the focus: {state()}")
        walk.wait_for(f"() => document.getElementById('{box}').value.endsWith({json.dumps(words)})",
                      f"drafts, tap {turn + 1}: #{box} does not hold its draft")
        walk.settled()
        now = state()
        walk.check(str(now["value"]).endswith(words), f"drafts, tap {turn + 1}: #{box} holds {now['value']!r}")
        if box == "quick-reply-text":
            walk.check(now["quick"] is True, f"drafts, tap {turn + 1}: the quick reply is not open: {now}")
            walk.shot("drafts-quick")
            # Left open: the next tap on the chip puts it away as its draft, not as a tap elsewhere would.
        elif box == "reply-text":
            walk.check(now["reply"] is True, f"drafts, tap {turn + 1}: the reply is not open: {now}")
        else:
            page.evaluate("() => document.activeElement && document.activeElement.blur()")
    walk.check(listed >= 1, "drafts: two drafts offered never opened the Drafts list")
    # The reply open, the quick reply's draft and the box's, which the reply stands in place of, are off screen.
    walk.check(state()["chip"] == "Drafts (2)", f"drafts: after the round the chip says {state()['chip']!r}")
    # Scrolled off screen, the open reply's draft is offered too; scrolled back, it is not.
    page.evaluate("() => document.activeElement && document.activeElement.blur()")
    page.evaluate("() => { const area = document.getElementById('scroll-area'); area.scrollTop = 0; }")
    walk.wait_for("() => document.getElementById('draft-chip-label').textContent === 'Drafts (3)'",
                  f"drafts: the reply scrolled off screen is not offered: {state()}")
    # Put down while off screen, then opened again by its Reply in sight; scrolled off again, it is offered
    # again (the scroll's own record of where the reply was is kept by every drawing of the chip).
    page.focus("#reply-text")
    page.keyboard.press("Escape")
    page.keyboard.press("Escape")
    walk.wait_for(CLOSED, f"drafts: Esc did not put the reply off screen down: {state()}")
    walk.place(30, page.viewport_size["height"] * 0.3 if page.viewport_size else 200)
    walk.press(f"#discord-log > li[data-id='{reply_row}'] .reply-button")
    walk.wait_for(OPEN, "drafts: Reply did not open again")
    walk.wait_for("() => document.getElementById('draft-chip-label').textContent === 'Drafts (2)'",
                  f"drafts: the reply opened in sight is offered: {state()}")
    page.evaluate("() => document.activeElement && document.activeElement.blur()")
    page.evaluate("() => { const area = document.getElementById('scroll-area'); area.scrollTop = 0; }")
    walk.wait_for("() => document.getElementById('draft-chip-label').textContent === 'Drafts (3)'",
                  f"drafts: the reply scrolled off a second time is not offered: {state()}")
    page.evaluate("() => document.getElementById('reply-text').scrollIntoView({block: 'center'})")
    walk.wait_for("() => document.getElementById('draft-chip-label').textContent === 'Drafts (2)'",
                  f"drafts: the reply scrolled back on screen is still offered: {state()}")
    # #3214: trash one entry right from the menu; it stays open, others intact.
    walk.press("#draft-chip")
    walk.wait_for("() => !document.getElementById('drafts-list').hidden", "drafts: list did not open for trash")
    trash = "#drafts-list-rows .drafts-list-row:has(.drafts-list-words:has-text(\"quick draft\")) .drafts-list-trash"
    walk.check(page.locator(trash).count() == 1, "drafts: no trashcan on the quick row")
    trash_box = page.locator(trash).bounding_box()
    walk.check(trash_box is not None and trash_box["width"] >= 44 and trash_box["height"] >= 44, f"drafts: trash target {trash_box}")
    walk.press(trash)
    walk.wait_for("() => !document.getElementById('drafts-list').hidden && document.querySelectorAll('#drafts-list-rows .drafts-list-row').length === 1",
                  "drafts: trash closed the menu or left both rows")
    walk.check("quick draft" not in page.evaluate("() => document.getElementById('drafts-list-rows').textContent"),
               "drafts: trashed words still listed")
    page.reload(wait_until="load")
    open_channel()
    walk.check("quick draft" not in str(page.evaluate("() => JSON.stringify(localStorage)")),
               "drafts: trashed draft back after reload")
    walk.notes.append("a draft in the box (not counted while the box is drawn), a quick reply and a reply raised the "
                      "Draft chip, which still counted the two off screen after a reload; with two offered it opened "
                      "the Drafts list (#2884), each draft opened from its row focused with its words (the quick "
                      "reply left open put away by the next tap, kept; the box's while the reply stood in its place)")


def triple_click_case(walk: Walk, list_box: dict[str, float]) -> None:
    """A triple-click on a message of one paragraph, at a desk: Quote reply, and the paragraph quoted.

    Chromium selects the paragraph and the break after it, and ends the range at the very start of the
    next row, so the range's common ancestor is the list, as it is for a selection across two rows.
    Nothing of the next row is selected, and the page takes the range as the message's.
    """
    page = walk.page
    single = 27
    row_id = message_id(single)
    walk.place(single, list_box["top"] + list_box["height"] * 0.4)
    word: object = page.evaluate(SELECTION_JS, [row_id, 0, 7, False])
    assert isinstance(word, dict)
    page.mouse.click(float(word["left"]) + 3, (float(word["top"]) + float(word["bottom"])) / 2, click_count=3)
    walk.wait_for(f"() => document.querySelector(\"#discord-log > li[data-id='{row_id}'] .reply-button\")"
                  ".textContent === 'Quote reply'", "triple-click: the paragraph selected did not make Reply Quote reply")
    walk.settled()
    selected: object = page.evaluate("() => String(getSelection())")
    walk.check(str(selected).strip() == f"Message {single}: checked.", f"triple-click: the engine selected {selected!r}")
    ended: object = page.evaluate(RANGE_END_JS)
    walk.check(isinstance(ended, dict), "triple-click: nothing is selected")
    assert isinstance(ended, dict)
    next_row = page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{message_id(single + 1)}'] .reply-button\").textContent")
    walk.check(next_row == "Reply", f"triple-click: the next message's Reply reads {next_row!r}")
    expected = quote_text(str(selected))
    walk.press(f"#discord-log > li[data-id='{row_id}'] .reply-button")
    walk.wait_for(OPEN, "triple-click: Quote reply did not open the reply")
    walk.wait_for(f"() => document.getElementById('reply-text').value === {json.dumps(expected)}",
                  f"triple-click: the box does not hold {expected!r}")
    opened: object = page.evaluate(STATE_JS, row_id)
    assert isinstance(opened, dict)
    walk.check(opened["value"] == expected == f"> Message {single}: checked.\n\n",
               f"triple-click: the box holds {opened['value']!r}, not {expected!r}")
    walk.press("#reply-cancel")
    walk.wait_for(CLOSED, "triple-click: Cancel did not put the box away")
    walk.settled()
    where = "the next row" if ended["row"] != row_id else "its own row, outside the words" if not ended["inBody"] else "its words"
    walk.notes.append(f"a triple-click's paragraph, its range ending in {where}, was offered and quoted")


# `#267 quote-reply`, at phone widths: each row's Reply made Quote reply by a selection in its words,
# and what that moved. The row's height, its words' top in it and Reply's width, before and after.
LAYOUT_JS = """async () => {
  const frame = () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)));
  const until = async (ok) => { for (let tries = 0; tries < 20 && !ok(); tries += 1) await frame(); return ok(); };
  const out = [];
  for (const row of document.querySelectorAll('#discord-log > li[data-id]')) {
    const body = row.querySelector('.body');
    const reply = row.querySelector('.reply-button');
    if (!body || !reply || !row.getClientRects().length) continue;
    const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
    let text = walker.nextNode();
    while (text && !text.data.trim()) text = walker.nextNode();
    if (!text) continue;
    const at = () => {
      const box = row.getBoundingClientRect();
      return {height: box.height, bodyTop: body.getBoundingClientRect().top - box.top,
              width: reply.getBoundingClientRect().width};
    };
    const before = at();
    getSelection().setBaseAndExtent(text, 0, text, Math.min(text.data.length, 7));
    const lit = await until(() => reply.hasAttribute('data-quote'));
    const after = at();
    const author = row.querySelector('.msg-author');
    out.push({id: row.dataset.id, lit, label: reply.textContent, quote: reply.getAttribute('data-quote'),
              author: author && !author.hidden ? author.textContent : '', clipped: reply.scrollWidth > reply.clientWidth + 0.5,
              before, after});
    getSelection().removeAllRanges();
    await until(() => !reply.hasAttribute('data-quote'));
  }
  return out;
}"""

# Longer names than the walk's own, as bots and people have, for `quote_layout_walk`.
LONG_PEER = {"author": "integration-coordinator", "author_id": "1000000000000000009", "author_is_bot": False}
LONG_BOT = {"author": "release-watcher-on-call", "author_id": "1000000000000000010", "author_is_bot": True}
# The long-named messages answered twice each, so that their Reply counts: "Reply (2)".
ANSWERED_TWICE = (5, 6, 9, 10, 13)


def layout_messages() -> list[Json]:
    """The walk's channel with long author names, a person's and a bot's, and replies counted on them."""
    held = [message(index) for index in range(COUNT)]
    for index, kept in enumerate(held):
        if index % 4 == 1:
            kept.update(LONG_PEER)
        elif index % 4 == 2:
            kept.update(LONG_BOT)
    for target in ANSWERED_TWICE:
        for turn in range(2):
            answer = message(len(held))
            answer.update(content=f"Reply {turn + 1} to message {target}.", reply_to=message_id(target))
            held.append(answer)
    return held


def quote_layout_walk(walk: Walk) -> None:
    """Quote reply moves nothing on a phone, at 393 and 360 wide, on rows with long names and counts.

    Every row's words are selected in turn, as a long press leaves them, and its height and its
    words' top in it are measured before and after Reply becomes Quote reply: the same, to half a
    pixel. Where the header line has room, "Quote reply"; where it does not, "Quote" at Reply's width,
    its words inside the button. Both are seen at 360.
    """
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length >= {COUNT}",
                  "the channel did not open")
    walk.settled()
    long_peer = f"{LONG_PEER['author']}"
    for width, height in ((393, 852), (360, 780)):
        page.set_viewport_size({"width": width, "height": height})
        walk.settled()
        found: object = page.evaluate(LAYOUT_JS)
        walk.check(isinstance(found, list) and len(found) >= COUNT, f"layout {width}: rows measured: {found!r}")
        assert isinstance(found, list)
        rows = [row for row in found if isinstance(row, dict)]
        for row in rows:
            before, after = row["before"], row["after"]
            walk.check(row["lit"] is True and str(row["label"]).startswith("Quote") and row["quote"] in ("true", "short"),
                       f"layout {width}: a selection in {row['id']} did not make its Reply Quote reply: {row}")
            walk.check(abs(after["height"] - before["height"]) <= 0.5 and abs(after["bodyTop"] - before["bodyTop"]) <= 0.5,
                       f"layout {width}: Quote reply moved the words of {row['id']} ({row['author']!r}, {row['label']!r}): "
                       f"{before} -> {after}")
            walk.check(row["clipped"] is False, f"layout {width}: {row['label']!r} is cut off in its button: {row}")
            # Quote takes Reply's width, where Reply was drawn; a collapsed row in a narrow list draws no
            # Reply until words are selected (`#377`), and its Quote takes its own width, the header line
            # unmoved (`#729 vt-older-message-dates` left a dated time less room for Quote reply).
            if row["quote"] == "short" and before["width"] > 0:
                walk.check(abs(after["width"] - before["width"]) <= 0.5,
                           f"layout {width}: Quote is not as wide as Reply was: {row}")
        counted_peer = [row for row in rows if row["author"] == long_peer and "(" in str(row["label"])]
        walk.check(bool(counted_peer), f"layout {width}: no row of {long_peer!r} with a count was measured")
        short = sum(1 for row in rows if row["quote"] == "short")
        full = sum(1 for row in rows if row["quote"] == "true")
        if width == 360:
            walk.check(short > 0 and full > 0, f"layout 360: not both labels were seen: {full} full, {short} short")
            target = next(row for row in counted_peer)
            page.evaluate("""(id) => { const row = [...document.querySelectorAll('#discord-log > li[data-id]')]
                .find((li) => li.dataset.id === id); row.scrollIntoView({block: 'center'});
                const walker = document.createTreeWalker(row.querySelector('.body'), NodeFilter.SHOW_TEXT);
                const text = walker.nextNode(); getSelection().setBaseAndExtent(text, 0, text, 7); }""", target["id"])
            walk.settled()
            walk.shot("quote-layout-360")
            page.evaluate("() => getSelection().removeAllRanges()")
        walk.notes.append(f"at {width} wide Quote reply moved no row of {len(rows)} ({full} read Quote reply, "
                          f"{short} Quote at Reply's width; {len(counted_peer)} of {long_peer} with a count)")


def threaded_messages() -> list[Json]:
    """The post-to-main walk's channel: one answered thread among main messages (`#1052`)."""
    held = [message(index) for index in range(12)]
    root = {"id": thread_of(message_id(8)), "root_message_id": message_id(8),
            "is_root": True, "reply_count": 1, "reply_count_exact": True}
    held[8]["thread"] = root
    held[9]["content"] = "Message 9, an answer inside the thread, with a point worth promoting."
    held[9]["thread"] = {**root, "is_root": False}
    return held


def post_to_main_walk(walk: Walk) -> None:
    """`#1052 post-to-main`: Reply on the in-thread message offers Post to main left of
    Send/Cancel, unticked; ticked, Send posts a new top-level root answering it, whose reply
    arrow lands on the quoted message in its thread."""
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    count = len(walk.api.messages)
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {count}",
                  "post-to-main: the channel did not open")
    walk.settled()
    target = message_id(9)
    walk.page.evaluate("(selector) => document.querySelector(selector).click()",
                       f"#discord-log > li[data-id='{target}'] .reply-button")
    walk.wait_for(OPEN, "post-to-main: Reply did not open the box in the list")
    walk.wait_for("() => !document.getElementById('reply-to-main-row').hidden",
                  "post-to-main: no Post to main choice on a thread reply")
    walk.settled()
    walk.check(page.evaluate("() => !document.getElementById('reply-to-main-row').hidden"),
               "post-to-main: no Post to main choice on a thread reply")
    walk.check(page.evaluate("() => document.getElementById('reply-to-main').checked") is False,
               "post-to-main: the box was ticked before anyone ticked it")
    boxes: object = page.evaluate("""() => {
      const box = (id) => { const r = document.getElementById(id).getBoundingClientRect();
        return {left: r.left, right: r.right, top: r.top, bottom: r.bottom}; };
      return {choice: box('reply-to-main-row'), cancel: box('reply-cancel'), send: box('reply-send'),
        width: window.innerWidth};
    }""")
    assert isinstance(boxes, dict)
    walk.check(float(boxes["choice"]["right"]) <= float(boxes["cancel"]["left"]) + 1,
               f"post-to-main: the choice is not left of Cancel: {boxes}")
    walk.check(float(boxes["choice"]["left"]) >= 0 and float(boxes["send"]["right"]) <= float(boxes["width"]) + 0.5,
               f"post-to-main: the actions run off the window: {boxes}")
    walk.press("#reply-to-main-row")
    walk.wait_for("() => document.getElementById('reply-to-main').checked",
                  "post-to-main: a press did not tick the box")
    walk.check("main channel as a new thread" in str(page.evaluate(
        "() => document.getElementById('reply-destination').textContent")),
        "post-to-main: ticked, the note does not say where it goes")
    walk.shot("post-to-main")
    page.fill("#reply-text", "promoted point, from the browser check")
    sent = len(walk.api.replies)
    rows = int(num(page.evaluate(
        "() => document.querySelectorAll('#discord-log > li[data-id]').length")))
    walk.press("#reply-send")
    walk.wait_for(CLOSED, "post-to-main: Send did not put the box away")
    posted = walk.posted_since(sent, "post-to-main")
    walk.check(len(posted) == 1 and posted[0].get("post_to_main") is True
               and posted[0].get("reply_to") == target and "thread_id" not in posted[0],
               f"post-to-main: what left the browser was {posted}")
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length > {rows}",
                  "post-to-main: the new root never reached the list")
    new_id = message_id(count)
    walk.wait_for(f"() => {{ const row = [...document.querySelectorAll('#discord-log > li[data-id]')].find((li) => li.dataset.id === '{new_id}'); "
                  f"return row && row.dataset.replyTo === '{target}' && Boolean(row.querySelector('.reply-jump')); }}",
                  "post-to-main: the new root carries no reply arrow to the quoted message")
    walk.settled()
    arrow: object = page.evaluate("""(id) => {
      const row = [...document.querySelectorAll('#discord-log > li[data-id]')]
        .find((li) => li.dataset.id === id);
      return row ? {replyTo: row.dataset.replyTo || null, arrow: Boolean(row.querySelector('.reply-jump'))} : null;
    }""", new_id)
    walk.check(isinstance(arrow, dict) and arrow.get("replyTo") == target and arrow.get("arrow") is True,
               f"post-to-main: the new root carries no reply arrow to the quoted message: {arrow}")
    page.locator(f"#discord-log > li[data-id='{new_id}'] .reply-jump").first.click()
    walk.wait_for(f"() => document.querySelector('#discord-log > li[data-id=\"{target}\"]')"
                  ".getAttribute('data-landed') === 'true'",
                  "post-to-main: the arrow did not land on the quoted message")
    # `#624 voice-page-modularity` (step 17 move 4): reopening Reply on the same message after
    # the ticked send offers the choice again, unticked — the tick is chosen each time.
    walk.page.evaluate("(selector) => document.querySelector(selector).click()",
                       f"#discord-log > li[data-id='{target}'] .reply-button")
    walk.wait_for(OPEN, "post-to-main: Reply did not reopen after the ticked send")
    walk.wait_for("() => !document.getElementById('reply-to-main-row').hidden",
                  "post-to-main: the choice is not offered again on reopening")
    walk.settled()
    walk.check(page.evaluate("() => !document.getElementById('reply-to-main-row').hidden"),
               "post-to-main: the choice is not offered again on reopening")
    walk.check(page.evaluate("() => document.getElementById('reply-to-main').checked") is False,
               "post-to-main: the tick came back ticked from the last send")
    walk.press("#reply-cancel")
    walk.wait_for(CLOSED, "post-to-main: Cancel did not put the reopened box away")
    # `#1315 floating-reply-dock`: the same tick in the floating box, docked, stays ticked in the
    # stream, the draft and its quote with it, and Send honours it from there.
    page.evaluate(SELECTION_JS, [target, 4, 20, True])
    walk.wait_for("() => !document.getElementById('selection-chip').hidden",
                  "post-to-main, dock: no chip under the words")
    page.keyboard.press("q")
    walk.wait_for("() => !document.getElementById('quick-reply').hidden",
                  "post-to-main, dock: q opened no floating box")
    walk.wait_for("() => !document.getElementById('quick-reply-to-main-row').hidden",
                  "post-to-main, dock: no Post to main choice in the floating box")
    walk.press("#quick-reply-to-main-row")
    walk.wait_for("() => document.getElementById('quick-reply-to-main').checked",
                  "post-to-main, dock: a press did not tick the floating box")
    page.fill("#quick-reply-text", "docked to main")
    walk.press("#quick-reply-dock")
    walk.wait_for("() => document.getElementById('quick-reply').hidden",
                  "post-to-main, dock: the floating box stayed up")
    walk.wait_for("() => !document.getElementById('column-reply').hidden",
                  "post-to-main, dock: no reply open under the message")
    walk.wait_for("() => document.getElementById('reply-to-main').checked",
                  "post-to-main, dock: the tick did not survive docking")
    walk.wait_for("() => document.activeElement === document.getElementById('reply-text')",
                  "post-to-main, dock: the focus did not stay with the draft")
    walk.settled()
    docked_text = str(page.evaluate("() => document.getElementById('reply-text').value"))
    walk.check(docked_text.startswith("> ") and docked_text.endswith("\n\ndocked to main"),
               f"post-to-main, dock: the reply under the message holds {docked_text!r}")
    sent = len(walk.api.replies)
    walk.press("#reply-send")
    walk.wait_for(CLOSED, "post-to-main, dock: Send did not put the box away")
    posted = walk.posted_since(sent, "post-to-main, dock")
    walk.check(len(posted) == 1 and posted[0].get("post_to_main") is True
               and posted[0].get("reply_to") == target and "thread_id" not in posted[0],
               f"post-to-main, dock: what left the browser was {posted}")
    walk.notes.append("Post to main ticked left of Send/Cancel; the send landed top-level "
                      "answering the in-thread message, and its arrow lands on it; "
                      "reopened, the tick is unticked again")


def light_walk(walk: Walk) -> None:
    """The light scheme: the tint is there too, and differs from the page; a picture of it."""
    page = walk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781: a returning reader, a refusal, or a saved choice)
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    # `#1781`: sign-in lands on the channel already.
    walk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {COUNT}",
                  "the channel did not open")
    walk.settled()
    list_box = walk.measure(30).box("list")
    reply_case(walk, 30, list_box["top"] + list_box["height"] * 0.4, "middle", 100)


def serve(api: FakeApi, web_root: Path) -> tuple[ThreadingHTTPServer, threading.Thread, str]:
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, web_root))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread, f"http://127.0.0.1:{server.server_port}/"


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
        default=WEB_ROOT,
        help=f"directory holding the page to serve (default: the checked-out {WEB_ROOT})",
    )
    parser.add_argument(
        "--screenshots",
        type=Path,
        help="directory to write a PNG of the reply screen for each case into (default: none are kept)",
    )
    return parser.parse_args()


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
    web_root = page_sources.served(args.web_root)
    # (label, width, height, a phone, the scheme)
    runs: tuple[tuple[str, int, int, bool, Scheme], ...] = (
        ("1280x800-dark", 1280, 800, False, "dark"),
        ("412x915-dark", 412, 915, True, "dark"),
        ("1280x800-light", 1280, 800, False, "light"),
        ("412x915-light", 412, 915, True, "light"),
        # `#185 reply-new-thread`, on a channel whose messages each head a thread nobody has answered.
        ("1280x800-new-thread", 1280, 800, False, "dark"),
        ("412x915-new-thread", 412, 915, True, "dark"),
        # `#267 quote-reply`, on long names and reply counts, at 393 and then 360 wide.
        ("393x852-quote-layout", 393, 852, True, "dark"),
        # `#727 vt-selection-quick-reply`, quoting sentences of a long last message from the list's foot.
        ("1280x800-quick-reply", 1280, 800, False, "dark"),
        ("412x915-quick-reply", 412, 915, True, "dark"),
        # `#819 voice-page-quoted-reply-and-draft-chip`, a draft in each place, found again by the Draft chip.
        ("1280x800-drafts", 1280, 800, False, "dark"),
        ("412x915-drafts", 412, 915, True, "dark"),
        # `#1052 post-to-main`, on a channel holding one answered thread.
        ("1280x800-post-to-main", 1280, 800, False, "dark"),
        # `#1315 floating-reply-dock`, on the quick replies' channel, at a desk.
        ("1280x800-dock-reply", 1280, 800, False, "dark"),
        # `#1402 docked-cancel-putdown`, on the quick replies' channel, at a desk and on a phone.
        ("1280x800-docked-cancel", 1280, 800, False, "dark"),
        ("412x915-docked-cancel", 412, 915, True, "dark"),
    )
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, phone, scheme in runs:
            api = (FakeApi(messages=layout_messages()) if label.endswith("quote-layout")
                   else FakeApi(messages=quick_messages(), reply_author=OWNER) if label.endswith(("quick-reply", "drafts", "dock-reply", "docked-cancel"))
                   else FakeApi(messages=threaded_messages()) if label.endswith("post-to-main")
                   else FakeApi(empty_threads=label.endswith("new-thread")))
            server, thread, url = serve(api, web_root)
            try:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-reply-") as profile:
                    if phone:
                        context = playwright.chromium.launch_persistent_context(
                            profile, headless=True, executable_path=args.browser_executable,
                            viewport={"width": width, "height": height}, color_scheme=scheme,
                            user_agent=("Mozilla/5.0 (Linux; Android 15; Pixel 7) AppleWebKit/537.36 "
                                        "(KHTML, like Gecko) Chrome/151.0.0.0 Mobile Safari/537.36"),
                            device_scale_factor=2.625, is_mobile=True, has_touch=True,
                        )
                        browser_waits.hot_host_timeouts(context)
                    else:
                        context = playwright.chromium.launch_persistent_context(
                            profile, headless=True, executable_path=args.browser_executable,
                            viewport={"width": width, "height": height}, color_scheme=scheme,
                        )
                        browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.goto(url, wait_until="load")
                    walk = Walk(page, api, phone, label, args.screenshots)
                    if label.endswith("quote-layout"):
                        quote_layout_walk(walk)
                    elif label.endswith("quick-reply"):
                        quick_reply_walk(walk)
                    elif label.endswith("drafts"):
                        drafts_walk(walk)
                    elif label.endswith("post-to-main"):
                        post_to_main_walk(walk)
                    elif label.endswith("dock-reply"):
                        dock_reply_walk(walk)
                    elif label.endswith("docked-cancel"):
                        docked_cancel_putdown_walk(walk)
                    elif api.empty_threads:
                        new_thread_walk(walk)
                    elif scheme == "dark":
                        continuity_walk(walk, (100, 80, 130))
                        # Back at the reader's own size for the rest: a phone turned and back, a
                        # desk window made shorter, narrower and as it was.
                        page.evaluate("() => { const s = document.getElementById('msg-scale'); s.value = '100'; "
                                      "s.dispatchEvent(new Event('input', {bubbles: true})); }")
                        walk.settled()
                        turns = (((height, width), (width, height)) if phone else
                                 ((width, height - 220), (width, height), (720, height), (width, height)))
                        resize_case(walk, turns)
                        send_case(walk)
                        quote_case(walk)
                    else:
                        light_walk(walk)
                    check(not errors, f"{label}: the page threw: {errors}")
                    version = context.browser.version if context.browser else "Chromium"
                    context.close()
                    report.append(f"{version} at {label}: " + "; ".join(walk.notes))
            finally:
                api.stopping.set()
                server.shutdown()
                server.server_close()
                thread.join()
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
