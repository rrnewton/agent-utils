#!/usr/bin/env python3
"""No push delivery is a red banner (`#3226`).

Both halves in turn: nothing configured, a running tail whose stream
carries none of the bridges' replies, and delivery whole. The banner has
no dismissal, and only the server clears it. Settings carries the same facts
as a row of its own (`#3229`), live included, because a banner that only
speaks when something breaks can't answer "is push working?".
"""

from __future__ import annotations

import argparse
import os
import tempfile
import time
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import TOKEN, FakeApi, Json, check, handler_for
from two_column_browser import Desk

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page


SIZES = (("phone-412-dark", 412, 915, "dark", True), ("phone-412-light", 412, 915, "light", True),
         ("desk-1280-dark", 1280, 800, "dark", False), ("desk-1280-light", 1280, 800, "light", False))


class BannerApi(FakeApi):
    """Delivery as the walk sets it, so each half can be missing in turn."""

    push: dict[str, object] = {}

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "push_delivery": dict(self.push)}


def banner_walk(desk: Desk, api: BannerApi) -> None:
    page = desk.page
    api.push = {"tail_configured": False, "tail_running": False,
                "last_stream_record_ms": None, "last_bridge_record_ms": None,
                "poll_seconds": 120, "tail_pid": None, "tail_cursor": None, "tail_restarts": 0, "tail_last_error": None, "tail_conversations": 0}
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    banner = page.locator("#push-delivery-banner")
    desk.wait_for("() => !document.getElementById('push-delivery-banner').hidden",
                  "no banner where nothing pushes")
    words = banner.inner_text()
    desk.check("push delivery to vibe-talk server is down" in words and "120 seconds" in words
               and "Fix this installation's push delivery ASAP!" in words,
               f"the banner doesn't name the state or the staleness: {words!r}")
    desk.check(banner.locator("button").count() == 1, "the banner doesn't link to the doctor")
    colour = page.evaluate("() => getComputedStyle(document.getElementById('push-delivery-banner')).backgroundColor")
    desk.check(colour == "rgb(179, 69, 58)", f"the banner isn't red: {colour}")
    desk.shot("1-push-down")
    # A running tail alone is still degraded: bridge replies aren't in it.
    api.push = {"tail_configured": True, "tail_running": True,
                "last_stream_record_ms": int(time.time() * 1000) - 12_000, "last_bridge_record_ms": None, "poll_seconds": 120, "tail_pid": None, "tail_cursor": None, "tail_restarts": 0, "tail_last_error": None, "tail_conversations": 0}
    page.reload(wait_until="load")
    desk.wait_for("() => !document.getElementById('push-delivery-banner').hidden",
                  "a live tail with no sink read as healthy")
    desk.check("push delivery to vibe-talk" in banner.inner_text(),
               f"the banner lost the owner's prose: {banner.inner_text()!r}")
    desk.shot("2-sink-missing")
    # Settings names the degraded reason while the banner stands.
    banner.locator("button").click()
    desk.wait_for("() => !document.getElementById('settings-push-doctor').hidden", "the banner didn't open the doctor")
    doctor = page.locator("#settings-push-doctor").inner_text()
    desk.check("no chat bridge sink" in doctor and "can't restart them" in doctor, f"the doctor: {doctor!r}")
    desk.wait_for("() => !document.getElementById('settings-push-delivery').hidden",
                  "Settings has no delivery row while degraded")
    row = page.locator("#settings-push-delivery").inner_text()
    desk.check("degraded" in row and "bridge sink hasn't delivered" in row
               and "event stream running" in row, f"the degraded row: {row!r}")
    desk.shot("3-settings-degraded")
    now = int(time.time() * 1000)
    api.push = {"tail_configured": True, "tail_running": True,
                "last_stream_record_ms": now - 8_000, "last_bridge_record_ms": now - 3_000,
                "poll_seconds": 120, "tail_pid": None, "tail_cursor": None, "tail_restarts": 0, "tail_last_error": None, "tail_conversations": 0}
    page.reload(wait_until="load")
    desk.wait_for("() => document.getElementById('push-delivery-banner').hidden",
                  "the banner outlived the repair")
    page.click("#open-settings")
    desk.wait_for("() => document.getElementById('settings-push-delivery').dataset.state === 'live'",
                  "Settings doesn't say push is live")
    row = page.locator("#settings-push-delivery").inner_text()
    for words in ("Push delivery: live", "event stream running, last record",
                  "bridge sink last delivered", "only reconciles",
                  "rate-limited re-read delays that refresh, not push"):
        desk.check(words in row, f"the live row is missing {words!r}: {row!r}")
    desk.check("down" not in row and "degraded" not in row, f"a pull limit reads as push down: {row!r}")
    desk.shot("4-settings-live")
    desk.notes.append("red at the top with nothing pushing, still red with a tail "
                      "and no sink, gone where both halves deliver; Settings names the "
                      "degraded reason, then says live with both last deliveries")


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


def walk(chromium: "BrowserType", args: argparse.Namespace, label: str, width: int, height: int,
         scheme: str, touch: bool) -> str:
    api = BannerApi()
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
            banner_walk(desk, api)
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
