#!/usr/bin/env python3
"""A bookmark jump target stays put while rows load above and below it (`#2617`).

The owner (2026-11-30): following a bookmark back to a message, the messages under it
started loading and the screen jumped. Rule 370 / ui-rules R12: a jump target stays put,
moving at most 0.5 px per frame, while rows load above or below it, during and after the
jump; growth extends below the row being read, never through it.

This walk serves the checked-out page and the threaded islands fake API (1,200 messages,
seams, around reads) with a bookmark held on message 400, at phone, desk and desk2
widths. The bookmark chip is followed to the target, which lands as an island with a
"Messages not loaded" seam under it. Then, while every frame's top of the target row is
recorded: the seam below the target is tapped to fill (a load below), and a step back
from the island lands a page above it (a load above). Neither may move the target by
more than 0.5 px on any frame.

Negative control: against a page build whose bookmark landing does not arm the stay-put
hold (the pre-#2617 page, `--web-root DIR`), the loads above move the target by the
height that landed above it, and this walk fails.

Pass --web-root DIR for another page copy. Local fixtures only.
"""

from __future__ import annotations

import argparse
import json
import sys
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
import page_sources
from islands_browser import ARM_JS, CENSUS_JS, DISARM_JS, IslandApi, ThreadedIslandApi, frames, island_handler, quiet, settle
from offline_cache_browser import TOKEN, check

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

TARGET_INDEX = 400


class BookmarkApi(ThreadedIslandApi):
    """The threaded islands channel, with a reading bookmark held on the target."""

    def __init__(self, target_id: str) -> None:
        super().__init__()
        target = next(row for row in self.base if str(row["id"]) == target_id)
        self.bookmark = {
            "revision": 1,
            "anchor": {"message_id": target_id, "place": "above", "timestamp": str(target["timestamp"])},
        }

    def timeline(self, query):  # type: ignore[override]
        answer = super().timeline(query)
        answer["bookmark"] = dict(self.bookmark)
        return answer


def per_frame_worst(tops: list) -> float:
    present = [top for top in tops if top is not None]
    check(len(present) == len(tops), "the bookmark target left the list while loads landed")
    return max((abs(b - a) for a, b in zip(present, present[1:])), default=0.0)


def walk(chromium: "BrowserType", args: argparse.Namespace, label: str, width: int, height: int, touch: bool) -> list[str]:
    target = str(fixture.message(TARGET_INDEX, "")["id"])
    # ThreadedIslandApi base rows are the fixture messages in order; the id at the index is the target's.
    api_holder: dict[str, BookmarkApi] = {}

    def make_api() -> BookmarkApi:
        probe = ThreadedIslandApi()
        tid = str(probe.base[TARGET_INDEX]["id"])
        api = BookmarkApi(tid)
        api_holder["api"] = api
        api_holder["tid"] = tid  # type: ignore[assignment]
        return api

    api = make_api()
    tid = api_holder["tid"]
    server = ThreadingHTTPServer(("127.0.0.1", 0), island_handler(api))
    server.daemon_threads = True
    thread_ = threading.Thread(target=server.serve_forever, daemon=True)
    thread_.start()
    notes: list[str] = []
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-bookmark-jumpstay-") as profile:
            options: dict[str, object] = {"viewport": {"width": width, "height": height}, "color_scheme": "dark"}
            if touch:
                options.update(device_scale_factor=2.625, is_mobile=True, has_touch=True)
            context = chromium.launch_persistent_context(profile, headless=True, executable_path=args.browser_executable, **options)  # type: ignore[arg-type]
            browser_waits.hot_host_timeouts(context)
            context.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            if args.web_root is not None:
                from islands_server_browser import serve_page_from
                serve_page_from(page, args.web_root)
            base = f"http://127.0.0.1:{server.server_port}/"
            page.goto(base, wait_until="load")
            page.fill("#api-token", TOKEN)
            page.click("#save-token")
            browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 5",
                                     f"{label}: the channel did not open")
            settle(page)
            # Follow the bookmark: the chip stands because the bookmarked message is far above.
            browser_waits.wait_until(page, "() => !document.getElementById('jump-bookmark').hidden",
                                     f"{label}: the bookmark chip never stood")
            page.click("#jump-bookmark")
            browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{tid}\"]')",
                                     f"{label}: the bookmark jump never landed its target")
            settle(page)
            quiet(page)
            census = page.evaluate(CENSUS_JS)
            check(any("not loaded" in seam for seam in census["seams"]),
                  f"{label}: no 'Messages not loaded' seam stands under the bookmark target: {census['seams']}")
            baseline = page.evaluate(f"""() => document.querySelector('#discord-log > li[data-id="{tid}"]').getBoundingClientRect().top""")
            notes.append(f"bookmark landed on {tid} with seams {census['seams']}")

            # A load BELOW: tap the seam under the target; its fill lands while frames are recorded.
            page.evaluate(ARM_JS, tid)
            # A tap in place, by script: a pointing click would first scroll the seam into
            # view, which is the reader moving, not the fill.
            page.evaluate("() => document.querySelector('#discord-log > li.island-gap .island-gap-line').click()")
            browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 60",
                                     f"{label}: the seam fill below the target never landed")
            settle(page)
            tops = page.evaluate(DISARM_JS)
            worst_below = per_frame_worst(tops)
            check(worst_below <= 0.5, f"{label}: the fill below moved the bookmark target {worst_below:.2f} px in a frame (tops {tops[:4]}... baseline {baseline:.1f})")
            notes.append(f"seam fill below: target moved at most {worst_below:.2f} px per frame over {len(tops)} frames")

            # A load ABOVE: a step back from the island lands a page above the target.
            page.evaluate(ARM_JS, tid)
            older_before = api.count("before")
            page.evaluate("() => document.getElementById('load-older').click()")
            browser_waits.wait_until(page, f"() => {older_before} < 0 || true", f"{label}: unused")
            for _ in range(600):
                if api.count("before") > older_before:
                    break
                frames(page, 1)
            check(api.count("before") > older_before, f"{label}: the step back above the target never read")
            settle(page)
            tops = page.evaluate(DISARM_JS)
            worst_above = per_frame_worst(tops)
            check(worst_above <= 0.5, f"{label}: the page above moved the bookmark target {worst_above:.2f} px in a frame (baseline {baseline:.1f})")
            notes.append(f"step back above: target moved at most {worst_above:.2f} px per frame over {len(tops)} frames")

            # Loads landing together: a seam fill and a step back, both held at the fake
            # server and released at once, while frames are recorded.
            page.evaluate(ARM_JS, tid)
            api.hold.clear()
            page.evaluate("() => document.querySelector('#discord-log > li.island-gap .island-gap-line').click()")
            page.evaluate("() => document.getElementById('load-older').click()")
            for _ in range(600):
                if api.count("around") >= 2:
                    break
                frames(page, 1)
            api.hold.set()
            settle(page)
            tops = page.evaluate(DISARM_JS)
            worst_together = per_frame_worst(tops)
            check(worst_together <= 0.5, f"{label}: loads landing together moved the bookmark target {worst_together:.2f} px in a frame")
            notes.append(f"fill and step landing together: target moved at most {worst_together:.2f} px per frame over {len(tops)} frames")
            check(not errors, f"{label}: the page threw: {errors}")
            if args.screenshots:
                page.screenshot(path=str(args.screenshots / f"{label}-bookmark-jumpstay.png"))
            context.close()
    finally:
        api.stopping.set()
        api.hold.set()
        server.shutdown()
        server.server_close()
        thread_.join()
    return [f"{label}: {note}" for note in notes]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--web-root", type=Path, default=None, help="serve this page build instead of the checked-out one (the negative control)")
    parser.add_argument("--browser-executable", default=None)
    parser.add_argument("--screenshots", type=Path, default=None)
    args = parser.parse_args()
    if args.web_root is not None:
        args.web_root = page_sources.served(args.web_root)
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    from playwright.sync_api import sync_playwright
    report: list[str] = []
    with sync_playwright() as pw:
        for label, width, height, touch in (("phone", 412, 915, True), ("desk", 1280, 800, False), ("desk2", 1760, 950, False)):
            report += walk(pw.chromium, args, label, width, height, touch)
    for line in report:
        print(line)
    print("bookmark jumpstay browser walk: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
