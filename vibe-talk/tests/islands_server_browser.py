#!/usr/bin/env python3
"""Islands fill through the REAL server's `around` route (`#2426 vibe-talk-sparse-loading-program`, R2).

islands_browser.py walks the page's islands against a fake API; this walk proves the reads that fill
a seam reach the shipped server binary's own timeline route, which answers them from the server's
own copy of the channel.

The server is the release binary on a loopback port with `--fake-discord` as its only fake (a
throwaway store and message cache, serving on, `backfill = "full"`), one for both screen sizes.
Through the test-only fake-seed route it seeds 1,200 top-level messages half a minute apart. The
server's own full-history walk, asked to read the channel next, brings them into its copy (a
caller's step back is rows only; a walk proves its stretch page by page); the walk waits until the
server says it holds the whole history and the real route answers around reads of every stretch
whole (conditions, not clocks).

The view is Main: the server's copy keeps Main's order, so an around read there answers a stretch
(Discord's All keeps none, and answers the target alone). At 412x915 (dark, touch) and 1280x800
(light) it asserts, by counting:

  stepping back with the "Older messages" control breaks the reader's island off from the newest
  window: exactly one seam stands, saying "N messages not loaded", and the rows held never pass the
  newest window + the island + two pages + 30 (150/150 on a phone, 200/200 on a desk);
  every seam stands in a blank of one medium message's height (`#2867`: min(actual height, the
  median measured row height), named by the seam and drawn as a dashed box (`#2426` R5b HEIGHT:
  its place exactly the blank, the row gap its own bottom padding, the words centred inside it),
  a centre tap filling with the read row moving at most 0.5 px a frame and 0 px net, and an
  uncounted seam born at the chunk;
  a gap whose edges the copy proves adjacent (an exact 0) closes with the reader below it moving
  at most 0.5 px on every frame, the count alone closing it (fills held at the page); a copy's 0
  that may hold fewer (the same link, the layout answers' `total_exact` struck false) keeps its
  seam saying no number, never "0+ messages"; at the largest type size the words fit inside the
  box, which keeps its height;
  Newest lands on the newest message with ZERO timeline requests (counted at the page's route);
  scrolling up from the newest to the seam fills it through the real route: every one of the page's
  `around` reads (below=50, above=0) is answered 200 with `around.held` true, and the seam narrows
  until it closes with no hole; the row being read moves at most 1.0 px on every frame of every fill.

Positioning: the scroll owner re-asserts its held row for a while after each landing and puts back
a programmatic scroll write made inside that window, so the walk waits until nothing has written the
list's scroll position for 12 frames before it scrolls (as islands_browser.py does).

Negative control: `--web-root DIR` serves another page build (main before R2) over the same real
server; no seam ever stands, and the walk fails.

Needs a release build (`cargo build --release`); `--binary PATH` runs another. `--screenshots DIR`
keeps a PNG per stage.
"""

from __future__ import annotations

import argparse
import json
import mimetypes
import re
import socket
import subprocess
import time
import urllib.parse
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, NamedTuple

import browser_scratch
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, Page, Request, Response, Route

ROOT = Path(__file__).resolve().parent.parent
CHANNEL = "100000000000000001"
READ_TOKEN = "islands-server-read-token-not-a-real-credential"
WRITE_TOKEN = "islands-server-write-token-not-a-real-credential"
THREAD_ID = "walk-islands-thread"
TOTAL = 1200
PAGE = 50
FILL = ("a channel message long enough to wrap over a couple of lines on a phone, as the owner's lists "
        "look when several agents report at once. ")
# Steps back taken past the first break-off, so later break-offs join the one seam.
STEPS_PAST_BREAK = 3
# The largest message type size, as Settings bounds it (`MAX_MSG_SCALE` in core/settings/bounds.ts).
MAX_MSG_SCALE = 150
MAX_STEPS = 18
# Generous condition timeouts for a hot host (rule 346): every wait ends on its condition.
WAIT_S = 90.0
# The server's walk of the whole history, at 50 reads a minute: the hang backstop for it.
HISTORY_WAIT_S = 600.0
TIMELINE = re.compile(r"/api/v1/channels/[^/]+/timeline\?")
# `#2426` R5b: the channel layout route (R5a), which counts a gap the page could not count itself.
LAYOUT = re.compile(r"/api/v1/channels/[^/]+/layout\?")
# Every island seam standing: its edges ("older|newer"), its words, and whether a fill is on its way.
SEAM_GAPS_JS = """() => [...document.querySelectorAll('#discord-log > li.island-gap')].map((li) => ({
  key: li.getAttribute('data-island-gap') || '', words: (li.textContent || '').trim(), busy: li.getAttribute('aria-busy') === 'true' }))"""
# Whether every island seam standing says a number (the count asked of the server has landed), with one at least.
SEAMS_COUNTED_JS = """() => { const seams = [...document.querySelectorAll('#discord-log > li.island-gap')];
  return seams.length > 0 && seams.every((li) => /^\\d+\\+? messages? not loaded$/.test((li.textContent || '').trim())); }"""
# `#2867`: every island seam's blank — its drawn height, the height it names, its button's height and
# offset inside it — beside one medium message's height (the median measured height of the held rows
# standing, the page's own rule: placed cards and seams are not held rows).
SEAM_BLANKS_JS = """() => {
  const heights = [...document.querySelectorAll('#discord-log > li[data-id]')]
    .filter((li) => !li.hasAttribute('data-server-hit'))
    .map((li) => li.getBoundingClientRect().height).filter((h) => h > 0).sort((a, b) => a - b);
  const median = heights.length ? Math.round(heights[Math.floor(heights.length / 2)]) : 84;
  const seams = [...document.querySelectorAll('#discord-log > li.island-gap')].map((li) => {
    const r = li.getBoundingClientRect();
    const button = li.querySelector('.island-gap-line');
    const b = button ? button.getBoundingClientRect() : null;
    const style = button ? getComputedStyle(button) : null;
    return { key: li.getAttribute('data-island-gap') || '', words: (li.textContent || '').trim(),
      count: li.getAttribute('data-gap-count') || '', blank: li.getAttribute('data-gap-blank') || '',
      height: r.height, top: r.top, left: r.left, width: r.width,
      buttonHeight: b ? b.height : null, buttonTop: b ? b.top - r.top : null,
      buttonBottom: b ? b.bottom - r.top : null,
      borderStyle: style ? style.borderTopStyle : null,
      borderRadius: style ? parseFloat(style.borderTopLeftRadius) : null,
      font: style ? parseFloat(style.fontSize) : null,
      wordsFit: button ? button.scrollHeight <= button.clientHeight + 1 : null };
  });
  return { median, seams };
}"""
# Whether the point (x, y) lands on the first island seam's button (the whole blank is the tap target).
SEAM_TAP_JS = """([x, y]) => { const hit = document.elementFromPoint(x, y);
  return !!hit && !!hit.closest && !!hit.closest('li.island-gap .island-gap-line'); }"""

Json = dict[str, object]

CENSUS_JS = """() => {
  const list = document.getElementById('discord-log');
  const ids = [...list.querySelectorAll(':scope > li[data-id]')].flatMap((li) =>
    (li.getAttribute('data-ids') || li.getAttribute('data-id') || '').split(' ').filter(Boolean));
  const seams = [...list.querySelectorAll(':scope > li.island-gap')].map((li) => li.textContent.trim());
  return { ids, seams };
}"""

# The row being read: the first message row whose top is at or below the band's top.
READING_JS = """() => {
  const area = document.getElementById('scroll-area');
  const top = area.getBoundingClientRect().top;
  for (const li of document.querySelectorAll('#discord-log > li[data-id]')) {
    const r = li.getBoundingClientRect();
    if (r.top >= top - 0.5 && r.height > 0) return { id: li.getAttribute('data-id'), top: r.top };
  }
  return null;
}"""

# Every frame's top of one row while armed, to judge a fill by its worst frame.
ARM_JS = """(id) => { window.__islandProbe = { id, tops: [], on: true };
  const sample = () => { const p = window.__islandProbe; if (!p.on) return;
    const li = document.querySelector(`#discord-log > li[data-id="${p.id}"]`);
    p.tops.push(li ? li.getBoundingClientRect().top : null); requestAnimationFrame(sample); };
  requestAnimationFrame(sample); }"""
DISARM_JS = "() => { const p = window.__islandProbe; p.on = false; return p.tops; }"

# Counts every write to the list's scroll position, for `quiet`.
WRITES_JS = r"""() => { if (window.__scrollWrites !== undefined) return; window.__scrollWrites = 0;
  const area = document.getElementById('scroll-area');
  const desc = Object.getOwnPropertyDescriptor(Element.prototype, 'scrollTop');
  Object.defineProperty(area, 'scrollTop', { configurable: true,
    get() { return desc.get.call(this); },
    set(v) { window.__scrollWrites += 1; desc.set.call(this, v); } }); }"""

SEAM_TOP_JS = ("() => { const s = document.querySelector('#discord-log > li.island-gap'); "
               "return s ? s.getBoundingClientRect().top : null; }")
AT_FOOT_JS = ("() => { const a = document.getElementById('scroll-area'); "
              "return a.scrollHeight - a.scrollTop - a.clientHeight < 4; }")
# `#2545`: a reader's scroll starts with their hand (a wheel); a bare scroll is the page's own.
SCROLL_BY_JS = ("(dy) => { const a = document.getElementById('scroll-area'); a.dispatchEvent(new WheelEvent('wheel', {deltaY: 0, bubbles: true})); a.scrollTop += dy; "
                "a.dispatchEvent(new Event('scroll')); }")
NOT_LOADED = re.compile(r"^(\d+) messages? not loaded$")


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    with socket.socket() as probe:
        probe.bind(("127.0.0.1", 0))
        return int(probe.getsockname()[1])


def call(base: str, method: str, path: str, token: str, body: Json | None = None) -> Json:
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(base + path, data=data, method=method)
    request.add_header("Authorization", f"Bearer {token}")
    if data:
        request.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(request, timeout=30) as response:
        parsed: Json = json.loads(response.read() or b"null")
        return parsed


def frames(page: Page, n: int = 2) -> None:
    for _ in range(n):
        page.evaluate("() => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)))")


def pump(page: Page, condition: Callable[[], bool], why: str) -> None:
    """Frames until `condition()` holds, with the hang backstop as the deadline."""
    deadline = time.monotonic() + WAIT_S
    while not condition():
        check(time.monotonic() < deadline, why)
        frames(page, 1)


def settle(page: Page) -> None:
    """Until the list's ids and seams stop changing for a few frames (a step's draw and its break-off)."""
    last = None
    still = 0
    for _ in range(400):
        now = page.evaluate(CENSUS_JS)
        key = (len(now["ids"]), tuple(now["seams"]))
        if key == last:
            still += 1
            if still >= 4:
                return
        else:
            still = 0
        last = key
        frames(page, 1)
    raise AssertionError("the list never settled")


def quiet(page: Page) -> None:
    """Until nothing has written the list's scroll position for 12 frames: after a landing the scroll
    owner re-asserts the row it held for a while and puts back a programmatic write made inside that
    window. The walk positions after it."""
    page.evaluate(WRITES_JS)
    last = -1
    still = 0
    for _ in range(600):
        count = int(page.evaluate("() => window.__scrollWrites"))
        if count == last:
            still += 1
            if still >= 12:
                return
        else:
            still = 0
        last = count
        frames(page, 1)


def worst_move(tops: list[float | None], baseline: float) -> float:
    present = [top for top in tops if top is not None]
    check(len(present) == len(tops), "the row being read left the list mid-fill")
    return max((abs(top - baseline) for top in present), default=0.0)


def query_of(url: str) -> dict[str, list[str]]:
    return urllib.parse.parse_qs(urllib.parse.urlsplit(url).query)


def is_around(url: str) -> bool:
    return "around" in query_of(url)


class Census(NamedTuple):
    """The message ids the list holds, oldest first, and the words of each seam standing in it."""

    ids: list[str]
    seams: list[str]


class Server:
    """One throwaway release server with `--fake-discord`, its seeded channel and its base URL."""

    def __init__(self, work: Path, binary: Path) -> None:
        self.port = free_port()
        self.base = f"http://127.0.0.1:{self.port}"
        self.work = work
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{self.port}"\n'
            '[discord]\nbot_token = "islands-server-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            # The whole history, walked at the fastest pace the setting allows.
            f'[message_cache]\nenabled = true\nserve = true\nbackfill = "full"\nfull_reads_per_minute = 50\n'
            f'path = "{work}/cache.sqlite3"\n')
        self.log = (work / "server.log").open("wb")
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"), "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + WAIT_S
        while True:
            try:
                call(self.base, "GET", "/healthz", READ_TOKEN)
                break
            except Exception:
                check(self.process.poll() is None, f"the server exited: {self.log_tail()}")
                check(time.monotonic() < deadline, f"the server did not come up: {self.log_tail()}")
                time.sleep(0.25)
        now = int(time.time() * 1000)
        # Oldest first, half a minute apart, the newest half a minute ago. The oldest heads a thread:
        # the fake says its channel has threads once one is seeded, and the page keeps its islands
        # (and reads the timeline route) only for a channel that has them. Main lists the root.
        self.ids = [self.seed({"author": "release-lane", "text": f"Message {k}. " + FILL * (1 + k % 3),
                               "at_ms": now - (TOTAL - k) * 30_000,
                               **({"thread_id": THREAD_ID, "thread_root": True} if k == 0 else {})})
                    for k in range(TOTAL)]

    def seed(self, body: Json) -> str:
        answer = call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/fake-seed", WRITE_TOKEN, body)
        return str(answer["id"])

    def timeline(self, query: str, token: str) -> Json:
        return call(self.base, "GET", f"/api/v1/channels/{CHANNEL}/timeline?{query}", token)

    def fill_copy(self) -> str:
        """Bring the channel into the server's copy by its own full-history walk (asked to read this
        channel next), wait until the server says it holds the whole history, and then until the real
        route answers around reads of every stretch whole: every 100th message with 50 each way, in
        order, up to the newest window (which the page reads as its newest pages)."""
        call(self.base, "POST", f"/api/v1/channels/{CHANNEL}/history/prioritize", WRITE_TOKEN)
        deadline = time.monotonic() + HISTORY_WAIT_S
        while True:
            history = call(self.base, "GET", f"/api/v1/channels/{CHANNEL}/history", READ_TOKEN)
            if history.get("complete") is True:
                break
            check(time.monotonic() < deadline, f"the server never held the channel's whole history: {history}")
            time.sleep(0.25)
        targets = range(PAGE, TOTAL - 2 * PAGE, 2 * PAGE)
        for at in targets:
            want = self.ids[at - PAGE:at + PAGE + 1]
            deadline = time.monotonic() + WAIT_S
            while True:
                answer = self.timeline(f"view=main&around={self.ids[at]}&below={PAGE}&above={PAGE}", READ_TOKEN)
                messages = answer.get("messages")
                got = [str(m.get("id")) for m in messages if isinstance(m, dict)] if isinstance(messages, list) else []
                around = answer.get("around")
                if isinstance(around, dict) and around.get("held") is True and got == want:
                    break
                check(time.monotonic() < deadline,
                      f"the server's copy never answered the stretch around message {at} whole: {around}, {len(got)} messages")
                time.sleep(0.25)
        return (f"the server holds the channel's whole history; around reads answer its oldest "
                f"{targets[-1] + PAGE + 1} messages whole, {len(targets)} stretches")

    def log_tail(self) -> str:
        self.log.flush()
        return (self.work / "server.log").read_text(errors="replace")[-2000:]

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)
        self.log.close()


def serve_page_from(page: Page, web_root: Path) -> None:
    """Serve every non-API path from the page build in `web_root` (another page over the same server)."""
    root = web_root.resolve()

    def from_dir(route: Route) -> None:
        path = urllib.parse.urlsplit(route.request.url).path
        if path.startswith("/api/"):
            route.fallback()
            return
        relative = "voice.html" if path in ("/", "") else path.lstrip("/")
        target = (root / relative).resolve()
        if root not in target.parents or not target.is_file():
            route.fulfill(status=404, body="")
            return
        route.fulfill(status=200, body=target.read_bytes(), headers={
            "Content-Type": mimetypes.guess_type(target.name)[0] or "application/octet-stream",
            "Cache-Control": "no-store"})

    page.route("**/*", from_dir)


class Walk:
    """One browser corner: every timeline request the page sends, in order, and its around answers;
    an around read can be held at the page while the walk notes the row being read."""

    def __init__(self, page: Page, server: Server, tag: str, shots: Path | None,
                 fresh: Callable[[str], tuple[BrowserContext, Page]] | None = None) -> None:
        self.page, self.server, self.tag, self.shots = page, server, tag, shots
        # `#2426` R5b: a fresh browser profile of the same corner, for a leg that must be a link's first landing
        # (a second link in one profile can take the reply-jump walk instead, `#2620`).
        self.fresh = fresh
        self.sent: list[str] = []
        # `#2426` R5b: every layout request the page sends, in order (the gap counts' reads).
        self.layout_sent: list[str] = []
        self.finished = 0
        self.answers: list[tuple[str, int, object]] = []
        self.holding = False
        self.held: list[Route] = []
        # Whether the per-frame probe is armed, and how many around reads went out while it was.
        self.armed = False
        self.under_probe = 0
        self.errors: list[str] = []
        page.on("request", self.on_request)
        page.on("requestfinished", self.on_finished)
        page.on("requestfailed", self.on_finished)
        page.on("response", self.on_response)
        page.on("pageerror", lambda error: self.errors.append(str(error)))
        page.route(TIMELINE, self.hold_around)

    def on_request(self, request: Request) -> None:
        if TIMELINE.search(request.url):
            self.sent.append(request.url)
        if LAYOUT.search(request.url):
            self.layout_sent.append(request.url)

    def on_finished(self, request: Request) -> None:
        if TIMELINE.search(request.url):
            self.finished += 1

    def on_response(self, response: Response) -> None:
        if TIMELINE.search(response.url) and is_around(response.url):
            try:
                body = response.json()
            except Exception:
                body = None
            self.answers.append((response.url, response.status, body.get("around") if isinstance(body, dict) else None))

    def hold_around(self, route: Route) -> None:
        around = is_around(route.request.url)
        if self.holding and around:
            self.held.append(route)
            return
        if around and self.armed:
            self.under_probe += 1
        route.fallback()

    def release(self) -> None:
        self.holding = False
        if self.armed:
            self.under_probe += len(self.held)
        for route in self.held:
            route.fallback()
        self.held.clear()

    def refuse(self) -> int:
        """Refuse every around read held at the page, as a server answering an error would, and let
        later reads through again. Returns how many were refused."""
        self.holding = False
        refused = len(self.held)
        for route in self.held:
            route.fulfill(status=500, content_type="application/json", body="{}")
        self.held.clear()
        return refused

    def landed(self) -> None:
        """Every timeline request sent has finished, and the list has settled after them."""
        pump(self.page, lambda: self.finished >= len(self.sent), f"{self.tag}: a timeline read never finished")
        settle(self.page)

    def census(self) -> Census:
        raw = self.page.evaluate(CENSUS_JS)
        return Census([str(one) for one in raw["ids"]], [str(one) for one in raw["seams"]])

    def layout_access(self) -> list[str]:
        """The server's own access lines for the layout route, oldest first (its log, as the fixture writes it)."""
        self.server.log.flush()
        text = (self.server.work / "server.log").read_text(errors="replace")
        return [line for line in text.splitlines() if "vibe_talk::access" in line and f'/channels/{CHANNEL}/layout"' in line]

    def seams(self, page: Page | None = None) -> list[dict[str, object]]:
        return list((page or self.page).evaluate(SEAM_GAPS_JS))

    def check_counts(self, label: str) -> list[str]:
        """`#2426` R5b: every island seam standing says how many messages lie between its edges, exactly as seeded
        (the copy holds the whole history, so no "+"); a seam with an edge the walk did not seed is left alone."""
        index = {one: at for at, one in enumerate(self.server.ids)}
        said = []
        for seam in self.seams():
            older, _, newer = str(seam["key"]).partition("|")
            if older not in index or newer not in index:
                continue
            want = index[newer] - index[older] - 1
            words = f"{want} {'message' if want == 1 else 'messages'} not loaded"
            check(seam["words"] == words, f"{self.tag}: {label}: the seam {seam['key']} says {seam['words']!r}, not {words!r}")
            said.append(words)
        return said

    def check_blanks(self, label: str, page: Page | None = None) -> float:
        """`#2867` + `#2426` R5b HEIGHT: every island seam standing draws its blank at one medium
        message's height (these gaps' actual heights all pass the cap), names that height, and
        draws it as a dashed box with a row's radius: the button fills the blank but for the row
        gap the box keeps as its own bottom padding (0.5rem), so its top is the seam's top and
        its foot stands that padding above the seam's foot. Returns the medium height judged."""
        raw = (page or self.page).evaluate(SEAM_BLANKS_JS)
        median = float(raw["median"])
        seams = list(raw["seams"])
        check(bool(seams), f"{self.tag}: {label}: no seam stood to judge a blank by")
        for seam in seams:
            height = float(seam["height"])
            check(abs(height - median) <= 1.0,
                  f"{self.tag}: {label}: seam {seam['key']} stands {height:.1f} px, not one medium message ({median:.0f} px)")
            check(height >= 48, f"{self.tag}: {label}: seam {seam['key']} is under one tap target: {height:.1f} px")
            check(str(seam["blank"]) == str(round(height)) or abs(float(seam["blank"] or 0) - height) <= 1.0,
                  f"{self.tag}: {label}: seam {seam['key']} names blank {seam['blank']!r} but stands {height:.1f} px")
            check(seam["buttonHeight"] is not None and abs(float(seam["buttonTop"] or 0)) <= 1.0
                  and abs(float(seam["buttonBottom"] or 0) - (height - 8)) <= 1.5,
                  f"{self.tag}: {label}: seam {seam['key']} button stands {seam['buttonTop']}..{seam['buttonBottom']} "
                  f"in its {height:.1f} px blank, not the box over its row gap")
            check(seam["borderStyle"] == "dashed" and float(seam["borderRadius"] or 0) > 0,
                  f"{self.tag}: {label}: seam {seam['key']} is not a dashed box with a row's radius: "
                  f"border {seam['borderStyle']!r}, radius {seam['borderRadius']}")
        return median

    def shot(self, stage: str) -> None:
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"{self.tag}-{stage}.png"))

    def run(self) -> list[str]:
        page, tag = self.page, self.tag
        notes: list[str] = []
        page.goto(f"{self.server.base}/?c={CHANNEL}&v=main", wait_until="load")
        browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 5",
                                 f"{tag}: the channel did not open")
        view = page.evaluate("() => { const s = document.getElementById('thread-select'); return s ? s.value : null; }")
        check(view == "main", f"{tag}: the deep link opened view {view!r}, not Main")
        self.landed()
        phone = bool(page.evaluate("() => (document.getElementById('scroll-area').clientWidth || 0) < 600"))
        newest_rows, island_rows = (150, 150) if phone else (200, 200)
        limit = newest_rows + island_rows + 2 * PAGE + 30

        # 1. Step back with the "Older messages" control until the island breaks off, and on a little.
        broke_at = None
        most = 0
        for step in range(MAX_STEPS):
            asked = len(self.sent)
            page.locator("#load-older").click()
            pump(page, lambda: len(self.sent) > asked, f"{tag}: step {step} back asked for no older page")
            self.landed()
            census = self.census()
            held = len(census.ids)
            most = max(most, held)
            check(held <= limit, f"{tag}: step {step}: {held} messages held, over the budgets ({limit}), "
                                 f"{len(census.seams)} seams standing")
            if census.seams and broke_at is None:
                broke_at = step
            if broke_at is not None and step >= broke_at + STEPS_PAST_BREAK:
                break
        census = self.census()
        check(broke_at is not None, f"{tag}: {MAX_STEPS} steps back ({len(census.ids)} held) never broke off: no seam stood")
        check(len(census.seams) == 1, f"{tag}: {len(census.seams)} seams stand, not one: {census.seams}")
        seam = NOT_LOADED.match(census.seams[0])
        check(seam is not None, f"{tag}: the seam says {census.seams[0]!r}")
        assert seam is not None
        index = {one: at for at, one in enumerate(self.server.ids)}
        held_ids = [one for one in census.ids if one in index]
        check([index[one] for one in held_ids] == sorted(index[one] for one in held_ids), f"{tag}: held rows out of order")
        # `#2426` R5b: the break-off's own count (the page let those messages go) is the seeded number between its edges.
        broke_said = self.check_counts("break-off")
        check(len(broke_said) == 1, f"{tag}: the break-off's seam was not checked against the seeded order: {self.seams()}")
        broke_median = self.check_blanks("break-off")
        notes.append(f"scroll-back: broke off at step {broke_at}, {len(census.ids)} held (most {most}, limit {limit}), "
                     f"one seam {census.seams[0]!r} in a {broke_median:.0f} px blank (one medium message)")
        self.shot("1-far-back")

        # 2. Newest from the far-back island: no timeline request, the newest message at the foot.
        page.evaluate("() => { const a = document.getElementById('scroll-area'); a.dispatchEvent(new WheelEvent('wheel', {deltaY: 0, bubbles: true})); a.scrollTop = a.scrollHeight * 0.1; "
                      "a.dispatchEvent(new Event('scroll')); }")
        frames(page, 3)
        quiet(page)
        self.landed()
        before = len(self.sent)
        jump = page.locator("#jump-newest")
        if jump.is_visible():
            jump.click()
        else:
            page.keyboard.press("End")
        browser_waits.wait_until(page, AT_FOOT_JS, f"{tag}: Newest did not reach the foot")
        settle(page)
        last = page.evaluate("() => { const rows = document.querySelectorAll('#discord-log > li[data-id]'); "
                             "return rows.length ? rows[rows.length - 1].getAttribute('data-id') : null; }")
        check(last == self.server.ids[-1], f"{tag}: the newest row is {last}, not {self.server.ids[-1]}")
        newest_reads = self.sent[before:]
        check(not newest_reads, f"{tag}: Newest sent {len(newest_reads)} timeline requests: {newest_reads[:3]}")
        census = self.census()
        check(len(census.seams) == 1, f"{tag}: at the newest, seams {census.seams}")
        seam = NOT_LOADED.match(census.seams[0])
        assert seam is not None
        before_fill = int(seam.group(1))
        notes.append("Newest from far back: at the newest message with 0 timeline requests")
        self.shot("2-newest")

        # 3. Up from the newest to the seam: it fills through the real route from the newer side. Every
        # around read is held at the page until the row being read is noted and the per-frame probe
        # armed, whether the walk's scroll asked for it or the page did after a landing; one that goes
        # out while a landing is still settling lands under that landing's probe.
        start = len(self.sent)
        answers_from = len(self.answers)
        counts = [before_fill]
        worst = 0.0
        fills = 0
        self.holding = True
        for _ in range(60):
            census = self.census()
            if not census.seams and not self.held:
                break
            if not self.held:
                quiet(page)
            if not self.held:
                seam_top = page.evaluate(SEAM_TOP_JS)
                check(seam_top is not None, f"{tag}: the seam left the list")
                area_top = page.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top")
                # The seam just above the band, the reader below it: it fills from below.
                page.evaluate(SCROLL_BY_JS, (seam_top - area_top) - 200)
                waited = 0
                while not self.held and waited < 300:
                    frames(page, 1)
                    waited += 1
                if not self.held:
                    continue
            frames(page, 2)
            reading = page.evaluate(READING_JS)
            check(reading is not None, f"{tag}: no row on screen below the seam")
            page.evaluate(ARM_JS, reading["id"])
            self.armed = True
            self.release()
            self.landed()
            frames(page, 2)
            worst = max(worst, worst_move(page.evaluate(DISARM_JS), reading["top"]))
            self.armed = False
            self.holding = True
            fills += 1
            census = self.census()
            if census.seams:
                now = NOT_LOADED.match(census.seams[0])
                counts.append(int(now.group(1)) if now else -1)
        self.release()
        arounds = [url for url in self.sent[start:] if is_around(url)]
        answers = self.answers[answers_from:]
        check(bool(arounds), f"{tag}: reaching the seam sent no around read")
        asks = sorted({(query_of(url).get("below", [""])[0], query_of(url).get("above", [""])[0]) for url in arounds})
        check(asks == [(str(PAGE), "0")], f"{tag}: the fills from the newer side asked (below, above) {asks}")
        check(len(answers) == len(arounds), f"{tag}: {len(arounds)} around reads sent, {len(answers)} answered")
        check(self.under_probe == len(arounds), f"{tag}: {len(arounds)} around reads, {self.under_probe} under the probe")
        refused = [(status, around) for _, status, around in answers
                   if status != 200 or not isinstance(around, dict) or around.get("held") is not True]
        check(not refused, f"{tag}: the real route answered around reads {refused[:3]}")
        census = self.census()
        check(not census.seams, f"{tag}: the seam never closed: {census.seams} (counts {counts})")
        held_ids = [one for one in census.ids if one in index]
        positions = [index[one] for one in held_ids]
        check(positions == list(range(positions[0], positions[0] + len(positions))),
              f"{tag}: a hole stands where the seam closed ({len(positions)} rows, {positions[0]}..{positions[-1]})")
        check(positions[-1] == TOTAL - 1, f"{tag}: the newest message left the list during the fills")
        check(worst <= 1.0, f"{tag}: a fill moved the row being read {worst:.2f} px")
        check(not self.errors, f"{tag}: the page threw: {self.errors}")
        notes.append(f"up to the seam: {len(arounds)} around reads (below={PAGE}, above=0), each answered 200 held by the "
                     f"real route; seam {' -> '.join(str(c) for c in counts)} -> closed, no hole; "
                     f"row being read moved at most {worst:.2f} px on any frame, every read under the probe ({fills} landings)")
        self.shot("3-filled")
        notes += self.count_legs()
        notes += self.height_legs()
        return [f"{tag}: {note}" for note in notes]

    def link_to(self, target: str, page: Page | None = None, view: str = "main") -> None:
        """Open a link to message `target` of the channel's `view` (a page load, as a link from elsewhere is)."""
        page = page or self.page
        page.goto(f"{self.server.base}/?c={CHANNEL}&v={view}&m=discord:{CHANNEL}:{target}", wait_until="load")
        browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{target}\"]')",
                                 f"{self.tag}: the link to {target} did not land its row")
        settle(page)

    def count_legs(self) -> list[str]:
        """`#2426` R5b: the gaps the page cannot count itself (a link's island, those a reload restores) show the count
        the server's copy gives, asked once per gap's edges; a gap it cannot count keeps its words with no number."""
        page, tag = self.page, self.tag
        notes: list[str] = []
        # 4. A link to a far message: an island of its own, whose gaps the page never held; counted by the server.
        before = len(self.layout_sent)
        served_before = len(self.layout_access())
        self.link_to(self.server.ids[TOTAL // 3])
        # A Main link island's seam stands above its stretch, beyond the band the landing centred:
        # it is counted only once the reader reaches it (the measure margin). Scroll it to the
        # band's middle with its fill held at the page, so the count is judged on the seam the
        # link made, before any fill narrows it.
        self.holding = True
        seam_box = page.evaluate(SEAM_BLANKS_JS)["seams"][0]
        area_top = page.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top")
        band = page.evaluate("() => document.getElementById('scroll-area').clientHeight")
        page.evaluate(SCROLL_BY_JS, (float(seam_box["top"]) - float(area_top)) - float(band) / 2)
        quiet(page)
        browser_waits.wait_until(
            page,
            "() => { const seams = [...document.querySelectorAll('#discord-log > li.island-gap')];"
            " return seams.length > 0 && seams.every((li) => /^\\d+$/.test(li.getAttribute('data-gap-count') || '')); }",
            f"{tag}: after the link, a seam stayed without a count: {self.seams()}")
        reads = self.layout_sent[before:]
        standing = len(self.seams())
        check(len(reads) <= 2 * standing, f"{tag}: {len(reads)} layout reads for {standing} seams (at most one per edge)")
        views = {query_of(one).get("view", ["?"])[0] for one in reads}
        check(all(query_of(one).get("limit") == ["1"] for one in reads) and len(views) == 1 and views <= {"main", "flat"},
              f"{tag}: the layout reads were not one entry each, in the one view the link opened: {reads[:2]}")
        asked = len(self.layout_sent)
        for delta in (240, -480, 240):
            page.mouse.wheel(0, delta)
            frames(page, 4)
        settle(page)
        check(len(self.layout_sent) == asked, f"{tag}: scrolling asked {len(self.layout_sent) - asked} more layout reads")
        # The server's own count of them: one access line per read the page sent, each answered 200.
        served = self.layout_access()[served_before:]
        check(len(served) == len(reads), f"{tag}: the server logged {len(served)} layout reads, the page sent {len(reads)}")
        check(all("status=200" in line for line in served), f"{tag}: a layout read was not answered 200: {served[:2]}")
        fields = re.findall(r'(served_from|read_reason|read_view|read_cursor)="([^"]*)"', served[0]) if served else []
        self.release()
        self.landed()
        browser_waits.wait_until(page, SEAMS_COUNTED_JS, f"{tag}: after the link, a seam stayed without a count: {self.seams()}")
        settle(page)
        said = self.check_counts("link")
        notes.append(f"link: {standing} seams, {said}, from {len(reads)} layout reads (one entry per edge, view={','.join(sorted(views)) or 'none'}), the server's "
                     f"access log {len(served)} lines, all 200 ({', '.join(f'{k}={v}' for k, v in fields)}), none added by scrolling")
        self.shot("4-link-counted")
        # 4b. `#2867`: the counted seams stand in their blanks, and a tap in the blank fills without
        # moving the row being read. Scroll the first seam to the band's middle, then tap the blank's
        # centre under the per-frame probe. The scroll's own fill must not land first, and which way
        # it would have moved the seam is sub-pixel luck: the page fills from the side the reader
        # stands on (`sideTowardReader` compares the seam's top with the band's middle), so a seam
        # scrolled exactly to that middle fills from its newer side or its older one according to
        # how the scroll position rounded. A newer fill lands below the seam and leaves it standing
        # where it was, but an older one puts a whole page between the reader and the seam, which
        # pushes it screens below the band and leaves nothing on screen to tap. So this leg holds
        # the scroll's fill at the page and refuses it, the way islands_browser.py leg 1a reaches a
        # tappable seam: the seam falls back to "tap to load", scrolling does not retry a failed
        # fill, and the tap is the only thing that can fill it. Releasing the held read instead
        # would not do — the click would meet a fill already out and ask nothing, so the leg would
        # pass with no click handler at all.
        link_median = self.check_blanks("link")
        seam_box = page.evaluate(SEAM_BLANKS_JS)["seams"][0]
        wanted_key = str(seam_box["key"])
        area_top = page.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top")
        band = page.evaluate("() => document.getElementById('scroll-area').clientHeight")
        self.holding = True
        page.evaluate(SCROLL_BY_JS, (float(seam_box["top"]) - float(area_top)) - float(band) / 2)
        pump(page, lambda: bool(self.held), f"{tag}: link: reaching the seam asked no fill to refuse")
        refused_fills = self.refuse()
        browser_waits.wait_until(
            page,
            f"""() => {{ const s = document.querySelector('#discord-log > li[data-island-gap="{wanted_key}"]');
              return !!s && s.getAttribute('aria-busy') !== 'true' && /tap to load$/.test((s.textContent || '').trim()); }}""",
            f"{tag}: link: the refused seam never fell back to tap to load: {self.seams()}")
        quiet(page)
        self.landed()
        seam_box = page.evaluate(SEAM_BLANKS_JS)["seams"][0]
        check(str(seam_box["key"]) == wanted_key,
              f"{tag}: link: the seam standing is {seam_box['key']}, not the refused {wanted_key}")
        before_count = str(seam_box["count"])
        seam_key = str(seam_box["key"])
        cx = float(seam_box["left"]) + float(seam_box["width"]) / 2
        cy = float(seam_box["top"]) + float(seam_box["height"]) / 2
        check(page.evaluate(SEAM_TAP_JS, [cx, float(seam_box["top"]) + 3]),
              f"{tag}: link: a tap 3 px into the blank does not land on the seam's button: {seam_box}")
        check(page.evaluate(SEAM_TAP_JS, [cx, cy]),
              f"{tag}: link: a tap at the blank's centre does not land on the seam's button: {seam_box}")
        reading = page.evaluate(READING_JS)
        check(reading is not None, f"{tag}: link: no row on screen to hold through the tap fill")
        page.evaluate(ARM_JS, reading["id"])
        page.mouse.click(cx, cy)
        browser_waits.wait_until(
            page,
            f"""() => {{ const s = document.querySelector('#discord-log > li[data-island-gap="{seam_key}"]');
              return !s || (s.getAttribute('data-gap-count') || '') !== '{before_count}'; }}""",
            f"{tag}: link: the tap fill never landed (seam {seam_key} still says {before_count})")
        self.landed()
        frames(page, 2)
        tops = [t for t in page.evaluate(DISARM_JS) if t is not None]
        check(bool(tops), f"{tag}: link: the probe saw no frames of the tap fill")
        worst_tap = worst_move(tops, float(reading["top"]))
        net_tap = float(tops[-1]) - float(reading["top"])
        check(worst_tap <= 0.5, f"{tag}: link: the tap fill moved the row being read {worst_tap:.2f} px on a frame")
        check(round(net_tap) == 0, f"{tag}: link: the tap fill left the row being read {net_tap:.2f} px from where it stood (net move is not 0)")
        self.check_blanks("link tap fill")
        notes.append(f"link blank: seams at one medium message ({link_median:.0f} px) as dashed boxes, the box its button; "
                     f"the scroll's fill refused ({refused_fills} read(s)), so the seam stood saying tap to load, and "
                     f"a centre tap filled seam {seam_key} from {before_count} with the read row moving at most "
                     f"{worst_tap:.2f} px a frame and {net_tap:.2f} px net")
        self.shot("4b-link-tap")
        # 5. No count to give: a refused layout read (an old server) and a null total (serving off) keep the words.
        # Each in a fresh profile of this corner, so its link is a first landing (`#2620`: a second link in one
        # profile can take the reply-jump walk and never land, which is not what this leg is about).
        assert self.fresh is not None
        for leg, answer in (("404", {"status": 404, "content_type": "application/json", "body": "{}"}),
                            ("null total", {"status": 200, "content_type": "application/json", "body": json.dumps({
                                "channel_id": CHANNEL, "view": "main", "total": None, "total_exact": False, "newer": 0,
                                "more_before": False, "reaches_start": False, "as_of": None, "authors": [],
                                "entries": {"ids": [], "created_ms": [], "length_utf16": [], "lines": [], "author": [], "flags": []}})})):
            hits: list[str] = []

            def refusing(answer: dict[str, object], hits: list[str]) -> Callable[[Route], None]:
                # One parameter only: Playwright passes (route, request) to a handler that takes two.
                def refuse(route: Route) -> None:
                    hits.append(route.request.url)
                    route.fulfill(**answer)  # type: ignore[arg-type]
                return refuse
            refuse = refusing(answer, hits)
            context, other = self.fresh(leg.replace(" ", "-"))
            try:
                other.route(LAYOUT, refuse)
                self.link_to(self.server.ids[TOTAL // 6 if leg == "404" else TOTAL // 8], other)
                browser_waits.wait_until(other, "() => document.querySelectorAll('#discord-log > li.island-gap').length > 0",
                                         f"{tag}: {leg}: no seam stood after the link")
                # As in leg 4, a Main link island's seam is counted only once reached: scroll it to
                # the band's middle so its (refused) layout read is asked.
                seam_box = other.evaluate(SEAM_BLANKS_JS)["seams"][0]
                area_top = other.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top")
                band = other.evaluate("() => document.getElementById('scroll-area').clientHeight")
                other.evaluate(SCROLL_BY_JS, (float(seam_box["top"]) - float(area_top)) - float(band) / 2)
                quiet(other)
                pump(other, lambda: len(hits) > 0, f"{tag}: {leg}: no layout read was asked")
                settle(other)
                frames(other, 12)
                seams = self.seams(other)
                uncounted = [seam for seam in seams if not re.search(r"\d", str(seam["words"]))]
                check(bool(uncounted), f"{tag}: {leg}: every seam has a number: {seams}")
                check(all(seam["words"] in ("Messages not loaded", "Loading messages…") for seam in uncounted),
                      f"{tag}: {leg}: a seam with no count says {[seam['words'] for seam in uncounted]}")
                check(not any(re.search(r"\b0 messages|NaN|undefined", str(seam["words"])) for seam in seams),
                      f"{tag}: {leg}: a seam says 0, NaN or undefined: {seams}")
                # `#2867`: with no count to give, the seam is still born at the chunk, never a crease.
                self.check_blanks(leg, other)
                if self.shots is not None:
                    other.screenshot(path=str(self.shots / f"{self.tag}-5-uncounted-{leg.replace(' ', '-')}.png"))
            finally:
                context.close()
            notes.append(f"{leg}: {len(hits)} layout reads refused; the uncounted seams kept {sorted({str(s['words']) for s in uncounted})}")
        # 6. A reload opens the channel at its newest (the link is not kept in the address), where no gap stands:
        # nothing restored to count, and no seam with a wrong number.
        page.reload(wait_until="load")
        browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 5",
                                 f"{tag}: the reload did not open the channel")
        self.landed()
        frames(page, 20)
        after = self.seams()
        if after:
            # A restored seam is counted once the reader reaches it (the measure margin), as in
            # leg 4: scroll it to the band's middle and let its count land before judging it.
            seam_box = page.evaluate(SEAM_BLANKS_JS)["seams"][0]
            area_top = page.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top")
            band = page.evaluate("() => document.getElementById('scroll-area').clientHeight")
            page.evaluate(SCROLL_BY_JS, (float(seam_box["top"]) - float(area_top)) - float(band) / 2)
            quiet(page)
            self.landed()
            browser_waits.wait_until(page, SEAMS_COUNTED_JS, f"{tag}: reload: a seam stayed without a count: {self.seams()}")
            settle(page)
            after = self.seams()
        self.check_counts("reload")
        notes.append(f"reload: the channel reopened at its newest with {len(after)} seam(s) standing"
                     f"{' (' + ', '.join(str(seam['words']) for seam in after) + ')' if after else ''}")
        return notes

    def stays_put(self, label: str, moved: float) -> float:
        """`#2426` R5b HEIGHT (liaison 1435): the row being read, below the box, moves at most 0.5 px
        on any frame of the change judged; returns the worst frame, for the note."""
        check(moved <= 0.5, f"{self.tag}: {label}: the row being read moved {moved:.2f} px on a frame")
        return moved

    def reader_below_box(self, other: Page, label: str) -> tuple[str, float]:
        """Scroll so the first seam's box stands just above the band and return the row being read
        below it (its id and top) — where a change of the box's height would move the reader
        without its hold."""
        seam_box = other.evaluate(SEAM_BLANKS_JS)["seams"][0]
        area_top = float(other.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top"))
        bottom = float(seam_box["top"]) + float(seam_box["height"])
        other.evaluate(SCROLL_BY_JS, bottom - area_top + 40)
        frames(other, 3)
        quiet(other)
        reading = other.evaluate(READING_JS)
        box = other.evaluate(SEAM_BLANKS_JS)["seams"]
        check(reading is not None and bool(box)
              and float(reading["top"]) >= float(box[0]["top"]) + float(box[0]["height"]) - 0.5,
              f"{self.tag}: {label}: the reader {reading} is not below the box {box}")
        return str(reading["id"]), float(reading["top"])

    def height_legs(self) -> list[str]:
        """`#2426` R5b HEIGHT (liaison 1373): an exact 0 closing, a copy's 0 saying no number, and
        the largest type size; each in a fresh profile of the corner, so a red at an earlier leg
        cannot hide their numbers (liaison 1435)."""
        tag = self.tag
        notes: list[str] = []
        assert self.fresh is not None
        index = {one: at for at, one in enumerate(self.server.ids)}

        # The newest window's oldest row, as a link's cold open in All draws it: the newer edge of
        # the topmost seam a far link leaves (the gap between its island and the window).
        context, other = self.fresh("height-probe")
        try:
            self.link_to(self.server.ids[TOTAL // 4], other, view="flat")
            browser_waits.wait_until(other, "() => document.querySelectorAll('#discord-log > li.island-gap').length > 0",
                                     f"{tag}: height probe: All drew no seam: {self.seams(other)}")
            settle(other)
            newer_edges = [str(seam["key"]).partition("|")[2] for seam in self.seams(other)]
            newest_edge = max(newer_edges, key=lambda one: index.get(one, -1))
            check(newest_edge in index, f"{tag}: height probe: the newest window's oldest row {newest_edge} is not a seeded message")
        finally:
            context.close()
        adjacent = self.server.ids[index[newest_edge] - 1]

        # 7. An exact 0: a link to the message just older than the newest window lands it alone in
        # All, with a gap to the newest window that holds nothing. The reader stands below the box;
        # its count (held until then) proves the edges adjacent, and the gap closes with the reader
        # moving at most 0.5 px on every frame; every fill after the link's own read is held at the
        # page until after, so the count alone closes it.
        context, other = self.fresh("exact-0")
        try:
            held_layout: list[Route] = []
            held_around: list[Route] = []
            holding = {"layout": True, "around": True, "passed": 0}

            def hold_layout(route: Route) -> None:
                if holding["layout"]:
                    held_layout.append(route)
                else:
                    route.fallback()

            def hold_around(route: Route) -> None:
                if is_around(route.request.url) and holding["around"] and holding["passed"] >= 1:
                    held_around.append(route)
                    return
                if is_around(route.request.url):
                    holding["passed"] += 1
                route.fallback()

            other.route(LAYOUT, hold_layout)
            other.route(TIMELINE, hold_around)
            served_before = len(self.layout_access())
            self.link_to(adjacent, other, view="flat")
            pump(other, lambda: len(held_layout) > 0, f"{tag}: exact 0: no layout read was asked")
            quiet(other)
            settle(other)
            keys = [str(seam["key"]) for seam in self.seams(other)]
            check(keys == [f"{adjacent}|{newest_edge}"], f"{tag}: exact 0: the seams are {keys}")
            self.check_blanks("exact 0, before its count", other)
            reading_id, reading_top = self.reader_below_box(other, "exact 0")
            other.evaluate(ARM_JS, reading_id)
            holding["layout"] = False
            for route in held_layout:
                route.fallback()
            pump(other, lambda: not other.evaluate(SEAM_GAPS_JS), f"{tag}: exact 0: the seam never closed: {self.seams(other)}")
            frames(other, 4)
            moved = self.stays_put("an exact 0 closing the box above the reader",
                                   worst_move(other.evaluate(DISARM_JS), reading_top))
            fills_held = len(held_around)
            holding["around"] = False
            for route in held_around:
                route.fallback()
            settle(other)
            frames(other, 8)
            check(not other.evaluate(SEAM_GAPS_JS), f"{tag}: exact 0: the seam came back: {self.seams(other)}")
            ids = other.evaluate(CENSUS_JS)["ids"]
            check(adjacent in ids and newest_edge in ids and ids.index(newest_edge) == ids.index(adjacent) + 1,
                  f"{tag}: exact 0: {adjacent} and {newest_edge} are not drawn one after the other")
            served = self.layout_access()[served_before:]
            check(len(served) >= 2 and all("status=200" in line for line in served), f"{tag}: exact 0: the server logged {served[:2]}")
            if self.shots is not None:
                other.screenshot(path=str(self.shots / f"{tag}-7-exact-0-closed.png"))
        finally:
            context.close()
        notes.append(f"exact 0: a link to {adjacent} (just older than the newest window's {newest_edge}) left one box between them; "
                     f"{len(served)} layout reads (200) proved them adjacent and the gap closed, the reader below it moving at most "
                     f"{moved:.2f} px; {fills_held} fill read(s) held at the page until after, so the count alone closed it")

        # 8. A copy's 0 that may hold fewer: the same link, with the layout answers' `total_exact`
        # struck false (the copy may lack what lies between, so the count is a floor of 0). The
        # seam stands saying no number — never "0+ messages" — priced at nothing, so at the
        # tap-target floor; the shrink to it, above the reader, moves them at most 0.5 px.
        context, other = self.fresh("inexact-0")
        try:
            layout_hits: list[str] = []
            held_around = []
            holding = {"around": True, "passed": 0}

            def strike_exact(route: Route) -> None:
                layout_hits.append(route.request.url)
                response = route.fetch()
                body = response.json()
                body["total_exact"] = False
                route.fulfill(response=response, json=body)

            def hold_around_in(route: Route) -> None:
                if is_around(route.request.url) and holding["around"] and holding["passed"] >= 1:
                    held_around.append(route)
                    return
                if is_around(route.request.url):
                    holding["passed"] += 1
                route.fallback()

            other.route(LAYOUT, strike_exact)
            other.route(TIMELINE, hold_around_in)
            self.link_to(adjacent, other, view="flat")
            pump(other, lambda: len(layout_hits) > 0, f"{tag}: inexact 0: no layout read was asked")
            reading_id, reading_top = self.reader_below_box(other, "inexact 0")
            other.evaluate(ARM_JS, reading_id)
            pump(other, lambda: bool(other.evaluate(SEAM_BLANKS_JS)["seams"])
                 and str(other.evaluate(SEAM_BLANKS_JS)["seams"][0]["blank"]) == "48",
                 f"{tag}: inexact 0: the seam was never priced at nothing: {self.seams(other)}")
            frames(other, 4)
            moved = self.stays_put("a copy's 0 shrinking the box above the reader to its floor",
                                   worst_move(other.evaluate(DISARM_JS), reading_top))
            seam = other.evaluate(SEAM_BLANKS_JS)["seams"][0]
            check(str(seam["key"]) == f"{adjacent}|{newest_edge}", f"{tag}: inexact 0: the seam is {seam['key']}")
            # A fill the scroll started is held at the page with its read unanswered, so the seam
            # may still say it is loading; either form says no number.
            check(seam["words"] in ("Messages not loaded", "Loading messages…"),
                  f"{tag}: inexact 0: the seam says {seam['words']!r}, not no number")
            check(seam["count"] == "", f"{tag}: inexact 0: the seam names count {seam['count']!r}")
            check(abs(float(seam["height"]) - 48) <= 1.0, f"{tag}: inexact 0: the seam stands {seam['height']} px, not the tap-target floor")
            check(seam["borderStyle"] == "dashed", f"{tag}: inexact 0: the seam is not a dashed box: {seam['borderStyle']!r}")
            check(not any(re.search(r"\b0\+? messages", str(one["words"])) for one in self.seams(other)),
                  f"{tag}: inexact 0: a seam says 0: {self.seams(other)}")
            holding["around"] = False
            for route in held_around:
                route.fallback()
            settle(other)
            frames(other, 8)
            check(not any(re.search(r"\b0\+? messages|NaN|undefined", str(one["words"])) for one in self.seams(other)),
                  f"{tag}: inexact 0: after the fills landed a seam says 0, NaN or undefined: {self.seams(other)}")
            if self.shots is not None:
                other.screenshot(path=str(self.shots / f"{tag}-8-inexact-0.png"))
        finally:
            context.close()
        notes.append(f"inexact 0: {len(layout_hits)} layout answers with total_exact struck false left the seam standing at the "
                     f"48 px floor saying no number; the reader below it moved at most {moved:.2f} px as it shrank")

        # 9. The largest type size: the words fit inside the box, which keeps its height.
        context, other = self.fresh("large-text")
        try:
            other.add_init_script(f"try {{ localStorage.setItem('vibe-talk.voice.msg-scale', '{MAX_MSG_SCALE}'); }} catch (e) {{}}")
            self.link_to(self.server.ids[TOTAL // 5], other)
            # As in leg 4, a Main link island's seam is counted only once the reader reaches it:
            # scroll it to the band's middle so its count is asked.
            browser_waits.wait_until(other, "() => document.querySelectorAll('#discord-log > li.island-gap').length > 0",
                                     f"{tag}: large text: no seam stood after the link")
            seam_box = other.evaluate(SEAM_BLANKS_JS)["seams"][0]
            area_top = float(other.evaluate("() => document.getElementById('scroll-area').getBoundingClientRect().top"))
            band = float(other.evaluate("() => document.getElementById('scroll-area').clientHeight"))
            other.evaluate(SCROLL_BY_JS, (float(seam_box["top"]) - area_top) - band / 2)
            quiet(other)
            browser_waits.wait_until(other, SEAMS_COUNTED_JS, f"{tag}: large text: the seam was never counted: {self.seams(other)}")
            quiet(other)
            settle(other)
            other.evaluate("() => { const s = document.querySelector('#discord-log > li.island-gap'); if (s) s.scrollIntoView({block: 'center'}); }")
            frames(other, 6)
            large_median = self.check_blanks("largest type size", other)
            seam = other.evaluate(SEAM_BLANKS_JS)["seams"][0]
            font = float(seam["font"])
            check(font >= 0.82 * 16 * MAX_MSG_SCALE / 100 - 0.5, f"{tag}: large text: the seam's words are {font} px, not the largest size")
            check(seam["wordsFit"] is True, f"{tag}: large text: the words {seam['words']!r} overflow the box")
            if self.shots is not None:
                other.screenshot(path=str(self.shots / f"{tag}-9-large-text.png"))
        finally:
            context.close()
        notes.append(f"largest type size ({MAX_MSG_SCALE}%): the words {seam['words']!r} at {font:.1f} px fit inside the box, "
                     f"{large_median:.0f} px tall (one medium message at that size)")
        return notes


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    parser.add_argument("--web-root", type=Path,
                        help="serve this page build instead of the binary's own (the negative control: main's page)")
    parser.add_argument("--browser-executable", help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--screenshots", type=Path, help="directory to write the PNGs into")
    parser.add_argument("--scratch-root", type=Path, default=browser_scratch.SCRATCH_ROOT,
                        help="where the run's servers and browser profiles live (default: target/test-scratch)")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    binary: Path = args.binary
    if not binary.exists():
        raise SystemExit(f"no server binary at {binary}: cargo build --release first")
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    from playwright.sync_api import sync_playwright
    report: list[str] = []
    with browser_scratch.run_scratch("islands-server-", root=args.scratch_root) as work, sync_playwright() as pw:
        # The message cache refuses a directory other accounts can read or enter.
        (work / "server").mkdir(mode=0o700)
        server = Server(work / "server", binary)
        try:
            report.append(server.fill_copy())
            for label, (width, height), scheme in (("dark-phone", (412, 915), "dark"), ("light-desk", (1280, 800), "light")):
                def open_context(name: str, width: int = width, height: int = height, scheme: str = scheme) -> tuple[BrowserContext, Page]:
                    mobile = width < 600
                    context: BrowserContext = pw.chromium.launch_persistent_context(
                        str(work / f"profile-{name}"), headless=True, executable_path=args.browser_executable,
                        viewport={"width": width, "height": height}, device_scale_factor=2.625 if mobile else 1,
                        is_mobile=mobile, has_touch=mobile, color_scheme=scheme,  # type: ignore[arg-type]
                        timezone_id="America/New_York")
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0] if context.pages else context.new_page()
                    page.add_init_script(
                        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)});"
                        " localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
                    if args.web_root is not None:
                        serve_page_from(page, args.web_root)
                    return context, page
                context, page = open_context(label)
                try:
                    fresh = lambda leg, label=label, opener=open_context: opener(f"{label}-{leg}")  # noqa: E731
                    report += Walk(page, server, label, args.screenshots, fresh).run()
                finally:
                    context.close()
        except AssertionError:
            print(f"server log tail:\n{server.log_tail()}")
            raise
        finally:
            server.close()
    for line in report:
        print(line)
    print("islands server browser walk: ok")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
