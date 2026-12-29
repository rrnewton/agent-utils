#!/usr/bin/env python3
"""Hide sits beside Glossary on the glossary popup (`#3228`).

A defined term is tapped in the real page on a phone and a desk in both
schemes. Hide and Glossary must be matching rectangles in the term's row,
and the popup must end at its words: no footer row, and no blank actions
or state line taking room under a short definition. Since `#3462` those
words end with the server's grounding verdict, so the walk serves one
and judges the blank room under it.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import TOKEN, FakeApi, Json, check, handler_for, message
from urllib.parse import unquote, urlsplit
from two_column_browser import Desk

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page


SIZES = (("phone-412-dark", 412, 915, "dark", True), ("phone-412-light", 412, 915, "light", True),
         ("desk-1280-dark", 1280, 800, "dark", False), ("desk-1280-light", 1280, 800, "light", False))


GROUNDING: dict[str, object] = {"status": "grounded", "reason": None, "dependencies": [],
             "unattempted": 0, "at_ms": None}
TERMS = [{"term": "runner", "definition": "A build worker that takes queued jobs.",
          "origin": "reviewed", "source": None, "grounding": GROUNDING}]


class GlossaryApi(FakeApi):
    def __init__(self) -> None:
        super().__init__()
        self.messages = [message(1, "The runner finished the lane and filed its note.")]

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "glossary_available": True}


def serve(api: GlossaryApi) -> ThreadingHTTPServer:
    base = handler_for(api)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802
            if unquote(urlsplit(self.path).path) == "/api/v1/glossary/terms":
                self.json(200, {"terms": TERMS})
                return
            if unquote(urlsplit(self.path).path).endswith("/glossary/grounding"):
                self.json(200, {"term": "runner", "grounding": GROUNDING})
                return
            super().do_GET()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    return server


def glossary_walk(desk: Desk, api: GlossaryApi) -> None:
    page = desk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    page.click("#channel-compose-text")
    desk.wait_for("() => document.querySelector('#discord-log .glossary-term')",
                  "the runner never linked")
    page.locator("#discord-log .glossary-term").first.click()
    desk.wait_for("() => !document.getElementById('glossary-popover').hidden"
                  " && !document.getElementById('glossary-popover-hide').hidden"
                  " && document.getElementById('glossary-popover-grounding')"
                  ".getAttribute('data-grounding') === 'grounded'",
                  "the popup or its Hide never showed")
    found = page.evaluate("""() => {
      const box = (id) => { const r = document.getElementById(id).getBoundingClientRect();
        const c = getComputedStyle(document.getElementById(id));
        return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, height: r.height,
                radius: c.borderRadius, border: c.borderTopWidth + ' ' + c.borderTopStyle,
                font: c.fontSize, display: c.display}; };
      const pop = document.getElementById('glossary-popover');
      const actions = pop.querySelector('.glossary-popover-actions');
      return {pop: box('glossary-popover'), hide: box('glossary-popover-hide'),
              open: box('glossary-popover-open'), body: box('glossary-popover-body'),
              term: box('glossary-popover-term'), grounding: box('glossary-popover-grounding'),
              actions: getComputedStyle(actions).display,
              state: getComputedStyle(document.getElementById('glossary-popover-state')).display,
              words: pop.textContent};
    }""")
    hide, opened, pop = found["hide"], found["open"], found["pop"]
    body, grounding = found["body"], found["grounding"]
    desk.check(abs(hide["top"] - opened["top"]) <= 1 and hide["right"] <= opened["left"],
               f"Hide isn't beside Glossary in its row: {found}")
    desk.check(hide["height"] == opened["height"] and hide["radius"] == opened["radius"]
               and hide["border"] == opened["border"] and hide["font"] == opened["font"],
               f"Hide and Glossary aren't matching rectangles: {found}")
    desk.check(found["actions"] == "none" and found["state"] == "none",
               f"an empty footer still takes room: {found}")
    desk.check(grounding["top"] >= body["bottom"] and pop["bottom"] - grounding["bottom"] < 20,
               f"blank space stands under the verdict: {found}")
    desk.check(pop["right"] <= desk.width + 1, f"the popup leaves the screen: {found}")
    desk.shot("1-glossary-hide")
    # Drawn isn't enough on its own: the press has to close the popup and
    # unwrap the term, leaving no row or blank room where either stood.
    page.locator("#glossary-popover-hide").click()
    desk.wait_for("() => document.getElementById('glossary-popover').hidden"
                  " && !document.querySelector('#discord-log .glossary-term')",
                  "Hide didn't hide the term")
    desk.shot("2-glossary-hidden")
    desk.notes.append(f"Hide beside Glossary at {hide['height']:.0f}px, popup "
                      f"{pop['bottom'] - pop['top']:.0f}px ending at its words")


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    parser.add_argument("--screenshots", type=Path)
    return parser.parse_args()


def walk(chromium: "BrowserType", args: argparse.Namespace, label: str, width: int, height: int,
         scheme: str, touch: bool) -> str:
    api = GlossaryApi()
    server = serve(api)
    thread = None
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
            glossary_walk(desk, api)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height}, {label}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join() if thread else None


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
