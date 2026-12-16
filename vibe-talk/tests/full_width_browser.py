#!/usr/bin/env python3
"""Full-width messages on a phone, and the unclassified banner (`#3221 vibe-talk-full-width-messages`).

The owner's threaded agent message in All touched neither edge of his iPhone, because the
agent was classified as other and the centred third-party inset took 24px off each side.
This walk serves the checked-out page with the shared fake API: a thread holding an
unclassified Slack agent, a person, the coding agent, the owner and a deliberately chosen
other bot, plus a reply by pointer. At iPhone 16 width (393x852, by touch) and on a
1280x800 desk, in dark and light, it measures All, Main and the drilled-in thread.

On the phone the agent, the person and the unclassified bot touch both edges with the
thread strip's coloured bar on the edge itself, while only the owner's row and the
deliberate other bot stay narrower. The reply arrow keeps its deliberate gutter. The walk
also counts real characters per line from Chromium's own ranges, taps the banner in the
thread, and classifies the bot in the who-is-who list that tap opens, so the banner's
click is proved by the row it settles rather than by a screen merely showing.

Pass --screenshots DIR to keep All, the thread and Settings at each size and scheme.
"""

from __future__ import annotations

import argparse
import os
import statistics
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import offline_cache_browser as fixture
from offline_cache_browser import OWNER_ID, TOKEN, FakeApi, Json, check, handler_for, said
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

LONG = ("The overnight coordinator finished the release lane and every check it ran came back green, "
        "so the only thing still standing between this build and the phones is a person reading the "
        "summary closely enough to catch the one sentence that does not match what the logs actually "
        "say about the cache, the queue, and the thread that nobody has answered since Friday. ") * 2
UNKNOWN: Json = {"author": "bridge-agent", "author_id": "U0UNKNOWN1", "author_is_bot": True}
OTHERBOT: Json = {"author": "welcome-bot", "author_id": "U0OTHERBOT1", "author_is_bot": True}
SIZES = (("iphone16-dark", 393, 852, "dark", True), ("iphone16-light", 393, 852, "light", True),
         ("desktop-dark", 1280, 800, "dark", False), ("desktop-light", 1280, 800, "light", False))


class WidthApi(FakeApi):
    """One thread with every speaker in it, as a Slack channel that names only the coding agent."""

    def __init__(self) -> None:
        super().__init__()
        root: Json = {"id": "spaces/A/threads/one", "root_message_id": "201", "is_root": True,
                      "reply_count": 5, "reply_count_exact": True}
        reply = {**root, "is_root": False}
        self.messages = [
            said(0, "My own main-channel note. " + LONG, "me"),
            {**said(1, "Thread root from the unclassified agent. " + LONG, "coder"), **UNKNOWN, "thread": root},
            {**said(2, "Threaded agent message. " + LONG, "coder"), **UNKNOWN, "thread": reply},
            {**said(3, "Confirmed human in the thread. " + LONG, "human"), "thread": reply},
            {**said(4, "Coding agent in the thread. " + LONG, "coder"), "thread": reply},
            {**said(5, "My threaded reply. " + LONG, "me"), "thread": reply},
            {**said(6, "Deliberate other bot. " + LONG, "coder"), **OTHERBOT, "thread": reply},
            said(7, "Coding agent answering by pointer. " + LONG, "coder", "200"),
        ]
        self.threads = [{"id": root["id"], "root": self.messages[1], "title": "Release lane",
                         "reply_count": 5, "reply_count_exact": True,
                         "updated_at": self.messages[6]["timestamp"]}]

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "owner_author_id": OWNER_ID,
                "coding_agent_ids": ["1000000000000000001"], "coding_agents_named_only": True,
                "chat_provider_name": "Slack"}


MEASURE = """(listId) => {
  const list = document.getElementById(listId);
  const rows = [...list.querySelectorAll(':scope > li[data-id]')].filter(li => li.getClientRects().length);
  const lines = (li) => {
    const body = li.querySelector('.body');
    if (!body) return {counts: [], bodyLeft: 0, bodyRight: 0, bodyWidth: 0};
    const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
    let node; const found = new Map();
    while (node = walker.nextNode()) {
      if (!node.textContent.trim()) continue;
      for (let i = 0; i < node.textContent.length; i++) {
        const range = document.createRange(); range.setStart(node, i); range.setEnd(node, i + 1);
        const rect = range.getBoundingClientRect(); if (!rect.width && !rect.height) continue;
        const key = Math.round(rect.top * 2) / 2;
        found.set(key, (found.get(key) || 0) + 1);
      }
    }
    const r = body.getBoundingClientRect();
    return {counts: [...found.entries()].sort((a, b) => a[0] - b[0]).map(e => e[1]),
            bodyLeft: r.left, bodyRight: r.right, bodyWidth: r.width};
  };
  return {width: innerWidth, overflow: document.documentElement.scrollWidth - innerWidth,
    rows: rows.map(li => { const r = li.getBoundingClientRect(); const s = getComputedStyle(li);
      const strip = li.querySelector(':scope > .thread-strip:not([hidden])');
      const sr = strip ? strip.getBoundingClientRect() : null;
      const banner = li.querySelector(':scope > .unclassified-banner:not([hidden])');
      const author = li.querySelector(':scope > .meta > .msg-author');
      const chip = li.querySelector('.thread-badge');
      return {id: li.dataset.id, who: li.dataset.who, reply: li.dataset.isReply,
        left: r.left, right: r.right, width: r.width,
        paddingLeft: parseFloat(s.paddingLeft), paddingRight: parseFloat(s.paddingRight),
        stripLeft: sr ? sr.left : null, stripHit: sr ? sr.width : null,
        stripBar: strip ? parseFloat(getComputedStyle(strip, '::before').width) : null,
        bannerHeight: banner ? banner.getBoundingClientRect().height : null,
        bannerTop: banner ? banner.getBoundingClientRect().top - r.top : null,
        pill: author ? getComputedStyle(author, '::after').content : null,
        chipRight: chip && chip.getClientRects().length ? chip.getBoundingClientRect().right : null,
        ...lines(li)}; })};
}"""


def num(row: Json, key: str) -> float:
    value = row.get(key)
    check(isinstance(value, (int, float)), f"{key} is {value!r} in {row!r}")
    assert isinstance(value, (int, float))
    return float(value)


def rows_of(found: Json) -> dict[str, Json]:
    rows = found.get("rows")
    assert isinstance(rows, list)
    return {str(row["id"]): row for row in rows if isinstance(row, dict)}


def chars_per_line(row: Json) -> float:
    """The median full line, from Chromium's ranges; the last line is a remainder, not a measure."""
    counts = row.get("counts")
    assert isinstance(counts, list) and len(counts) > 2
    full = [float(one) for one in counts[:-1] if isinstance(one, (int, float))]
    return float(statistics.median(full))


def settled(page: Page) -> None:
    page.evaluate("() => new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))")


def measure(page: Page, list_id: str = "discord-log") -> Json:
    found: Json = page.evaluate(MEASURE, list_id)
    return found


def check_phone(found: Json, where: str, view: str) -> str:
    rows = rows_of(found)
    check(num(found, "overflow") <= 0.5, f"{where} {view}: the page scrolls sideways")
    notes = []
    for row_id, who in (("202", "unknown"), ("203", "human"), ("204", "coder")):
        if row_id not in rows:
            continue
        row = rows[row_id]
        check(row.get("who") == who, f"{where} {view}: {row_id} is {row.get('who')!r}, not {who}")
        check(num(row, "left") <= 0.5 and num(row, "right") >= 392.5,
              f"{where} {view}: {who} runs {num(row, 'left')}..{num(row, 'right')} of 393")
        notes.append(f"{who} {chars_per_line(row):.0f} chars/line, body {num(row, 'bodyWidth'):.0f}px "
                     f"starting {num(row, 'bodyLeft'):.1f}px in")
    for row_id, who in (("205", "me"), ("206", "bot")):
        if row_id in rows:
            row = rows[row_id]
            check(row.get("who") == who and num(row, "left") > 1 and num(row, "right") < 392,
                  f"{where} {view}: {who} lost its narrower row: {num(row, 'left')}..{num(row, 'right')}")
    if "202" in rows:
        banner = rows["202"]
        check(num(banner, "bannerHeight") >= 48, f"{where} {view}: the banner is not a touch target")
        check(num(banner, "bannerTop") < 20, f"{where} {view}: the banner is not at the top")
    if "203" in rows:
        check("person" in str(rows["203"].get("pill")), f"{where} {view}: a person wears no pill")
    if view == "all":
        for row_id in ("202", "203", "204"):
            row = rows[row_id]
            check(num(row, "stripLeft") <= 0.5, f"{where}: {row_id}'s strip is not on the edge")
            check(num(row, "stripHit") >= 22, f"{where}: the strip lost its hit box")
            check(num(row, "bodyLeft") >= num(row, "stripBar"),
                  f"{where}: {row_id}'s words start under the coloured bar")
            check(num(row, "paddingLeft") <= 12.5,
                  f"{where}: All's left lane went back to the hit box: {num(row, 'paddingLeft')}px")
            if row.get("chipRight") is not None:
                check(num(row, "chipRight") <= num(row, "right") + 0.5, f"{where}: a chip leaves its row")
        # The deliberate exceptions: a reply arrow keeps its gutter, on the left only.
        check(num(rows["207"], "left") > 40 and num(rows["207"], "right") >= 392.5,
              f"{where}: the reply arrow lost its gutter or its right edge")
        check(chars_per_line(rows["202"]) >= 47,
              f"{where}: the unclassified agent reads at {chars_per_line(rows['202'])} chars/line")
    return "; ".join(notes)


def check_desk(found: Json, where: str, view: str) -> str:
    rows = rows_of(found)
    check(num(found, "overflow") <= 0.5, f"{where} {view}: the page scrolls sideways")
    if "202" in rows and "204" in rows:
        check(abs(num(rows["202"], "left") - num(rows["204"], "left")) < 0.5,
              f"{where} {view}: unknown does not take the agent's desk frame")
        check(num(rows["203"], "left") > num(rows["204"], "left") + 1,
              f"{where} {view}: a desk lost the person's inset")
        return (f"unknown and coder both start {num(rows['202'], 'left'):.0f}px in, a person "
                f"{num(rows['203'], 'left'):.0f}px, {chars_per_line(rows['202']):.0f} chars/line")
    return "the reading column holds"


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int,
         scheme: str, touch: bool) -> str:
    api = WidthApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-width-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height},
                color_scheme="light" if scheme == "light" else "dark",
                device_scale_factor=3 if touch else 1, is_mobile=touch, has_touch=touch)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            # The welcome bot is deliberately another bot; nobody has classified the bridge agent.
            page.add_init_script(
                "localStorage.setItem('vibe-talk.voice.identities', JSON.stringify({'U0OTHERBOT1': 'bot'}));")
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            page.wait_for_function("() => document.querySelectorAll('#discord-log > li[data-id]').length >= 8")
            if page.evaluate("() => document.getElementById('thread-select').value") != "flat":
                page.select_option("#thread-select", "flat")
            page.wait_for_function("() => document.getElementById('discord-log').dataset.view === 'flat'")
            page.evaluate("() => document.querySelector(\"#discord-log > li[data-id='201']\")"
                          ".scrollIntoView({block: 'start'})")
            settled(page)
            judged = check_phone if touch else check_desk
            notes = [f"All: {judged(measure(page), label, 'all')}"]
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-all.png"))
            # Main holds the root; the same speaker rules draw it there.
            page.select_option("#thread-select", "main")
            page.wait_for_function("() => document.querySelector(\"#discord-log > li[data-id='201']\")"
                                   " && !document.querySelector(\"#discord-log > li[data-id='202']\")")
            settled(page)
            main = rows_of(measure(page))
            check(main["201"].get("who") == "unknown" and main["201"].get("bannerHeight") is not None,
                  f"{label}: Main's unclassified root lost its banner")
            if touch:
                check(num(main["201"], "left") <= 0.5 and num(main["201"], "right") >= 392.5,
                      f"{label}: Main's unclassified root is narrower")
            # Drill into the thread from All, as the owner did.
            page.select_option("#thread-select", "flat")
            page.wait_for_function("() => document.querySelector(\"#discord-log > li[data-id='202']\")")
            page.evaluate("() => document.querySelector(\"#discord-log > li[data-id='201'] .thread-badge\").click()")
            page.wait_for_function("() => String(document.getElementById('thread-select').value)"
                                   ".startsWith('thread:')")
            page.wait_for_function("() => document.querySelector(\"#discord-log > li[data-id='206']\")")
            settled(page)
            notes.append(f"thread: {judged(measure(page), label, 'thread')}")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-thread.png"))
            # The banner's tap, in the thread: Settings, who is who open, this account focused.
            page.locator("#discord-log > li[data-id='202'] > .unclassified-banner").click()
            page.wait_for_function("() => !document.getElementById('screen-settings').hidden")
            picker = page.locator("#identity-list select[data-author-id='U0UNKNOWN1']")
            picker.wait_for(state="visible")
            check(picker.input_value() == "unknown",
                  f"{label}: the picker presents {picker.input_value()!r} nobody chose")
            check(bool(page.evaluate("() => document.activeElement?.getAttribute('data-author-id')"
                                     " === 'U0UNKNOWN1'")),
                  f"{label}: the banner did not land on the account's picker")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-settings.png"))
            picker.select_option("coder")
            page.wait_for_function("() => document.querySelector(\"#discord-log > li[data-id='202']\")"
                                   "?.dataset.who === 'coder'")
            page.locator("#close-settings").click()
            settled(page)
            after = rows_of(measure(page))
            check(after["202"].get("bannerHeight") is None,
                  f"{label}: the banner stayed after the bot was classified")
            notes.append("the banner opened who is who on the account, and classifying it settled the row")
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{label} at {width}x{height}: " + "; ".join(notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help="directory holding the page to serve")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per state into")
    args = parser.parse_args()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    with sync_playwright() as playwright:
        for label, width, height, scheme, touch in SIZES:
            print(walk(playwright.chromium, args, label, width, height, scheme, touch))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
