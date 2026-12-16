#!/usr/bin/env python3
"""Discuss summary links inside a thread (`#3225 vibe-talk-discuss-summary-links`).

The owner's case, 2026-12-16: a thread summary covering 53 messages, the
thread on screen holding a window of them, and a citation older than that
window. The seek counted it held nowhere, opened All, and Discuss re-scoped
away from the summary he was using as an index. This walk reproduces that
shape against the fake API — a thread read a page at a time, a saved summary
in the real record's shape, its prose citing the owner's own ask and its
bullets citing an unread message older than the window, a read one, and a
recent one — on a phone and a desk, in light and dark:

  the thread opens on its newest page -> Discuss shows the saved summary,
  the owner's link crossed out in red, the read one crossed out, the unread
  ones plain -> the older-than-the-window citation is tapped: the thread
  walks back in place, the row lands, the view is still the thread and the
  summary still stands -> Done on that row crosses its link out live.

Condition waits only. Pass --screenshots DIR to keep PNGs.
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

THREAD = "spaces/A/threads/farm"
ROOT = "200"
OLDER, READ_ONE, OWN, RECENT = "203", "226", "228", "229"
PAGE = 6
COUNT = 32
FILLER = ("The overnight run is still going: the integration shard has been retried twice "
          "and the artifact upload is waiting on the cache to warm before it goes through. ") * 2
STAMP = {"context_ms": 120, "model_ms": 900, "first_token_ms": None, "total_ms": 1050,
         "input_tokens": None, "output_tokens": None, "input_chars": 4200, "output_chars": 48}
WINDOW = {"count": COUNT, "unread_count": 3, "read_count": COUNT - 3, "from_id": ROOT,
          "through_id": "231", "truncated": False, "noise_hidden": 0}
SIZES = (("phone-412-dark", 412, 915, "dark", True), ("phone-412-light", 412, 915, "light", True),
         ("desk-1280-dark", 1280, 800, "dark", False), ("desk-1280-light", 1280, 800, "light", False))


class ThreadLinksApi(FakeApi):
    """One long thread, read a page at a time, so most of it starts unloaded."""

    def __init__(self) -> None:
        super().__init__()
        root = {"id": THREAD, "root_message_id": ROOT, "is_root": True,
                "reply_count": COUNT - 1, "reply_count_exact": True}
        reply = {**root, "is_root": False}
        words = {0: "Can the farm workers keep their place between runs?",
                 3: "The place lives in the worker's own directory now, and a rerun picks it up.",
                 26: "The queue drained by morning and the dashboard agrees.",
                 28: "Please also say what happens when two workers claim one place.",
                 29: "Two workers can't: the claim is one atomic rename, and the loser takes the next place."}
        self.messages = [
            {**said(i, f"{words.get(i, f'Step {i} of the farm work.')} {FILLER}",
                    "me" if i == 28 else "coder"),
             "thread": root if i == 0 else reply}
            for i in range(COUNT)]
        self.threads = [{"id": THREAD, "root": self.messages[0], "title": "Farm workers",
                         "reply_count": COUNT - 1, "reply_count_exact": True,
                         "updated_at": self.messages[-1]["timestamp"]}]

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "owner_author_id": OWNER_ID,
                "discuss_available": True}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        dismissed = answer["dismissed"]
        assert isinstance(dismissed, list)
        answer["dismissed"] = [*dismissed, READ_ONE]
        if query.get("view", [""])[0] != "thread":
            rows = answer["messages"]
            assert isinstance(rows, list)
            # All opens on a window too, or the store would already hold the
            # thread whole and the citation wouldn't be older than anything.
            answer["messages"] = [rows[0], *rows[-PAGE:]] if len(rows) > PAGE else rows
            return answer
        rows = answer["messages"]
        assert isinstance(rows, list)
        before = query.get("before", [None])[0]
        if before is not None:
            rows = [m for m in rows if int(str(m["id"])) < int(before)]
        page = rows[-PAGE:]
        answer["messages"] = page
        answer["has_more"] = len(rows) > len(page)
        answer["next_before"] = str(page[0]["id"]) if answer["has_more"] else None
        return answer

    def post(self, path: str, body: Json) -> tuple[int, Json]:
        if path.endswith(("/dismiss", "/restore")):
            return 200, {}
        return super().post(path, body)


def cite(target: str, label: str, own: bool = False) -> str:
    channel = CHANNEL["id"]
    flag = "&who=owner" if own else ""
    return (f'<a href="?c={channel}&v=thread&t={THREAD}&m=discord:{channel}:{target}:{THREAD}{flag}" '
            f'target="_blank" rel="noopener noreferrer nofollow">({label} ↩)</a>')


def summary() -> dict[str, object]:
    html = (
        "<h2>Farm workers</h2>"
        f"<p>The workers keep their place between runs now, in response to your ask "
        f"{cite(OWN, '09:28', own=True)}. The claim is atomic, so two workers can't take one "
        "place, and the queue drained by morning.</p><ul>"
        f"<li>The place lives in the worker's own directory {cite(OLDER, '09:03')}</li>"
        f"<li>The dashboard agrees the queue drained {cite(READ_ONE, '09:26')} "
        f"and the claim is one atomic rename {cite(RECENT, '09:29')}</li></ul>")
    return {"backend": "fake", "model": "fake-model", "view": "thread", "thread_id": THREAD,
            "since_ms": None, "created_ms": 1760000099999, "window": WINDOW,
            "covered_ids": [OLDER, READ_ONE, RECENT], "markable_ids": [OLDER, READ_ONE, RECENT],
            "cited_ids": [OWN, OLDER, READ_ONE, RECENT], "fresh_ids": [],
            "footer_links": [{"id": OLDER, "thread_id": THREAD, "label": "09:03 · ci-bot",
                              "at_ms": 1760000000000}],
            "text": "Summary.", "text_html": html, "unknown_terms": [], "stamp": STAMP, "turns": []}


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
    row.locator(".done-button").first.evaluate("(b) => b.click()")
    desk.wait_for(f"""() => {{ const a = [...document.querySelectorAll('#discuss-answer a[href*="&m="]')]
      .find((x) => x.getAttribute('href').includes(':{OLDER}:'));
      return a && getComputedStyle(a).textDecorationLine.includes('line-through'); }}""",
                  "Done on the landed row didn't cross its summary link out")
    desk.shot("3-done-crossed")
    desk.notes.append("the citation older than the window landed in the thread with the summary "
                      "standing, and Done crossed its link out live")


def walk(chromium: "BrowserType", args: argparse.Namespace, label: str, width: int, height: int,
         scheme: str, touch: bool) -> str:
    api = ThreadLinksApi()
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

            def record(route: "Route") -> None:
                route.fulfill(status=200, content_type="application/json", body=json.dumps({
                    "exists": True, "thread_id": THREAD, "current_summary": summary(),
                    "timeline": [], "staleness": None}))

            def preview(route: "Route") -> None:
                route.fulfill(status=200, content_type="application/json", body=json.dumps({
                    "channel": {"id": CHANNEL["id"], "label": "lead team"}, "thread_id": THREAD,
                    "view": "thread", "window": WINDOW, "unread": []}))

            page.route("**/catchup/record*", record)
            page.route("**/catchup/preview*", preview)
            desk = Desk(page, args.screenshots, label, width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            links_walk(desk, api)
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
