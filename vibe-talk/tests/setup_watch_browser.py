#!/usr/bin/env python3
"""A walk's setup that never finishes names why (`#2569 walk-boot-signin-stall`), in Chromium.

In an owner gate the desktop layout walk's two-column run sat 120 s on a page whose sign-in field never
appeared, and failed with only "waiting for locator('#api-token')": the page's errors were collected but
checked after the walk, and no failed request was noted. This walk breaks the page script on purpose, two
ways, and drives the real setup of two walks against it:

- the script's request fails (it never arrives), or
- the script throws as it starts;
- the setups driven: read_start_follow_browser's `sign_in`, and desktop_layout_browser's `Desk.signed_in`.

Each setup must fail naming the cause, the failed script request or the page error, not with a bare timeout.
The hang backstop is shortened for this walk only, so each case fails in seconds.
"""

from __future__ import annotations

import argparse
import re
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import offline_cache_browser as fixture
from offline_cache_browser import check, handler_for
import page_sources
import browser_waits
import desktop_layout_browser as layout
import read_start_follow_browser as start_follow
from browser_audio import CHROMIUM_AUDIO_ARGS

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page, Route

# The backstop for this walk only: a setup that will never finish fails in seconds, not minutes.
SHORT_MS = 10_000
THREW = "setup-watch: the page script threw on purpose"


def cut_off(route: Route) -> None:
    """The page script never arrives."""
    route.abort("failed")


def throws(route: Route) -> None:
    """The page script arrives and throws as it starts."""
    route.fulfill(status=200, content_type="application/javascript", body=f"throw new Error({THREW!r});")


def setup_failure(chromium: BrowserType, target: str, fault: str) -> str:
    """Run one walk's setup against a page whose script is broken by `fault`; answer what its failure said."""
    handler: type
    if target == "read_start_follow":
        held = start_follow.HeldApi()
        handler = start_follow.held_handler(held, fixture.WEB_ROOT)
        stop = held.prepare_open.set
    else:
        long_reply = layout.LongReplyApi()
        handler = handler_for(long_reply)
        stop = long_reply.stopping.set
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-setup-watch-") as profile:
            context = chromium.launch_persistent_context(profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                                                         viewport={"width": 1280, "height": 800})
            browser_waits.hot_host_timeouts(context)
            context.set_default_timeout(SHORT_MS)
            page: Page = context.pages[0]
            page.route("**/assets/voice.*.js", cut_off if fault == "cut" else throws)
            url = f"http://127.0.0.1:{server.server_port}/"
            try:
                if target == "read_start_follow":
                    start_follow.sign_in(page, url)
                else:
                    desk = layout.Desk(page, None, "setup-watch", 1280, 800)
                    page.goto(url, wait_until="load")
                    desk.signed_in()
            except Exception as error:  # noqa: BLE001 - the failure's words are what this walk checks
                return str(error)
            finally:
                context.close()
            raise AssertionError(f"{target}/{fault}: the setup finished on a page whose script was broken")
    finally:
        stop()
        server.shutdown()
        server.server_close()
        thread.join()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    args = parser.parse_args()
    from playwright.sync_api import sync_playwright
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    browser_waits.HANG_BACKSTOP_MS = SHORT_MS
    report: list[str] = []
    with sync_playwright() as playwright:
        for target in ("read_start_follow", "desktop_layout"):
            for fault in ("cut", "throws"):
                said = setup_failure(playwright.chromium, target, fault)
                if fault == "cut":
                    named = "voice." in said and ".js" in said and "failed" in said
                    check(named, f"{target}/{fault}: the setup failed without naming the failed script request: {said[:400]!r}")
                else:
                    check(THREW in said, f"{target}/{fault}: the setup failed without naming the page error: {said[:400]!r}")
                cause = re.search(r"(request failed: [^;]*|page error: [^;]*)", said)
                line = (f"{target}/{fault}: the setup failure named its cause: {cause.group(1) if cause else '?'} "
                        f"({said.splitlines()[0][:90]}...)")
                print(line, flush=True)
                report.append(line)
    print(f"setup watch: {len(report)} case(s) passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
