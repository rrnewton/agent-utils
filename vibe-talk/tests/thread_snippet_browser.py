#!/usr/bin/env python3
"""The Main thread snippet uses its whole box (`#3222`).

The owner saw "herdr-chat-bridge: [devbig449 hermit …" in a rounded box that
was mostly whitespace, because the code cut the string at 38 characters while
the CSS stood ready to ellipsize at the box's real edge. This walk puts his
shape in Main — his own roots, an agent reply opening with a speaker tag, a
person's reply, an unclassified bot's — on a phone and a desk in both
schemes, and counts the characters a reader actually sees, measured from the
drawn text, against what the old cap left.
"""

from __future__ import annotations

import argparse
import json
import os
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import CHANNEL, OWNER_ID, TOKEN, FakeApi, Json, check, handler_for, said
from two_column_browser import Desk

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page, Route


AGENT_THREAD, HUMAN_THREAD = "spaces/A/threads/farm", "spaces/A/threads/queue"
LONG = ("The migration finished overnight and every worker kept its place between runs, "
        "so the queue drained by morning without a restart and the dashboard agrees with "
        "the store on every count it shows.")
SIZES = (("phone-412-dark", 412, 915, "dark", True), ("phone-412-light", 412, 915, "light", True),
         ("desk-1280-dark", 1280, 800, "dark", False), ("desk-1280-light", 1280, 800, "light", False))


class SnippetApi(FakeApi):
    """The owner's own roots in Main, answered by the agent, a person, and a stranger bot."""

    def __init__(self) -> None:
        super().__init__()
        def thread(tid, root_id, root=True):
            return {"id": tid, "root_message_id": root_id, "is_root": root,
                    "reply_count": 2, "reply_count_exact": True}
        self.messages = [
            {**said(0, "Did the migration finish, and did the workers keep their place?", "me"),
             "thread": thread(AGENT_THREAD, "200")},
            {**said(1, "[opus 5] Still going; the cache is warming.", "coder"),
             "thread": thread(AGENT_THREAD, "200", False)},
            {**said(2, f"[devbig449 hermit] {LONG}", "coder"),
             "thread": thread(AGENT_THREAD, "200", False)},
            {**said(3, "Who owns the queue dashboard now?", "me"),
             "thread": thread(HUMAN_THREAD, "203")},
            {**said(4, f"Alice does, and she rebuilt it this week. {LONG}", "human"),
             "thread": thread(HUMAN_THREAD, "203", False)},
        ]
        self.threads = [
            {"id": AGENT_THREAD, "root": self.messages[0], "title": "Migration",
             "reply_count": 2, "reply_count_exact": True,
             "updated_at": self.messages[2]["timestamp"]},
            {"id": HUMAN_THREAD, "root": self.messages[3], "title": "Queue",
             "reply_count": 1, "reply_count_exact": True,
             "updated_at": self.messages[4]["timestamp"]}]

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "owner_author_id": OWNER_ID}


VISIBLE_JS = """(root) => {
  const card = document.querySelector(`#discord-log > li[data-id="${root}"]`);
  const preview = card.querySelector('.thread-unread-preview');
  const row = card.querySelector('.thread-reply-row').getBoundingClientRect();
  const box = preview.getBoundingClientRect();
  const style = getComputedStyle(preview);
  const room = preview.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
  const canvas = document.createElement('canvas').getContext('2d');
  canvas.font = style.font;
  const text = preview.textContent;
  let seen = 0;
  while (seen < text.length && canvas.measureText(text.slice(0, seen + 1) + '…').width <= room) seen += 1;
  return {text, seen, room: Math.round(room), width: Math.round(box.width),
          row: Math.round(row.width), height: Math.round(box.height),
          label: preview.getAttribute('aria-label')};
}"""


def snippet_walk(desk: Desk, api: SnippetApi) -> None:
    del api
    page = desk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    page.select_option("#thread-select", "main")
    desk.wait_for("() => document.querySelectorAll('.thread-unread-preview:not([hidden])').length >= 2",
                  "Main drew no thread snippets")
    desk.settled()
    agent = page.evaluate(VISIBLE_JS, "200")
    human = page.evaluate(VISIBLE_JS, "203")
    desk.check(str(agent["text"]).startswith("The migration finished"),
               f"the agent snippet doesn't start with the message: {agent['text']!r}")
    desk.check("ci-bot" not in str(agent["text"]) and "hermit" not in str(agent["text"]),
               f"the speaker or the tag survived: {agent['text']!r}")
    desk.check("ci-bot" in str(agent["label"]), "the label lost who is speaking")
    desk.check(str(human["text"]).startswith("alice: "),
               f"a person's name went too, and nothing else says who they are: {human['text']!r}")
    desk.check(abs(int(agent["width"]) - int(agent["row"])) <= 1,
               f"the snippet isn't the whole box: {agent}")
    old = 38
    desk.check(int(agent["seen"]) > old,
               f"a reader sees {agent['seen']} characters, no more than the old {old}: {agent}")
    desk.shot("1-main-snippets")
    desk.notes.append(f"the agent snippet shows {agent['seen']} characters of the message in a "
                      f"{agent['width']}px box, where the old cap left {old} including "
                      f"'ci-bot: [devbig449 hermit] '; a person's name stays")


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    parser.add_argument("--screenshots", type=Path)
    return parser.parse_args()


def links(page: "Page") -> list[dict[str, object]]:
    found = page.evaluate("""() => [...document.querySelectorAll('#discuss-answer a[href*="&m="]')].map((a) => {
      const style = getComputedStyle(a);
      return {href: a.getAttribute('href'), text: a.textContent, className: a.className,
              line: style.textDecorationLine, color: style.color}; })""")
    assert isinstance(found, list)
    return found


def link_for(page: "Page", target: str) -> dict[str, object]:
    for one in links(page):
        if f":{target}:" in str(one["href"]):
            return one
    raise AssertionError(f"no summary link to {target}: {links(page)}")


def links_walk(desk: Desk, api: ThreadLinksApi) -> None:
    page = desk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length > 0",
                  "the channel did not open")
    page.locator(f'#discord-log > li[data-id="{ROOT}"] .thread-badge').first.click()
    desk.wait_for("() => !document.getElementById('thread-heading').hidden",
                  "the thread did not open")
    desk.settled()
    held = desk.rows("discord-log")
    desk.check(OLDER not in held and len(held) <= PAGE + 1,
               f"fixture: the thread loaded {held}, so the older citation isn't older than the window")
    if page.locator("#discuss-open").is_visible():
        page.click("#discuss-open")
    else:
        page.click("#action-menu-open")
        page.wait_for_selector("#discuss-menu-open", state="visible",
                               timeout=browser_waits.HANG_BACKSTOP_MS)
        page.click("#discuss-menu-open")
    page.wait_for_selector("#discuss-panel", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    desk.wait_for("() => document.getElementById('discuss-answer').textContent.includes('Farm workers')",
                  "the saved thread summary did not show")
    if page.locator("#discuss-current-head .discuss-toggle").count():
        page.locator("#discuss-current-head .discuss-toggle").click()
        page.wait_for_function(
            "() => [...document.querySelectorAll('#discuss-answer details')].every((d) => d.open)",
            timeout=browser_waits.HANG_BACKSTOP_MS)
    desk.settled()
    own, read, older, recent = (link_for(page, t) for t in (OWN, READ_ONE, OLDER, RECENT))
    desk.check("line-through" in str(own["line"]), f"the owner's link isn't crossed out: {own}")
    desk.check(own["color"] != recent["color"], f"the owner's link is the ordinary colour: {own} vs {recent}")
    desk.check("line-through" in str(read["line"]),
               f"a read target's link isn't crossed out beside an unread one: {read}")
    desk.check("line-through" not in str(older["line"]) and "line-through" not in str(recent["line"]),
               f"an unread target's link is crossed out: {older} {recent}")
    desk.shot("1-summary-in-thread")
    desk.notes.append(f"the owner's link {own['color']} crossed out, the read one crossed out, "
                      f"the unread ones plain ({recent['color']})")

    page.evaluate(f"""() => [...document.querySelectorAll('#discuss-answer a[href*="&m="]')]
      .find((x) => x.getAttribute('href').includes(':{OLDER}:')).click()""")
    desk.wait_for(f"""() => {{ const r = document.querySelector('#discord-log > li[data-id="{OLDER}"]');
      if (!r) return false; const b = r.getBoundingClientRect();
      return b.bottom > 0 && b.top < innerHeight; }}""",
                  "the older citation never landed in the thread")
    desk.settled()
    place = page.evaluate("""() => ({view: document.getElementById('thread-select').value,
      heading: !document.getElementById('thread-heading').hidden,
      panel: !document.getElementById('discuss-panel').hidden,
      summary: document.getElementById('discuss-answer').textContent.includes('Farm workers')})""")
    desk.check(place == {"view": f"thread:{THREAD}", "heading": True, "panel": True, "summary": True},
               f"the jump left the thread or took the summary away: {place}")
    desk.shot("2-older-landed")
    row = page.locator(f'#discord-log > li[data-id="{OLDER}"]')
    desk.check(row.locator(".done-button").count() > 0, "the landed row offers no Done")
    row.locator(".done-button").first.click()
    desk.wait_for(f"""() => {{ const a = [...document.querySelectorAll('#discuss-answer a[href*="&m="]')]
      .find((x) => x.getAttribute('href').includes(':{OLDER}:'));
      return a && getComputedStyle(a).textDecorationLine.includes('line-through'); }}""",
                  "Done on the landed row didn't cross its summary link out")
    desk.shot("3-done-crossed")
    desk.notes.append("the citation older than the window landed in the thread with the summary "
                      "standing, and Done crossed its link out live")


def walk(chromium: "BrowserType", args: argparse.Namespace, label: str, width: int, height: int,
         scheme: str, touch: bool) -> str:
    api = SnippetApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-thread-links-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height},
                color_scheme="light" if scheme == "light" else "dark",
                device_scale_factor=2.625 if touch else 1, is_mobile=touch, has_touch=touch)
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))

            desk = Desk(page, args.screenshots, label, width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            snippet_walk(desk, api)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height}, {label}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def main() -> int:
    args = arguments()
    from playwright.sync_api import sync_playwright
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report = []
    with sync_playwright() as playwright:
        for label, width, height, scheme, touch in SIZES:
            report.append(walk(playwright.chromium, args, label, width, height, scheme, touch))
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
