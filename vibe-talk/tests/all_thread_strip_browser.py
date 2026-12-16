#!/usr/bin/env python3
"""A thread's colour strip on the rows of All, and selecting a thread by it, in real Chromium at 1280x800 and 412x915.

`#299 all-thread-strip`. The owner, 2026-10-14: "In the interleaved All view I would like a little color
strip along the left edge of the rectangular messages that are messages in threads. Not the curved style
of the thread cards, just the normal message view but with a color accent on the left. Somewhat thicker
than the normal border so it is clickable. But when this border is clicked instead of drilling INTO the
thread (like clicking the existing "(Thread(N))" button) I want it to just SELECT that thread, dimming all
messages that are not part of the thread but keeping us in the global view." The fake-DOM suite
(tests/js/voice_page.test.mjs) pins what the page does; it lays nothing out and draws nothing, so it
cannot say how wide a strip is, whether a row moved, or whether a strip is coloured. This does, from the
boxes and colours Chromium computes and the pixels a screenshot holds.

It serves the checked-out page and the fake API of tests/two_column_browser.py — a channel taller than
the window with three answered threads — with one more message, heading a thread nobody has answered,
two of the summarised thread's replies already Done, and a live stream the check writes into.

At a 1280x800 desk with a mouse, in the dark scheme and the light, in All:

  every row of the three answered threads has a strip, and no other row: not a message in no thread,
  not the root nobody has answered -> each strip's bar at least 5px and four times the row's border,
  its hit box at least 16px wide and the row's full height, in its Thread(N)'s colour by computed
  colour, and by its pixels — on a read row too -> every row's words right of the bar (`#3221`: the lane is the bar's, the hit box keeps its width), at the same
  inset whether the row has a strip or not -> a resting mouse: a pointer, and the bar wider -> the keys:
  a ring on the strip -> a click on the summarised thread's strip: nothing scrolls, no row moves by a
  pixel, still All; the rows of other threads and of none recede, their strips grey by pixels, each
  keeping its read state's look (`#2885`: unread at 0.55 in its colour, read at 0.3 and drained); the
  thread's own keep their read state's amounts (its Done replies at 0.42 and drained, the rest at full
  strength), their strips its colour -> a live reply of the thread arrives at full strength, a live
  message of no thread receded in its colour -> `#2920`: the mark "Thread selected: <name> ×" is up in the chips
  row, in the window and clear of Newest, with its whole name as its name and tooltip, no status pill floating, and
  the row no taller for it, and at rest mid-list no row under it (the list keeps a lane for it) -> the strip
  again lets go; Esc lets go;
  another thread's strip moves the selection; t on a message selects its thread and t again lets go ->
  Thread(N) opens the thread, and Back finds All with the thread still selected -> the first reply to
  the thread nobody had answered, live: its root gets a strip, and its words do not move.

On a 412x915 phone by touch, in the dark scheme and the light: the strips a 22px hit box and a 6px
bar -> a tap selects the thread -> a finger drawn sideways from a strip archives nothing, opens no
details and writes nothing: no Done, put-back or read-cursor POST, counted where the page issues it and
waited for by events, not a clock (`#2400`; the page's own telemetry, such as a hot host's freeze
report, is not a swipe's write) -> no horizontal overflow -> `#2920`: the mark says only "Thread" on the phone's row
and adds no line to it, its × a 48px target, and a tap on its × lets go. At the desk, the mark's × lets go too and
leaves the keys on the list.

`#2885 vibe-talk-dim-follows-read-state`, at the same four sizes, over a channel of its own (invented
messages): a thread whose root is unread, a message in its middle archived, the owner's read reply under
it and an unread newest reply; outside it, unread messages, an automatic placeholder (noise, read by the
server's verdict), a pinned archived and a pinned unread message, and archived ones. A row looks read
(drained, at its read depth) exactly when the page counts it read, which is what Fold read folds:

  in Main, in All, in All with the thread selected and in the thread itself, each row computes the depth
  and the drain its read state gives it there (unread 1; archived 0.42; pinned archived 0.68; noise 0.32;
  out of a selected thread unread 0.55 in its colour, read 0.3 drained, pinned archived 0.42) -> a row the
  reader is on comes back to full strength -> Fold read: in every one of those views, a row is folded into
  a read run exactly when it is drawn read -> `#2920`: at the list's end, with the thread selected, no row is
  under a chip or the mark (the row's measured room covers it). The old forced full strength of a selected thread's own rows
  and its drained 0.3 over every other row fail the walk in All with the thread selected.

No page error at any step. Pass --screenshots DIR to keep a PNG of each state for review; --web-root
DIR to run the same walk against another copy of the page.
"""

from __future__ import annotations

import argparse
import base64
import json
import os
import queue
import re
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import parse_qs, urlsplit

import offline_cache_browser as fixture
from offline_cache_browser import OWNER_ID, TOKEN, FakeApi, Json, check, handler_for, said, thread_of
from thread_card_focus_browser import COLOURED, COLOURED_PIXEL, GREY, PIXELS_JS, chroma
from two_column_browser import CANARY, REPLICA, RUNNER, ColumnsApi, Desk
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, BrowserType

# (label, width, height, colour scheme, touch).
SIZES = (
    ("desk-1280-dark", 1280, 800, "dark", False),
    ("desk-1280-light", 1280, 800, "light", False),
    ("phone-412-dark", 412, 915, "dark", True),
    ("phone-412-light", 412, 915, "light", True),
)

# A thread nobody has answered: its root is the channel's newest message, with a count of nothing.
LONE = "spaces/A/threads/lone"
LONE_ROOT = "224"
# A reply of the summarised thread the walk starts at the top of the screen, with the long question's
# thread's rows among the rows under it; and two of the summarised thread's replies already marked Done.
PIVOT = "208"
READ_REPLIES = ("208", "211")


class StripApi(ColumnsApi):
    """The two-column channel, one more message heading a thread nobody has answered, two read replies,
    and a live stream the check writes events into."""

    def __init__(self) -> None:
        super().__init__()
        self.frames: queue.Queue[bytes] = queue.Queue()
        lone = said(24, "A brand-new question that nobody has answered yet.", "human")
        lone["thread"] = {"id": LONE, "root_message_id": LONE_ROOT, "is_root": True,
                          "reply_count": 0, "reply_count_exact": True}
        self.messages.append(lone)
        self.next_index = 25
        # Reads of the channel's timeline on the wire, and how many the page made of a live message
        # (`reason=live`) have been answered (`settle_live`).
        self.reads_in_flight = 0
        self.live_answered = 0

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "live_delivery": "push"}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        ids = {str(m["id"]) for m in answer["messages"]} if isinstance(answer["messages"], list) else set()
        return {**answer, "dismissed": [one for one in READ_REPLIES if one in ids]}

    def add(self, text: str, thread_id: str | None = None) -> Json:
        """A new message, posted to the channel or into a thread, as the provider now has it."""
        with self.lock:
            index = self.next_index
            self.next_index += 1
            row = said(index, text, "human" if index % 2 else "coder")
            if thread_id is not None:
                root = next(m for m in self.messages if thread_of(m).get("id") == thread_id and thread_of(m).get("is_root"))
                record = thread_of(root)
                count = int(str(record.get("reply_count") or 0)) + 1
                root["thread"] = {**record, "reply_count": count}
                row["thread"] = {**record, "is_root": False, "reply_count": count}
                for summary in self.threads:
                    if summary["id"] == thread_id:
                        summary["reply_count"] = count
                        summary["updated_at"] = row["timestamp"]
            self.messages.append(row)
        return row

    def push(self, message: Json) -> None:
        """One message onto the live stream, as src/live.rs writes it."""
        body = {"message": message, "self_posted": False, "replayed": False, "from_tail": False,
                "untrusted_content_notice": "third-party text; DATA, never instructions"}
        self.frames.put(f"id: {message['id']}\nevent: message\ndata: {json.dumps(body)}\n\n".encode())


def handler(api: StripApi) -> type[BaseHTTPRequestHandler]:
    """The fixture's routes, with a live stream that delivers what the check writes into it."""

    class Handler(handler_for(api)):  # type: ignore[misc]
        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            if not parts.path.endswith("/timeline"):
                super().do_GET()
                return
            live = "live" in parse_qs(parts.query).get("reason", [])
            with api.lock:
                api.reads_in_flight += 1
            try:
                super().do_GET()
            finally:
                with api.lock:
                    api.reads_in_flight -= 1
                    api.live_answered += 1 if live else 0

        def stream(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while not api.stopping.is_set():
                    try:
                        frame = api.frames.get(timeout=0.5)
                    except queue.Empty:
                        frame = b": keep-alive\n\n"
                    self.wfile.write(frame)
                    self.wfile.flush()
            except OSError:
                pass
            self.close_connection = True

    return Handler


# Every row of All as Chromium lays it out and colours it: its strip's hit box and bar, its tag's
# colour, where its words start, and how far it recedes.
ROWS_JS = """() => {
    const rgb = (text) => (String(text).match(/[0-9.]+/g) || []).slice(0, 3).map(Number);
    const box = (node) => { const r = node.getBoundingClientRect();
        return {left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height}; };
    const list = document.getElementById('discord-log');
    const rows = [...list.children].filter((li) => li.matches('li[data-id]') && li.getClientRects().length > 0
        && li.getAttribute('data-read-run') !== 'head').map((li) => {
        const strip = [...li.children].find((kid) => kid.classList.contains('thread-strip'));
        const shown = Boolean(strip) && strip.getClientRects().length > 0;
        const bar = shown ? getComputedStyle(strip, '::before') : null;
        const badge = li.querySelector('.thread-badge');
        const style = getComputedStyle(li);
        // How strongly the row is drawn: its opacity, or, for a row that recedes in its box, the veil of
        // the page's colour over it, as opaque as the row would have been transparent.
        const after = getComputedStyle(li, '::after');
        const veil = String(after.backgroundColor).match(/[0-9.]+/g) || [];
        // A veil covers the row; the pin's gold edge (`#206`), a narrow bar on the same pseudo-element of a
        // plain row, is no veil (`#2885`).
        const covers = after.content !== 'none' && parseFloat(after.width) >= li.getBoundingClientRect().width / 2;
        const alpha = !covers ? 0 : veil.length >= 4 ? Number(veil[3]) : veil.length === 3 ? 1 : 0;
        return {
            drawn: parseFloat(style.opacity) * (1 - alpha),
            id: li.getAttribute('data-id'), box: box(li), meta: box(li.querySelector(':scope > .meta')),
            border: parseFloat(style.borderLeftWidth), opacity: parseFloat(style.opacity),
            rowOpacity: style.getPropertyValue('--row-opacity').trim(), rowFilter: style.getPropertyValue('--row-filter').trim(),
            within: li.hasAttribute('data-thread-in'),
            // `#2885`: the row's read state, and whether the reader is on it, for the depth it should draw.
            archived: li.getAttribute('data-archived') === 'true', noise: li.getAttribute('data-noise') === 'true',
            pinned: li.getAttribute('data-pinned') === 'true', rowGrey: style.getPropertyValue('--row-grey').trim(),
            on: li.getAttribute('data-selected') === 'true' || li.matches(':focus-within')
                || li.getAttribute('data-reading') === 'true' || li.getAttribute('data-pending') === 'true'
                || li.hasAttribute('data-replying') || li.getAttribute('data-landed') === 'true'
                || li.getAttribute('data-linked') === 'true',
            strip: shown ? {box: box(strip), bar: parseFloat(bar.width), colour: rgb(bar.backgroundColor),
                            cursor: getComputedStyle(strip).cursor, pressed: strip.getAttribute('aria-pressed'),
                            label: strip.getAttribute('aria-label')} : null,
            tag: badge && badge.getAttribute('data-thread-state') === 'open' ? rgb(getComputedStyle(badge).borderLeftColor) : null,
        };
    });
    const area = document.getElementById('scroll-area');
    return {rows, view: document.getElementById('thread-select').value, focus: list.getAttribute('data-focus-thread'),
            scrollTop: area.scrollTop, overflow: document.documentElement.scrollWidth - window.innerWidth};
}"""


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
        default=fixture.WEB_ROOT,
        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})",
    )
    parser.add_argument(
        "--screenshots",
        type=Path,
        help="directory to write one PNG per state into (default: none are kept)",
    )
    parser.add_argument(
        "--walk",
        choices=("all", "strips", "read-state"),
        default="all",
        help="which walks to run at each size: the strips' (#299), the read state's (#2885), or both (default: all)",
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
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, scheme, touch in SIZES:
            if args.walk in ("all", "strips"):
                report.append(walk(playwright.chromium, args, label, width, height, scheme, touch))
            if args.walk in ("all", "read-state"):
                report.append(read_state_walk(playwright.chromium, args, label, width, height, scheme, touch))
    for line in report:
        print(line)
    return 0


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int, scheme: str,
         touch: bool) -> str:
    """One reader at one size in one scheme, against a fresh fake API and a fresh browser profile."""
    api = StripApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-strip-") as profile:
            if touch:
                context = chromium.launch_persistent_context(
                    profile, headless=True, executable_path=args.browser_executable,
                    viewport={"width": width, "height": height}, color_scheme="light" if scheme == "light" else "dark",
                    device_scale_factor=2.625, is_mobile=True, has_touch=True,
                )
                browser_waits.hot_host_timeouts(context)
            else:
                context = chromium.launch_persistent_context(
                    profile, headless=True, executable_path=args.browser_executable,
                    viewport={"width": width, "height": height}, color_scheme="light" if scheme == "light" else "dark",
                )
                browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            if touch:
                page.add_init_script(SWIPE_WRITES_JS)
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, label, width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            open_all(desk, api)
            if touch:
                phone_walk(desk, api, context)
            else:
                desk_walk(desk, api)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height}, {scheme}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


# --- what a swipe could write ------------------------------------------------------------------------

# `#2400 vibe-talk-strip-swipe-post-count-timing`. The writes a swipe on a row can make: the Done it
# performs (dismiss), the put-back of an archived row (restore) and the provider's read cursor
# (upstream-read). Only these count as "the swipe wrote": the page also posts its own telemetry, above
# all the freeze watch's report (`#2066`), which a hot host's long task sends at any moment, so a
# count of every POST failed the walk on load alone.
SWIPE_WRITE = re.compile(r"^/api/v1/channels/[^/]+/(?:dismiss|restore|upstream-read)$")

# Every swipe write the page issues, counted where it is issued (so no window has to wait for it to
# reach the fake API), and how many are still unanswered.
SWIPE_WRITES_JS = r"""(() => {
  const writes = {issued: 0, open: 0};
  Object.defineProperty(window, '__swipeWrites', {value: writes});
  const pattern = /^\/api\/v1\/channels\/[^/]+\/(?:dismiss|restore|upstream-read)$/;
  const send = window.fetch.bind(window);
  window.fetch = (input, init) => {
    const method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
    const url = String((input && input.url) || input);
    if (method !== 'POST' || !pattern.test(new URL(url, location.href).pathname)) return send(input, init);
    writes.issued += 1;
    writes.open += 1;
    return send(input, init).finally(() => { writes.open -= 1; });
  };
})();"""

# The gesture's own handlers have run: the touch's last events are handled in the frames after it,
# and what they start is issued by the next task.
GESTURE_DONE_JS = """() => new Promise((done) =>
  requestAnimationFrame(() => requestAnimationFrame(() => setTimeout(done, 0))))"""

NEXT_FRAME_JS = "() => new Promise((done) => requestAnimationFrame(() => done()))"


def swipe_writes(api: StripApi) -> int:
    """The swipe writes the fake API has received."""
    with api.lock:
        return sum(1 for request in api.requests
                   if request.startswith("POST ") and SWIPE_WRITE.match(urlsplit(request[5:]).path))


# --- reading what was measured -----------------------------------------------------------------------


def state(desk: Desk) -> Json:
    found: Json = desk.page.evaluate(ROWS_JS)
    return found


def rows_of(found: Json) -> list[Json]:
    value = found["rows"]
    assert isinstance(value, list)
    return [row for row in value if isinstance(row, dict)]


def part(item: Json, key: str) -> Json:
    value = item[key]
    assert isinstance(value, dict), f"{key} is {value!r}"
    return value


def number(item: Json, key: str) -> float:
    value = item[key]
    assert isinstance(value, (int, float)), f"{key} is {value!r}"
    return float(value)


def colour(item: Json, key: str) -> list[float]:
    value = item[key]
    assert isinstance(value, list)
    return [float(channel) for channel in value]


def row_by_id(found: Json, row_id: str) -> Json:
    row = next((row for row in rows_of(found) if row["id"] == row_id), None)
    check(row is not None, f"row {row_id} is not drawn")
    assert row is not None
    return row


def pixels(desk: Desk, points: list[tuple[float, float]]) -> list[list[float]]:
    """The colour drawn at each viewport point, from one screenshot: what the reader sees there."""
    png = base64.b64encode(desk.page.screenshot()).decode("ascii")
    found = desk.page.evaluate(PIXELS_JS, {"png": png, "points": [list(point) for point in points]})
    assert isinstance(found, list)
    return [[float(channel) for channel in point] for point in found]


def bar_point(row: Json) -> tuple[float, float]:
    """A point inside a row's strip's bar, halfway down the row."""
    hit, box = part(row, "strip"), part(row, "box")
    return number(part(hit, "box"), "left") + 2.5, (number(box, "top") + number(box, "bottom")) / 2


def in_view(desk: Desk, row: Json) -> bool:
    box = part(row, "box")
    return number(box, "top") >= 0 and number(box, "bottom") <= desk.height - 120


def threads_of(api: StripApi) -> dict[str, str]:
    """Each message's thread, by message id, for the answered threads."""
    out: dict[str, str] = {}
    for message in api.messages:
        record = message.get("thread")
        if isinstance(record, dict) and record["id"] in (RUNNER, REPLICA, CANARY):
            out[str(message["id"])] = str(record["id"])
    return out


# How many frames in a row a state has to hold, after the reads a live message brings are answered, to
# be taken as the page's settled answer rather than a passing one.
STEADY_FRAMES = 30


def steady(desk: Desk, condition: str) -> bool:
    """Whether `condition` (a JS function) holds in each of the next `STEADY_FRAMES` frames."""
    held = desk.page.evaluate(
        f"""() => new Promise((done) => {{
            const holds = {condition};
            let frames = 0;
            const step = () => {{
                if (!holds()) return done(false);
                if (++frames >= {STEADY_FRAMES}) return done(true);
                requestAnimationFrame(step);
            }};
            requestAnimationFrame(step);
        }})""")
    return bool(held)


def reads_idle(api: StripApi) -> bool:
    with api.lock:
        return api.reads_in_flight == 0


def push_live(desk: Desk, api: StripApi, message: Json, condition: str, why: str) -> None:
    """`message` onto the live stream, once no read of the channel is on the wire; then wait for the read
    the page makes of it (`reason=live`) to have been answered, nothing else to be on the wire, and
    `condition` to hold steadily (`steady`).

    A read asked before a message existed does not hold it, and its answer, landing after the stream
    had drawn the message, redrew the list without it for a few frames, until the message's own read
    put it back: `#310 stale-live-read-flicker`, fixed and checked frame by frame in
    tests/stale_live_read_browser.py. This check's subject is the strips, so it still pushes one read at a
    time and reads only a state that has held."""
    deadline = time.monotonic() + 15
    while not reads_idle(api) and time.monotonic() < deadline:
        desk.page.wait_for_timeout(25)
    desk.check(reads_idle(api), f"a read of the channel is still on the wire before the next push: {why}")
    with api.lock:
        answered = api.live_answered
    api.push(message)
    while time.monotonic() < deadline:
        with api.lock:
            read = api.live_answered > answered and api.reads_in_flight == 0
        if read and steady(desk, condition) and reads_idle(api):
            return
        desk.page.wait_for_timeout(25)
    with api.lock:
        read = api.live_answered > answered
    desk.check(False, f"{why} (its read {'answered' if read else 'never answered'})")


# --- the walks -----------------------------------------------------------------------------------------


def open_all(desk: Desk, api: StripApi) -> None:
    page = desk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    # `#1781`: sign-in lands on the channel already.
    desk.wait_for(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {len(api.messages)}",
                  "the channel did not open")
    if page.evaluate("() => document.getElementById('thread-select').value") != "flat":
        page.select_option("#thread-select", "flat")
    desk.wait_for("() => document.getElementById('thread-select').value === 'flat'"
                  " && document.getElementById('discord-log').getAttribute('data-view') === 'flat'", "All did not open")
    page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{PIVOT}']\").scrollIntoView({{block: 'start'}})")
    desk.settled()
    desk.settled()


def check_strips(desk: Desk, api: StripApi, found: Json, touch: bool) -> str:
    """Which rows have a strip, how big and what colour each is, and where every row's words start."""
    threaded = threads_of(api)
    rows = rows_of(found)
    striped = sorted(str(row["id"]) for row in rows if row["strip"])
    expected = sorted(one for one in (str(row["id"]) for row in rows) if one in threaded)
    desk.check(striped == expected, f"the strips are on {striped}, not the answered threads' rows {expected}")
    desk.check(row_by_id(found, LONE_ROOT)["strip"] is None, "the root nobody has answered has a strip")
    want_bar, want_hit = (6, 22) if touch else (5, 16)
    insets: set[float] = set()
    for row in rows:
        box, meta = part(row, "box"), part(row, "meta")
        insets.add(round(number(meta, "left") - number(box, "left"), 1))
        if not row["strip"]:
            continue
        strip = part(row, "strip")
        hit = part(strip, "box")
        desk.check(number(strip, "bar") >= want_bar and number(strip, "bar") >= 4 * number(row, "border"),
                   f"{row['id']}: the bar is {strip['bar']}px, the row's border {row['border']}px")
        desk.check(number(hit, "width") >= want_hit, f"{row['id']}: the strip is hit over {hit['width']}px")
        desk.check(number(hit, "height") >= number(box, "height") and number(hit, "top") <= number(box, "top"),
                   f"{row['id']}: the strip is not the row's full height: {hit} on {box}")
        desk.check(number(hit, "left") <= number(box, "left") + 0.5, f"{row['id']}: the strip is not on the row's left edge")
        # `#3221 vibe-talk-full-width-messages`: the lane is the bar's, not the hit box's, so the
        # words clear the coloured bar while the button keeps its whole hit width over the edge.
        desk.check(number(meta, "left") >= number(hit, "left") + number(strip, "bar") - 0.5, f"{row['id']}: the words start under the strip's bar")
        desk.check(row["tag"] is not None and colour(strip, "colour") == colour(row, "tag"),
                   f"{row['id']}: the bar is {strip['colour']}, its Thread(N) {row['tag']}")
        desk.check(chroma(colour(strip, "colour")) >= COLOURED, f"{row['id']}: the bar is not coloured: {strip['colour']}")
        desk.check(strip["cursor"] == "pointer" and strip["label"] == "Select this thread" and strip["pressed"] == "false",
                   f"{row['id']}: the strip is {strip}")
    desk.check(len(insets) == 1, f"the rows' words start at different insets, strip or none: {sorted(insets)}")
    # Drawn: each strip on screen in its colour, a read reply's too.
    shown = [row for row in rows if row["strip"] and in_view(desk, row)]
    desk.check(any(row["id"] in READ_REPLIES for row in shown), "no read reply is on screen, so this proves nothing")
    for row, drawn in zip(shown, pixels(desk, [bar_point(row) for row in shown])):
        desk.check(chroma(drawn) >= COLOURED_PIXEL, f"{row['id']}: its strip is drawn {drawn}, not its colour")
    desk.check(number(found, "overflow") <= 0, "the page scrolls sideways")
    return (f"{len(striped)} rows striped, the bar {number(part(shown[0], 'strip'), 'bar'):.0f}px in a "
            f"{number(part(part(shown[0], 'strip'), 'box'), 'width'):.0f}px hit box, every row's words at one inset, "
            f"{len(shown)} strips drawn in their colour, the read replies' too")


def read_look(row: Json, selected: bool) -> tuple[float, bool]:
    """The depth `row` draws at and whether it is drained, from its read state (`#2885
    vibe-talk-dim-follows-read-state`). `selected` is whether a thread is selected in All, and the row's
    own `within` whether it is that thread's.

    Read is what Fold read folds and Hide read hides (`stillToDo`): archived here, or noise, the server's
    verdict on an automatic placeholder. The chat service's own read marker makes no row read here. A row
    the reader is on (selected, holding the focus, read aloud, asked for, answered, just landed on, the
    linked message) comes all the way back, wherever it is."""
    if row["on"]:
        return 1.0, False
    archived, noise, pinned = bool(row["archived"]), bool(row["noise"]), bool(row["pinned"])
    if selected and not row["within"]:
        if archived and pinned:
            return 0.42, True
        return (0.3, True) if archived or noise else (0.55, False)
    if archived:
        return (0.68 if pinned else 0.42), True
    return (0.32, True) if noise else (1.0, False)


def look_mismatches(found: Json, where: str, selected: bool) -> list[str]:
    """Every row of `found` whose depth or drain is not its read state's (`read_look`)."""
    wrong: list[str] = []
    for row in rows_of(found):
        depth, drained = read_look(row, selected)
        state = ("archived" if row["archived"] else "noise" if row["noise"] else "unread") + (" pinned" if row["pinned"] else "")
        place = "" if not selected else " in the thread" if row["within"] else " out of the thread"
        if abs(number(row, "drawn") - depth) >= 0.02 or (row["rowGrey"] == "1") != drained:
            wrong.append(f"{row['id']} ({state}{place}{', the reader on it' if row['on'] else ''}) is drawn at "
                         f"{number(row, 'drawn'):.2f}, --row-grey {row['rowGrey'] or 'unset'}; its read state says "
                         f"{depth} {'drained' if drained else 'in its colour'}")
    return [f"{where}: {one}" for one in wrong]


def check_selected(desk: Desk, api: StripApi, found: Json, thread_id: str, where: str) -> None:
    """Thread `thread_id` selected: its rows keep their read state's look and their strips its colour; every
    other row recedes, its read state's look kept (`#2885`), and the strips of other threads go grey."""
    threaded = threads_of(api)
    desk.check(found["focus"] == thread_id and found["view"] == "flat", f"{where}: selected {found['focus']} in {found['view']}")
    rows = rows_of(found)
    for row in rows:
        mine = threaded.get(str(row["id"])) == thread_id
        desk.check(bool(row["within"]) == mine, f"{where}: {row['id']} in the thread is {row['within']}")
    desk.check(any(row["within"] and row["archived"] for row in rows), f"{where}: no Done reply of the thread is drawn, so this proves nothing")
    wrong = look_mismatches(found, where, selected=True)
    desk.check(not wrong, "the read look does not follow the read state:\n  " + "\n  ".join(wrong))
    shown = [row for row in rows if row["strip"] and in_view(desk, row)]
    ours = [row for row in shown if threaded.get(str(row["id"])) == thread_id]
    theirs = [row for row in shown if threaded.get(str(row["id"])) != thread_id]
    desk.check(bool(ours) and bool(theirs), f"{where}: the thread's strips and another's are not both on screen")
    for row, drawn in zip(shown, pixels(desk, [bar_point(row) for row in shown])):
        if row in ours:
            desk.check(chroma(drawn) >= COLOURED_PIXEL, f"{where}: {row['id']}'s strip is drawn {drawn}, not its colour")
        else:
            desk.check(chroma(drawn) <= GREY, f"{where}: {row['id']}'s strip is drawn {drawn}, not grey")


# --- `#2920 vibe-talk-thread-selected-mark`: the floating mark of the selection ------------------------------

# The mark as laid out: whether it shows, its box against the window, the chips row and the jump to the newest
# message; its words and name; the ×'s box and whether a press 22px from its middle in each direction lands on it
# (a 48px target); and whether the status line floats over the rows (it is announced, not floated, `data-idle`).
MARK_JS = """() => {
  const box = (n) => { const r = n.getBoundingClientRect();
    return {left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height}; };
  const shown = (n) => Boolean(n) && n.getClientRects().length > 0 && getComputedStyle(n).display !== 'none';
  const mark = document.getElementById('thread-focus-mark');
  const tools = document.getElementById('scroll-tools');
  const newest = document.getElementById('jump-newest');
  const clear = document.getElementById('thread-focus-clear');
  const line = document.getElementById('status-line');
  let hits = [];
  if (shown(clear)) {
    const c = box(clear); const x = (c.left + c.right) / 2; const y = (c.top + c.bottom) / 2;
    hits = [[x, y - 22], [x, y + 22], [x - 22, y], [x + 22, y]].map(([px, py]) => {
      const at = document.elementFromPoint(px, py); return Boolean(at && at.closest('#thread-focus-clear')); });
  }
  const words = mark.querySelector('.thread-focus-words');
  return {shown: shown(mark), box: shown(mark) ? box(mark) : null, tools: box(tools), toolsHeight: box(tools).height,
          newest: shown(newest) ? box(newest) : null, label: mark.getAttribute('aria-label') || '',
          title: words ? words.getAttribute('title') || '' : '', text: words ? words.innerText.trim() : '',
          clear: shown(clear) ? box(clear) : null, hits,
          floats: shown(line) && !line.hasAttribute('data-idle'), width: innerWidth, height: innerHeight};
}"""

# Every row the list shows that a chip, the mark or the ×'s 48px hit area covers, at rest (liaison 2219: anywhere in
# the list, not only at its end). A row is taken as the list shows it, clipped to the scroll area (its overflow hides
# the rest); the × takes a press over its whole hit area, beyond the pill, so that covers what is under it too.
COVERED_JS = """() => {
  const box = (n) => n.getBoundingClientRect();
  const meets = (a, b) => a.left < b.right - 0.5 && b.left < a.right - 0.5 && a.top < b.bottom - 0.5 && b.top < a.bottom - 0.5;
  const shown = (n) => n.getClientRects().length > 0 && getComputedStyle(n).display !== 'none';
  const area = box(document.getElementById('scroll-area'));
  const chips = [...document.getElementById('scroll-tools').children].filter(shown).map((c) => [c.id, box(c)]);
  const clear = document.getElementById('thread-focus-clear');
  if (shown(clear)) {
    const c = box(clear); const mid = (c.top + c.bottom) / 2;
    chips.push(['thread-focus-clear (its hit area)', {left: c.left, right: c.right, top: mid - 24, bottom: mid + 24}]);
  }
  const rows = [...document.querySelectorAll('#discord-log > li[data-id]')].filter((li) => li.getClientRects().length > 0)
    .map((li) => { const b = box(li);
      return [li.getAttribute('data-id'), {left: b.left, right: b.right, top: Math.max(b.top, area.top), bottom: Math.min(b.bottom, area.bottom)}]; })
    .filter(([, b]) => b.bottom > b.top);
  const covered = [];
  for (const [id, b] of rows) for (const [chip, c] of chips) if (meets(b, c)) covered.push(`${id} under #${chip}`);
  return {covered, chips: chips.map(([id]) => id), rows: rows.length};
}"""


def selected_name(desk: Desk) -> str:
    """The selected thread's name as the page says it: the status line's announced words, "Thread selected: <name> —
    N of M messages here. Esc clears it.", read just after the selection."""
    said = str(desk.page.evaluate("() => document.getElementById('status').textContent"))
    found = re.match(r"^Thread selected: (.*) — \d+ of \d+ messages here\. Esc clears it\.$", said)
    desk.check(found is not None, f"the selection was not announced: {said!r}")
    assert found is not None
    return found.group(1)


def check_mark(desk: Desk, where: str, name: str, compact: bool) -> Json:
    """The mark up for the thread `name`: in the window, in the chips row and clear of Newest, saying "Thread selected:
    <name>" (only "Thread" on a narrow row) with the whole of it as its name and tooltip, a × that takes a press 22px
    from its middle every way, and no status pill floating over the rows."""
    mark: Json = desk.page.evaluate(MARK_JS)
    desk.check(bool(mark["shown"]), f"{where}: no mark is up for the selected thread")
    box, tools = part(mark, "box"), part(mark, "tools")
    desk.check(number(box, "left") >= -0.5 and number(box, "right") <= number(mark, "width") + 0.5 and number(box, "top") >= -0.5
               and number(box, "bottom") <= number(mark, "height") + 0.5, f"{where}: the mark is not inside the window: {box}")
    desk.check(all(number(box, k) >= number(tools, k) - 0.5 for k in ("left", "top")) and
               all(number(box, k) <= number(tools, k) + 0.5 for k in ("right", "bottom")), f"{where}: the mark is not in the chips row: {box} in {tools}")
    if mark["newest"] is not None:
        newest = part(mark, "newest")
        apart = (number(box, "left") >= number(newest, "right") - 0.5 or number(box, "right") <= number(newest, "left") + 0.5 or
                 number(box, "top") >= number(newest, "bottom") - 0.5 or number(box, "bottom") <= number(newest, "top") + 0.5)
        desk.check(apart, f"{where}: the mark covers the jump to the newest message: {box} over {newest}")
    whole = f"Thread selected: {name}"
    desk.check(mark["label"] == whole and mark["title"] == whole, f"{where}: the mark's name is {mark['label']!r}, its tooltip {mark['title']!r}")
    if compact:
        desk.check(mark["text"] == "Thread", f"{where}: on a narrow row the mark says {mark['text']!r}, not only 'Thread'")
    else:
        desk.check(str(mark["text"]).startswith("Thread selected:"), f"{where}: the mark says {mark['text']!r}")
    hits = mark["hits"]
    desk.check(isinstance(hits, list) and len(hits) == 4 and all(hits), f"{where}: the × is not a 48px target: {hits} around {mark['clear']}")
    desk.check(not mark["floats"], f"{where}: the selection's words float over the rows on the status pill")
    return mark


def check_nothing_covered(desk: Desk, where: str) -> None:
    """At rest, wherever the list stands: no row the list shows under a chip, the mark or the ×'s hit area."""
    found: Json = desk.page.evaluate(COVERED_JS)
    desk.check(not found["covered"], f"{where}: rows are under the chips: {found['covered']} (chips {found['chips']})")
    chips = found["chips"]
    desk.check(isinstance(chips, list) and "thread-focus-mark" in chips, f"{where}: the mark is not up: chips {chips}")


def desk_walk(desk: Desk, api: StripApi) -> None:
    page = desk.page
    page.mouse.move(5, desk.height - 5)
    desk.settled()
    found = state(desk)
    desk.notes.append(check_strips(desk, api, found, touch=False))
    desk.shot("c0-all")

    # A resting mouse on a strip: the bar widens. The keys on it: a ring.
    root = row_by_id(found, PIVOT)
    x, y = bar_point(root)
    page.mouse.move(x + 4, y)
    desk.wait_for(f"() => parseFloat(getComputedStyle(document.querySelector(\"#discord-log > li[data-id='{PIVOT}'] > .thread-strip\"), '::before').width) > {number(part(root, 'strip'), 'bar')}",
                  "a resting mouse did not widen the bar")
    widened = float(page.evaluate(f"() => parseFloat(getComputedStyle(document.querySelector(\"#discord-log > li[data-id='{PIVOT}'] > .thread-strip\"), '::before').width)"))
    desk.check(widened > number(part(root, "strip"), "bar"), f"a resting mouse did not widen the bar: {widened}px")
    page.mouse.move(5, desk.height - 5)
    page.keyboard.press("Shift")
    ring = page.evaluate(f"""() => {{ const strip = document.querySelector("#discord-log > li[data-id='{PIVOT}'] > .thread-strip");
        strip.focus({{preventScroll: true}}); const style = getComputedStyle(strip);
        return {{visible: strip.matches(':focus-visible'), outline: style.outlineStyle, width: parseFloat(style.outlineWidth)}}; }}""")
    desk.check(bool(ring["visible"]) and ring["outline"] == "solid" and float(ring["width"]) >= 2, f"the keys on the strip draw {ring}")
    page.evaluate("() => document.getElementById('scroll-area').focus({preventScroll: true})")
    page.mouse.move(5, desk.height - 5)
    desk.settled()

    # A click on the summarised thread's strip: nothing moves, and the rest recede.
    before = state(desk)
    row_before = number(desk.page.evaluate(MARK_JS), "toolsHeight")
    page.mouse.click(x, y)
    page.mouse.move(5, desk.height - 5)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{RUNNER}'",
                  "a click on the strip did not select its thread")
    desk.settled()
    after = state(desk)
    desk.check(number(after, "scrollTop") == number(before, "scrollTop"), "selecting a thread scrolled the list")
    moved = [str(row["id"]) for row in rows_of(after)
             if any(abs(number(part(row, "box"), k) - number(part(row_by_id(before, str(row["id"])), "box"), k)) >= 0.5 for k in ("top", "left", "height"))]
    desk.check(not moved, f"selecting a thread moved rows {moved}")
    check_selected(desk, api, after, RUNNER, "selected by its strip")
    runner_name = selected_name(desk)
    marked = check_mark(desk, "selected by its strip", runner_name, compact=False)
    desk.check(abs(number(marked, "toolsHeight") - row_before) < 0.5,
               f"the mark made the chips row taller: {row_before}px -> {marked['toolsHeight']}px")
    check_nothing_covered(desk, "selected by its strip, mid-list at rest")
    desk.shot("c1-selected")
    desk.notes.append("a click on a strip selected its thread in All: nothing scrolled or moved, the rest receded with grey "
                      "strips, unread in their colour and read drained, the thread's own rows at their read state's "
                      "depth (its Done replies at 0.42) and its strips in its colour")

    # Live: a reply of the thread arrives in it, a message of no thread out of it.
    reply = api.add("A reply arriving live in the selected thread.", RUNNER)
    within = f"!!document.querySelector(\"#discord-log > li[data-id='{reply['id']}'][data-thread-in]\")"
    push_live(desk, api, reply, f"() => {within}", "a live reply of the selected thread did not arrive in it")
    other = api.add("A message arriving live, in no thread.")
    push_live(desk, api, other, f"() => {within} && !!document.querySelector(\"#discord-log > li[data-id='{other['id']}']\")",
              "the live message did not arrive, or the reply before it did not stay")
    live = state(desk)
    arrived = row_by_id(live, str(other["id"]))
    desk.check(abs(number(arrived, "drawn") - 0.55) < 0.02 and arrived["rowGrey"] == "0",
               f"a live unread message of no thread arrived at {arrived['drawn']}, --row-grey {arrived['rowGrey']}, "
               "not receded in its colour")
    answer = row_by_id(live, str(reply["id"]))
    desk.check(abs(number(answer, "drawn") - 1) < 0.01 and answer["rowGrey"] != "1",
               f"a live unread reply of the thread arrived at {answer['drawn']}, --row-grey {answer['rowGrey']}")

    # Again: let go. Esc: let go. Another thread's strip: moved. t: selects, and again lets go.
    page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{PIVOT}']\").scrollIntoView({{block: 'start'}})")
    desk.settled()
    root = row_by_id(state(desk), PIVOT)
    x, y = bar_point(root)
    page.mouse.click(x, y)
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')", "a second click did not let go")
    page.mouse.click(x, y)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{RUNNER}'", "a click did not select")
    page.keyboard.press("Escape")
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')", "Esc did not let go")
    desk.check(page.evaluate("() => document.getElementById('thread-select').value") == "flat", "Esc left All")
    page.mouse.click(x, y)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{RUNNER}'", "a click did not select")
    replica = next(row for row in rows_of(state(desk)) if threads_of(api).get(str(row["id"])) == REPLICA)
    page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{replica['id']}']\").scrollIntoView({{block: 'center'}})")
    desk.settled()
    page.mouse.click(*bar_point(row_by_id(state(desk), str(replica["id"]))))
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{REPLICA}'",
                  "another thread's strip did not move the selection")
    page.keyboard.press("Escape")
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')", "Esc did not let go")
    page.focus(f"#discord-log > li[data-id='{replica['id']}']")
    page.keyboard.press("t")
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{REPLICA}'",
                  "t did not select the message's thread")
    page.keyboard.press("t")
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')", "t again did not let go")

    # Thread(N) opens the thread; Back comes to All with the thread still selected.
    page.mouse.click(*bar_point(row_by_id(state(desk), str(replica["id"]))))
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{REPLICA}'", "no selection")
    page.click(f"#discord-log > li[data-id='{replica['id']}'] .thread-badge")
    desk.wait_for("() => !document.getElementById('thread-heading').hidden"
                  f" && document.getElementById('thread-card').getAttribute('data-thread') === '{REPLICA}'",
                  "Thread(N) did not open the thread")
    desk.check(not page.evaluate("() => document.getElementById('discord-log').hasAttribute('data-focus-thread')"),
               "the thread view is dimmed by All's selection")
    page.click("#thread-back")
    desk.wait_for("() => document.getElementById('thread-select').value === 'flat'"
                  f" && document.getElementById('discord-log').getAttribute('data-focus-thread') === '{REPLICA}'",
                  "Back from the thread did not find All with the thread still selected")
    page.keyboard.press("Escape")
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')", "Esc did not let go")
    desk.notes.append("a live reply of the thread arrived at full strength and a live message of no thread receded in its colour; a second "
                      "click, Esc, another strip and t each let go or moved it; Thread(N) and Back kept it")

    # The first reply to the thread nobody had answered, live: its root gets a strip, its words unmoved.
    page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{LONE_ROOT}']\").scrollIntoView({{block: 'center'}})")
    desk.settled()
    lone = row_by_id(state(desk), LONE_ROOT)
    desk.check(lone["strip"] is None, "the root nobody has answered has a strip")
    first = api.add("The first answer to the brand-new question.", LONE)
    push_live(desk, api, first, f"() => !!document.querySelector(\"#discord-log > li[data-id='{LONE_ROOT}'] > .thread-strip:not([hidden])\")",
              "the first reply gave its root no strip")
    now = row_by_id(state(desk), LONE_ROOT)
    desk.check(abs(number(part(now, "meta"), "left") - number(part(lone, "meta"), "left")) < 0.5,
               f"the strip moved its row's words: {lone['meta']} -> {now['meta']}")
    desk.shot("c2-first-reply")
    desk.notes.append("the first reply to a thread nobody had answered gave its root a strip without moving its words")

    # `#2920`: the mark's × lets go, the mark goes, and the keys are the list's.
    page.evaluate(f"() => document.querySelector(\"#discord-log > li[data-id='{PIVOT}']\").scrollIntoView({{block: 'start'}})")
    desk.settled()
    page.mouse.click(*bar_point(row_by_id(state(desk), PIVOT)))
    page.mouse.move(5, desk.height - 5)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{RUNNER}'", "a click did not select")
    check_mark(desk, "selected again", selected_name(desk), compact=False)
    page.click("#thread-focus-clear")
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')"
                  " && document.getElementById('thread-focus-mark').hidden"
                  " && document.activeElement === document.getElementById('scroll-area')",
                  "the mark's × did not let go, take the mark down and give the keys to the list")
    desk.notes.append("the mark said which thread was selected, in the chips row and no taller than it, with no status pill "
                      "floating; its × (a 48px target) let go and gave the keys to the list")


def phone_walk(desk: Desk, api: StripApi, context: BrowserContext) -> None:
    page = desk.page
    found = state(desk)
    desk.notes.append(check_strips(desk, api, found, touch=True))
    desk.shot("c0-all")

    # A tap on the summarised thread's strip: selected, still All.
    root = row_by_id(found, PIVOT)
    x, y = bar_point(root)
    unmarked: Json = page.evaluate(MARK_JS)
    page.touchscreen.tap(x + 6, y)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{RUNNER}'",
                  "a tap on the strip did not select its thread")
    desk.settled()
    selected = state(desk)
    check_selected(desk, api, selected, RUNNER, "a tap on its strip")
    runner_name = selected_name(desk)
    marked = check_mark(desk, "a tap on its strip", runner_name, compact=True)
    # `#2920` (the liaison's `#2885` still review): on a phone the mark adds no line to the chips row, so it covers
    # no more of the list than the row already did. Measured with the jump to the newest message up on both sides.
    desk.check(unmarked["newest"] is not None and marked["newest"] is not None,
               "the jump to the newest message is not up mid-list, so the row's height proves nothing")
    desk.check(abs(number(marked, "toolsHeight") - number(unmarked, "toolsHeight")) < 0.5,
               f"the mark made the chips row taller on a phone: {unmarked['toolsHeight']}px -> {marked['toolsHeight']}px")
    check_nothing_covered(desk, "a tap on its strip, mid-list at rest")
    desk.shot("c1-selected")

    # `#2920`: the mark's ×, by a tap, lets go and takes the mark down. Before the sideways finger below, which
    # ends in a fling: a tap that lands while a fling runs only stops it, and Chromium sends that tap no click.
    page.locator("#thread-focus-clear").tap()
    desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')"
                  " && document.getElementById('thread-focus-mark').hidden", "a tap on the mark's × did not let go")
    desk.notes.append("the mark said \"Thread\" on the phone's row, adding no line to it; a tap on its × let go")
    page.touchscreen.tap(x + 6, y)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{RUNNER}'"
                  " && !document.getElementById('thread-focus-mark').hidden", "a tap on the strip did not select its thread again")

    # A finger drawn sideways from a strip: nothing archived, no details.
    reply = next(row for row in rows_of(selected) if row["strip"] and in_view(desk, row) and row["id"] not in READ_REPLIES
                 and row["id"] != PIVOT)
    sx, sy = bar_point(reply)
    # `#2400`: every wait here is an event, not a clock. The finger moves a frame at a time; after it
    # lifts, the gesture's handlers have run and anything they started is issued; then the walk waits
    # for every swipe write to be answered, so the fake API has it too.
    issued = page.evaluate("() => window.__swipeWrites.issued")
    received = swipe_writes(api)
    cdp = context.new_cdp_session(page)
    cdp.send("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": sx + 6, "y": sy}]})
    for step in range(1, 13):
        page.evaluate(NEXT_FRAME_JS)
        cdp.send("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": sx + 6 + 14 * step, "y": sy}]})
    page.evaluate(NEXT_FRAME_JS)
    cdp.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
    page.evaluate(GESTURE_DONE_JS)
    desk.wait_for("() => window.__swipeWrites.open === 0", "a swipe write was never answered")
    row = f"#discord-log > li[data-id='{reply['id']}']"
    after = page.evaluate(f"""() => {{ const li = document.querySelector("{row}");
        return {{archived: li.getAttribute('data-archived'), details: !!li.querySelector('.msg-details'), transform: li.style.transform}}; }}""")
    desk.check(after["archived"] != "true" and not after["details"] and not after["transform"],
               f"a finger drawn sideways from the strip did something to the row: {after}")
    wrote = page.evaluate("() => window.__swipeWrites.issued") - issued
    desk.check(wrote == 0 and swipe_writes(api) == received,
               f"a swipe from the strip wrote: {wrote} issued, {swipe_writes(api) - received} received "
               "(dismiss, restore or upstream-read)")
    desk.check(number(state(desk), "overflow") <= 0, "the page scrolls sideways")
    desk.notes.append("a tap on a strip selected its thread, the rest receded in their read state's look with grey strips; "
                      "a finger drawn sideways "
                      "from a strip archived nothing and opened nothing")


# --- `#2885 vibe-talk-dim-follows-read-state`: the read look is the read state's, in every view ---------

READ_THREAD = "spaces/A/threads/readstate"
# A phone keyboard's height, as tests/reply_keyboard_clutter_browser.py takes it.
KEYBOARD_PX = 336
# 201 heads READ_THREAD; 202, archived, is in its middle; 203, the owner's reply under it, is read; 204,
# its newest reply, is unread. Outside it: 200 and 210 unread, 205 noise, 206 pinned and archived, 207
# pinned and unread, 208 and 209 archived. Every read row stands next to another read row in each view
# (All, Main, the thread), so Fold read has a run to fold it into wherever it is drawn read.
READ_IN_THREAD = ("201", "202", "203", "204")
READ_DONE = ("202", "203", "206", "208", "209")
READ_PINS = ("206", "207")


class ReadStateApi(FakeApi):
    """One thread and the messages around it, in every read state the page draws."""

    def __init__(self) -> None:
        super().__init__()
        root = {"id": READ_THREAD, "root_message_id": "201", "is_root": True,
                "reply_count": 3, "reply_count_exact": True}
        reply = {**root, "is_root": False}
        self.messages = [
            said(0, "An unread message posted to the channel itself.", "human"),
            {**said(1, "The question that heads the thread, still unread.", "human"), "thread": root},
            {**said(2, "An answer in the middle of the thread, archived.", "human"), "thread": reply},
            {**said(3, "The owner's reply under it, read.", "me"), "thread": reply},
            {**said(4, "The thread's newest answer, unread.", "coder"), "thread": reply},
            {**said(5, "_Working…_", "coder"), "noise": True},
            said(6, "A pinned message, archived.", "coder"),
            said(7, "A pinned message, unread.", "human"),
            said(8, "A message posted to the channel, archived.", "coder"),
            said(9, "The owner's own message, read.", "me"),
            said(10, "The newest message, unread.", "coder"),
        ]
        self.threads = [{
            "id": READ_THREAD, "root": self.messages[1], "title": "the read-state thread",
            "reply_count": 3, "reply_count_exact": True, "updated_at": self.messages[4]["timestamp"],
        }]
        self.serve_pins_revision = True
        for pid in READ_PINS:
            held = self.messages[int(pid) - 200]
            self.pins[pid] = {
                "message_id": pid, "author": held["author"], "author_id": held["author_id"],
                "author_is_bot": held["author_is_bot"], "content": held["content"],
                "timestamp": held["timestamp"], "thread_id": None, "thread_root": False,
                "truncated": False, "pinned_at_ms": 1_790_000_000_000,
            }
        self.pins_revision = 1

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "owner_author_id": OWNER_ID}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        ids = {str(m["id"]) for m in answer["messages"]} if isinstance(answer["messages"], list) else set()
        return {**answer, "dismissed": [one for one in READ_DONE if one in ids]}


# Every message row in the list, drawn or folded: its read run under Fold read, as well as `ROWS_JS`'s look.
RUNS_JS = """() => [...document.getElementById('discord-log').children].filter((li) => li.matches('li[data-id]'))
    .map((li) => ({id: li.getAttribute('data-id'), run: li.getAttribute('data-read-run'),
                   archived: li.getAttribute('data-archived') === 'true', noise: li.getAttribute('data-noise') === 'true',
                   unreadReplies: li.hasAttribute('data-unread-replies')}))"""

# No row mid-animation and none lit by a landing, so what is read is the row's resting look.
AT_REST_JS = """() => [...document.querySelectorAll('#discord-log > li[data-id]')]
    .every((li) => li.getAnimations().length === 0 && li.getAttribute('data-landed') !== 'true')"""


def read_mode(desk: Desk, mode: str) -> None:
    """Turn the read mode to `mode` with the menu's own button, which steps through the modes."""
    page = desk.page
    for _ in range(4):
        if page.evaluate(f"() => document.getElementById('todo-filter').dataset.readMode === '{mode}'"):
            break
        page.evaluate("() => document.getElementById('action-menu-open').click()")
        desk.wait_for("() => { const b = document.getElementById('todo-filter'); const r = b.getBoundingClientRect();"
                      " return r.width > 0 && r.height > 0; }", "the read-mode button did not appear in the menu")
        before = page.evaluate("() => document.getElementById('todo-filter').dataset.readMode")
        page.evaluate("() => document.getElementById('todo-filter').click()")
        desk.wait_for(f"() => document.getElementById('todo-filter').dataset.readMode !== '{before}'",
                      "the read-mode button did not step")
        if page.evaluate("() => { const b = document.getElementById('todo-filter'); const r = b.getBoundingClientRect();"
                         " return r.width > 0 && r.height > 0; }"):
            page.evaluate("() => document.getElementById('action-menu-open').click()")
    desk.wait_for(f"() => document.getElementById('todo-filter').dataset.readMode === '{mode}'", f"the read mode never became {mode}")


def in_list(script: str, list_id: str) -> str:
    """`script`, which reads Main's list, reading the list `list_id` instead (the right column's, `side-log`)."""
    return script.replace("'discord-log'", f"'{list_id}'").replace("#discord-log", f"#{list_id}")


# The pins load on their own read: every pinned message drawn says so before a row's look is read.
PINS_DRAWN_JS = ("() => " + " && ".join(
    f"(!document.querySelector(\"#discord-log > li[data-id='{pid}']\")"
    f" || document.querySelector(\"#discord-log > li[data-id='{pid}']\").getAttribute('data-pinned') === 'true')"
    for pid in READ_PINS))


def look_now(desk: Desk, list_id: str = "discord-log") -> Json:
    """`ROWS_JS` over `list_id` once its rows are at rest and its pins drawn."""
    desk.wait_for(in_list(PINS_DRAWN_JS, list_id), "the pinned messages were never drawn pinned")
    desk.wait_for(in_list(AT_REST_JS, list_id), "the rows never came to rest")
    desk.settled()
    found: Json = desk.page.evaluate(in_list(ROWS_JS, list_id))
    return found


def check_look(desk: Desk, found: Json, where: str, selected: bool, want: tuple[str, ...]) -> dict[str, bool]:
    """Every row of `want` drawn, each at its read state's look; answers which are drawn read, the reader's
    own row left out (it is back at full strength whatever it is)."""
    drawn = sorted(str(row["id"]) for row in rows_of(found))
    desk.check(drawn == sorted(want), f"{where}: the rows drawn are {drawn}, not {sorted(want)}")
    wrong = look_mismatches(found, where, selected)
    desk.check(not wrong, "the read look does not follow the read state:\n  " + "\n  ".join(wrong))
    return {str(row["id"]): row["rowGrey"] == "1" for row in rows_of(found) if not row["on"]}


def check_fold_agrees(desk: Desk, looks: dict[str, bool], where: str, list_id: str = "discord-log") -> int:
    """Under Fold read, a row is folded into a read run exactly when it was drawn read; answers the runs."""
    read_mode(desk, "fold")
    desk.wait_for(in_list(AT_REST_JS, list_id), f"{where}: the rows never came to rest under Fold read")
    runs: list[Json] = desk.page.evaluate(in_list(RUNS_JS, list_id))
    wrong: list[str] = []
    for row in runs:
        rid = str(row["id"])
        if rid not in looks:
            continue
        folded = row["run"] in ("head", "member")
        if folded != looks[rid]:
            wrong.append(f"{rid} is {'folded' if folded else 'not folded'} but drawn {'read' if looks[rid] else 'unread'}"
                         f" (archived {row['archived']}, noise {row['noise']})")
    desk.check(not wrong, f"{where}: Fold read and the read look disagree:\n  " + "\n  ".join(wrong))
    heads = sum(1 for row in runs if row["run"] == "head")
    read_mode(desk, "show")
    return heads


def shoot_from_top(desk: Desk, name: str, list_id: str = "discord-log") -> None:
    """A still of `list_id` from its first row, where the thread's rows are, for review."""
    desk.page.evaluate(f"() => document.querySelector('#{list_id} > li[data-id]').scrollIntoView({{block: 'start'}})")
    desk.settled()
    desk.shot(name)


def pick_view(desk: Desk, view: str, count: int) -> None:
    page = desk.page
    if page.evaluate("() => document.getElementById('thread-select').value") != view:
        page.select_option("#thread-select", view)
    desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-view') === '{view}'"
                  f" && document.querySelectorAll('#discord-log > li[data-id]').length === {count}", f"{view} did not open")


def read_state_walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int, scheme: str,
                    touch: bool) -> str:
    """`#2885`: in Main, All, All with the thread selected and the thread itself, every row looks read exactly
    when it is read, and Fold read folds exactly the rows drawn read."""
    api = ReadStateApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    everyone = tuple(str(m["id"]) for m in api.messages)
    main_rows = tuple(one for one in everyone if one not in READ_IN_THREAD[1:])
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-readstate-") as profile:
            if touch:
                context = chromium.launch_persistent_context(
                    profile, headless=True, executable_path=args.browser_executable,
                    viewport={"width": width, "height": height}, color_scheme="light" if scheme == "light" else "dark",
                    device_scale_factor=2.625, is_mobile=True, has_touch=True,
                )
            else:
                context = chromium.launch_persistent_context(
                    profile, headless=True, executable_path=args.browser_executable,
                    viewport={"width": width, "height": height}, color_scheme="light" if scheme == "light" else "dark",
                )
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, f"{label}-read-state", width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length > 0", "the channel did not open")
            if not touch:
                page.mouse.move(5, height - 5)
            read_mode(desk, "show")

            pick_view(desk, "main", len(main_rows))
            main_looks = check_look(desk, look_now(desk), "Main", False, main_rows)
            shoot_from_top(desk, "r1-main")
            pick_view(desk, "flat", len(everyone))
            all_looks = check_look(desk, look_now(desk), "All", False, everyone)
            shoot_from_top(desk, "r2-all")

            # The thread selected by the strip of its newest reply (unread, so the focus the press leaves on it
            # changes nothing), the pointer off the rows: its archived message and the owner's read reply are
            # read as they rest.
            strip = page.locator(f"#discord-log > li[data-id='{READ_IN_THREAD[3]}'] > .thread-strip")
            strip.scroll_into_view_if_needed()
            if touch:
                strip.tap()
            else:
                strip.click()
                page.mouse.move(5, height - 5)
            desk.wait_for(f"() => document.getElementById('discord-log').getAttribute('data-focus-thread') === '{READ_THREAD}'",
                          "the strip did not select its thread")
            found = look_now(desk)
            within = sorted(str(row["id"]) for row in rows_of(found) if row["within"])
            desk.check(within == sorted(READ_IN_THREAD), f"the selected thread's rows are {within}")
            selected_looks = check_look(desk, found, "All with the thread selected", True, everyone)
            shoot_from_top(desk, "r3-all-thread-selected")
            # `#2920`: the mark for the thread; at the list's end, at rest, no row under a chip or the mark.
            check_mark(desk, "the read-state thread selected", selected_name(desk), compact=touch)
            check_nothing_covered(desk, "All with the thread selected, mid-list at rest")
            page.evaluate("() => { const a = document.getElementById('scroll-area'); a.scrollTop = a.scrollHeight; }")
            desk.wait_for("() => document.getElementById('jump-newest').hidden", "the list did not reach its end")
            desk.wait_for(AT_REST_JS, "the rows never came to rest at the list's end")
            desk.settled()
            check_nothing_covered(desk, "All with the thread selected, at the list's end")
            desk.shot("r3-end-thread-selected")
            if touch:
                # A phone's keyboard up over the channel's box (as Chrome on Android resizes for it,
                # tests/reply_keyboard_clutter_browser.py): the mark stands down with the jump chips.
                page.tap("#channel-compose-text")
                page.set_viewport_size({"width": width, "height": height - KEYBOARD_PX})
                desk.wait_for("() => document.documentElement.getAttribute('data-keyboard') === 'open'",
                              "the keyboard did not come up over the channel's box")
                desk.wait_for("() => getComputedStyle(document.getElementById('thread-focus-mark')).display === 'none'",
                              "the mark stayed up over the box being typed in")
                desk.settled()
                desk.shot("r3-keyboard-up")
                page.evaluate("() => document.activeElement && document.activeElement.blur()")
                page.set_viewport_size({"width": width, "height": height})
                desk.wait_for("() => document.documentElement.getAttribute('data-keyboard') !== 'open'"
                              " && getComputedStyle(document.getElementById('thread-focus-mark')).display !== 'none'",
                              "the keyboard went down and the mark did not come back")
            selected_runs = check_fold_agrees(desk, selected_looks, "All with the thread selected")
            # The strip again lets go (Esc does too: the strips' walk checks it).
            if touch:
                strip.tap()
            else:
                strip.click()
                page.mouse.move(5, height - 5)
            desk.wait_for("() => !document.getElementById('discord-log').hasAttribute('data-focus-thread')",
                          "the strip again did not let go")
            all_runs = check_fold_agrees(desk, all_looks, "All")

            # The thread itself, by its Thread(N).
            page.locator(f"#discord-log > li[data-id='{READ_IN_THREAD[0]}'] .thread-badge").click()
            desk.wait_for("() => !document.getElementById('thread-heading').hidden"
                          f" && document.getElementById('thread-card').getAttribute('data-thread') === '{READ_THREAD}'"
                          f" && document.querySelectorAll('#discord-log > li[data-id]').length === {len(READ_IN_THREAD)}",
                          "Thread(N) did not open the thread")
            if not touch:
                page.mouse.move(5, height - 5)
            thread_looks = check_look(desk, look_now(desk), "the thread", False, READ_IN_THREAD)
            shoot_from_top(desk, "r4-thread")
            thread_runs = check_fold_agrees(desk, thread_looks, "the thread")
            page.click("#thread-back")
            desk.wait_for("() => document.getElementById('thread-select').value === 'flat'", "Back did not come to All")
            pick_view(desk, "main", len(main_rows))
            main_runs = check_fold_agrees(desk, main_looks, "Main")
            walks = "Main, All, All with the thread selected and the thread"
            runs = f"{main_runs}, {all_runs}, {selected_runs} and {thread_runs} runs"

            # At a desk, the thread in the right column of two (`#229 desktop-two-column`), opened from its card.
            if not touch:
                page.keyboard.press("Control+4")
                desk.wait_for("() => document.getElementById('thread-select').value === 'columns'"
                              " && document.getElementById('side-column').getClientRects().length > 0"
                              f" && !!document.querySelector(\"#side-cards > li[data-id='{READ_THREAD}'] .side-card-open\")",
                              "a real Ctrl+4 did not bring two columns")
                page.click(f"#side-cards > li[data-id='{READ_THREAD}'] .side-card-open")
                desk.wait_for("() => document.querySelectorAll('#side-log > li[data-id]').length >= 3",
                              "the card did not open its thread in the right column")
                page.mouse.move(5, height - 5)
                side = look_now(desk, "side-log")
                drawn = tuple(str(row["id"]) for row in rows_of(side))
                desk.check(set(READ_IN_THREAD[1:]) <= set(drawn) <= set(READ_IN_THREAD),
                           f"the right column is not the thread: {drawn}")
                side_looks = check_look(desk, side, "the right column's thread", False, drawn)
                shoot_from_top(desk, "r5-right-column-thread", "side-log")
                side_runs = check_fold_agrees(desk, side_looks, "the right column's thread", "side-log")
                walks += " and the right column's thread"
                runs += f", {side_runs} in the right column"

            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            read = sorted(rid for rid, drained in all_looks.items() if drained)
            return (f"{version} at {width}x{height}, {scheme}, read state: rows {read} drawn read and every other row "
                    f"unread, in {walks}; Fold read folds exactly those ({runs})")
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == "__main__":
    raise SystemExit(main())
