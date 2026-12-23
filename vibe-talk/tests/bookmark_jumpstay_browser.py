#!/usr/bin/env python3
"""A bookmark jump target stays put while rows load above and below it (`#2617`).

The owner (2026-11-30): following a bookmark back to a message, the messages under it
started loading and the screen jumped. Rule 370 / ui-rules R12: a jump target stays put,
moving at most 0.5 px from its landing, while rows load above or below it, during and after the
jump; growth extends below the row being read, never through it.

This walk serves the checked-out page and the threaded islands fake API (1,200 messages,
seams, around reads) with a bookmark held on message 400, at phone, desk and desk2
widths. A link first lands a lower island (message 200), so the bookmark's island
(message 400) stands with a "Messages not loaded" seam ABOVE it as well as below it.
Then, while the target row's painted top is recorded: the seam above the target
is tapped to fill (a load above, the owner's case: on the old page the scroll keeper
holds the first visible row — the seam's row above — instead of the target, so the
inserted height moves the target), the seam below fills (a load below), and a step back
lands a page above. None may take the target more than 0.5 px from its landing on any painted sample.

Every leg judges the painted top against the landing itself, not against the
previous frame. The browser lands a scroll write on a whole pixel while row
heights are fractional, so a load's keeper restoring the top it found leaves a
fraction behind, and loads in turn walked the reply target 0.875 px off its landing
in moves no single leg would be blamed for (nightly 50794774776 caught 0.7 px
of it only because a frame fell between arming the grow probe and growing).
Successive whole-pixel places nearest the landing can also differ by just over
half a pixel, so distance from the landing is the bar a scroll write can keep.

Negative control: against a page build whose bookmark landing does not arm the stay-put
hold (the pre-#2617 page, `--web-root DIR`), the fill above moves the target by roughly
the inserted height, and this walk fails.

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
from islands_browser import CENSUS_JS, IslandApi, ThreadedIslandApi, frames, island_handler, quiet, settle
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

    def timeline(self, query: dict[str, list[str]]) -> dict[str, object]:
        answer = super().timeline(query)
        answer["bookmark"] = dict(self.bookmark)
        return answer


class ShortBookmarkApi(ThreadedIslandApi):
    """A short channel (the threaded 1,200, every message one line) with a bookmark near
    its newest end: the bookmark landing is clamped at the list's foot, so a fill above
    it is where the old page followed the foot and the fixed page holds the target
    (`#2617`). Only the newest window and two islands are ever drawn, so the drawn list
    is short whatever the channel holds."""

    def __init__(self, target_id: str) -> None:
        super().__init__()
        for row in self.base:
            row["content"] = "Short message."
        for row in self.messages:
            row["content"] = "Short message."
        target = next(row for row in self.base if str(row["id"]) == target_id)
        self.bookmark = {
            "revision": 1,
            "anchor": {"message_id": target_id, "place": "above", "timestamp": str(target["timestamp"])},
        }

    def timeline(self, query: dict[str, list[str]]) -> dict[str, object]:
        # A newest window of 15, not a page of 50: the drawn list (two islands, a seam,
        # this window) is then short enough that the bookmark landing clamps at its foot.
        if query.get("around") is None and query.get("before") is None and query.get("view", ["flat"])[0] != "thread":
            view = query.get("view", ["flat"])[0]
            rows = list(self.messages)
            first = max(0, len(rows) - 15)
            answer = self.page_of(rows[first:], view, first > 0, f"c:{first}")
            answer["bookmark"] = dict(self.bookmark)
            return answer
        answer = super().timeline(query)
        answer["bookmark"] = dict(self.bookmark)
        return answer


# Painted tops of the target while the list's height changes: sampled from a
# ResizeObserver on the list, which is delivered after the page's own size keepers
# in the same phase, so it reads what a paint would show (never a pre-correction
# layout a requestAnimationFrame sample can catch).
PAINT_ARM_JS = """(tid) => { window.__growProbe = { tops: [] };
  const li = () => document.querySelector(`#discord-log > li[data-id="${tid}"]`);
  window.__growProbe.obs = new ResizeObserver(() => { const r = li(); window.__growProbe.tops.push(r ? r.getBoundingClientRect().top : null); });
  window.__growProbe.obs.observe(document.getElementById('discord-log')); }"""
PAINT_DISARM_JS = "() => { window.__growProbe.obs.disconnect(); return window.__growProbe.tops; }"
GROW_JS = """(tid) => { const rows = [...document.querySelectorAll('#discord-log > li[data-id]')];
  const at = rows.findIndex((r) => r.getAttribute('data-id') === tid);
  const above = rows[at - 1];
  const d = document.createElement('div'); d.style.height = '120px'; d.setAttribute('data-grow-probe', '1');
  above.append(d); }"""


def worst_from_landing(tops: list[float | None], baseline: float) -> float:
    present = [top for top in tops if top is not None]
    check(len(present) == len(tops), "the bookmark target left the list while loads landed")
    check(len(present) > 1, "the painted probe took no sample while the load landed")
    return max(abs(top - baseline) for top in present)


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
            # The target's island first (a link to message 400), then a lower island
            # (a link to message 200), so a seam stands ABOVE the bookmark's island and
            # the bookmark's row is held by id when the chip is followed.
            page.goto(f"{base}?c={fixture.CHANNEL['id']}&v=all&m=discord:{fixture.CHANNEL['id']}:{tid}", wait_until="load")
            browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{tid}\"]')",
                                     f"{label}: the target island never landed")
            settle(page)
            low = str(api.base[200]["id"])
            page.goto(f"{base}?c={fixture.CHANNEL['id']}&v=all&m=discord:{fixture.CHANNEL['id']}:{low}", wait_until="load")
            browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{low}\"]')",
                                     f"{label}: the lower island never landed")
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

            # A load ABOVE (the owner's case): tap the seam that stands above the target;
            # its fill inserts rows between the seam and the target while painted tops are recorded.
            above = page.evaluate(f"""() => {{ const t = document.querySelector('#discord-log > li[data-id="{tid}"]').getBoundingClientRect().top;
              const seams = [...document.querySelectorAll('#discord-log > li[data-island-gap]')];
              const over = seams.filter((x) => x.getBoundingClientRect().top < t);
              return over.length ? over[over.length - 1].getBoundingClientRect().top : null; }}""")
            check(above is not None, f"{label}: no seam stands above the bookmark target")
            rows_before = page.evaluate("() => document.querySelectorAll('#discord-log > li[data-id]').length")
            page.evaluate(PAINT_ARM_JS, tid)
            frames(page, 2)
            page.evaluate("""(tid) => { const t = document.querySelector(`#discord-log > li[data-id="${tid}"]`); const seams = [...document.querySelectorAll('#discord-log > li[data-island-gap]')];
              const over = seams.filter((x) => x.getBoundingClientRect().top < t.getBoundingClientRect().top);
              if (over.length) over[over.length - 1].querySelector('.island-gap-line').click(); }""", tid)
            browser_waits.wait_until(page, f"() => document.querySelectorAll('#discord-log > li[data-id]').length > {rows_before}",
                                     f"{label}: the seam fill above the target never landed")
            settle(page)
            tops = page.evaluate(PAINT_DISARM_JS)
            worst_above_fill = worst_from_landing(tops, baseline)
            check(worst_above_fill <= 0.5, f"{label}: the fill above moved the bookmark target {worst_above_fill:.2f} px from where the jump put it (baseline {baseline:.1f})")
            now_top = page.evaluate(f"() => document.querySelector('#discord-log > li[data-id=\"{tid}\"]').getBoundingClientRect().top")
            check(abs(now_top - baseline) <= 0.5, f"{label}: the fill above left the bookmark target {now_top - baseline:+.1f} px from where the jump put it (baseline {baseline:.1f}, now {now_top:.1f})")
            notes.append(f"seam fill above: target moved at most {worst_above_fill:.2f} px from its landing over {len(tops)} painted samples")

            # A load BELOW: tap the seam under the target; its fill lands while painted tops are recorded.
            page.evaluate(PAINT_ARM_JS, tid)
            frames(page, 2)
            # A tap in place, by script: a pointing click would first scroll the seam into
            # view, which is the reader moving, not the fill.
            page.evaluate(f"""() => {{ const t = document.querySelector('#discord-log > li[data-id="{tid}"]').getBoundingClientRect().top;
              const seams = [...document.querySelectorAll('#discord-log > li[data-island-gap]')];
              const under = seams.filter((x) => x.getBoundingClientRect().top > t);
              const pick = under[0] || seams[0]; if (pick) pick.querySelector('.island-gap-line').click(); }}""")
            browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 60",
                                     f"{label}: the seam fill below the target never landed")
            settle(page)
            tops = page.evaluate(PAINT_DISARM_JS)
            worst_below = worst_from_landing(tops, baseline)
            check(worst_below <= 0.5, f"{label}: the fill below moved the bookmark target {worst_below:.2f} px from where the jump put it (tops {tops[:4]}... baseline {baseline:.1f})")
            notes.append(f"seam fill below: target moved at most {worst_below:.2f} px from its landing over {len(tops)} painted samples")

            # A load ABOVE: a step back from the island lands a page above the target.
            page.evaluate(PAINT_ARM_JS, tid)
            frames(page, 2)
            older_before = api.count("before")
            page.evaluate("() => document.getElementById('load-older').click()")
            browser_waits.wait_until(page, f"() => {older_before} < 0 || true", f"{label}: unused")
            for _ in range(600):
                if api.count("before") > older_before:
                    break
                frames(page, 1)
            check(api.count("before") > older_before, f"{label}: the step back above the target never read")
            settle(page)
            tops = page.evaluate(PAINT_DISARM_JS)
            worst_above = worst_from_landing(tops, baseline)
            check(worst_above <= 0.5, f"{label}: the page above moved the bookmark target {worst_above:.2f} px from where the jump put it (baseline {baseline:.1f})")
            notes.append(f"step back above: target moved at most {worst_above:.2f} px from its landing over {len(tops)} painted samples")

            # A height settling above the target with no page mutation at all (a summary
            # or an image arriving in a row already drawn): the row above grows 120 px.
            # Painted tops are sampled from a ResizeObserver, as the keepers are.
            rows_now = page.evaluate("() => document.querySelectorAll('#discord-log > li[data-id]').length")
            check(rows_now > 2, f"{label}: not enough rows above the target to grow one")
            page.evaluate(PAINT_ARM_JS, tid)
            # A frame first, so the probe's opening sample always stands: without
            # one, whether the loads' accumulated drift is judged at all depends on
            # whether a frame happened to fall between arming and growing.
            frames(page, 2)
            page.evaluate(GROW_JS, tid)
            frames(page, 10)
            grown = page.evaluate(PAINT_DISARM_JS)
            present = [top for top in grown if top is not None]
            check(len(present) > 0, f"{label}: the grow probe sampled nothing")
            worst_grow = max((abs(top - baseline) for top in present), default=0.0)
            check(worst_grow <= 0.5, f"{label}: a row settling 120 px taller above the target moved it {worst_grow:.1f} px (baseline {baseline:.1f}, painted {present})")
            notes.append(f"row settling above: target's painted top moved at most {worst_grow:.2f} px of the 120 px that landed above it")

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



def clamped_walk(chromium: "BrowserType", args: argparse.Namespace, label: str, width: int, height: int, touch: bool) -> list[str]:
    """The foot-clamped bookmark landing: a fill above the target must not follow the foot."""
    tid = str(fixture.message(1195, "")["id"])
    api = ShortBookmarkApi(tid)
    server = ThreadingHTTPServer(("127.0.0.1", 0), island_handler(api))
    server.daemon_threads = True
    thread_ = threading.Thread(target=server.serve_forever, daemon=True)
    thread_.start()
    notes: list[str] = []
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-bookmark-clamped-") as profile:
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
            channel = fixture.CHANNEL["id"]
            page.goto(base, wait_until="load")
            page.fill("#api-token", TOKEN)
            page.click("#save-token")
            browser_waits.wait_until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 5",
                                     f"{label}-clamped: the channel did not open")
            settle(page)
            low = str(fixture.message(20, "")["id"])
            page.goto(f"{base}?c={channel}&v=all&m=discord:{channel}:{low}", wait_until="load")
            browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{low}\"]')",
                                     f"{label}-clamped: the lower island never landed")
            settle(page)
            browser_waits.wait_until(page, "() => !document.getElementById('jump-bookmark').hidden",
                                     f"{label}-clamped: the bookmark chip never stood")
            # Hold the seam's fill at the fake server: it starts as the landing scrolls,
            # and is released only once the target's frames are being recorded.
            rows_before = page.evaluate("() => document.querySelectorAll('#discord-log > li[data-id]').length")
            api.hold.clear()
            page.click("#jump-bookmark")
            browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{tid}\"]')",
                                     f"{label}-clamped: the bookmark jump never landed")
            settle(page)
            quiet(page)
            clamped = page.evaluate("""() => { const a = document.getElementById('scroll-area');
              return a.scrollHeight - a.scrollTop - a.clientHeight <= 1; }""")
            check(clamped, f"{label}-clamped: the bookmark landing was not clamped at the foot, so this leg cannot judge the foot-follow")
            baseline = page.evaluate(f"() => document.querySelector('#discord-log > li[data-id=\"{tid}\"]').getBoundingClientRect().top")
            page.evaluate(PAINT_ARM_JS, tid)
            frames(page, 2)
            # Tap the seam in place too: off-screen at a desk width it never auto-fills,
            # and where a fill is already in flight held, the tap is a no-op and the
            # release below is what lands it.
            page.evaluate("""() => { const seams = [...document.querySelectorAll('#discord-log > li[data-island-gap]')];
              if (seams[0]) seams[0].querySelector('.island-gap-line').click(); }""")
            api.hold.set()
            browser_waits.wait_until(page, f"() => document.querySelectorAll('#discord-log > li[data-id]').length > {rows_before}",
                                     f"{label}-clamped: the seam fill above the target never landed")
            settle(page)
            tops = page.evaluate(PAINT_DISARM_JS)
            worst = worst_from_landing(tops, baseline)
            now_top = page.evaluate(f"() => document.querySelector('#discord-log > li[data-id=\"{tid}\"]').getBoundingClientRect().top")
            check(worst <= 0.5, f"{label}-clamped: the fill above moved the bookmark target {worst:.2f} px from where the jump put it")
            check(abs(now_top - baseline) <= 0.5,
                  f"{label}-clamped: the fill above left the bookmark target {now_top - baseline:+.1f} px from where the jump put it (baseline {baseline:.1f}, now {now_top:.1f})")
            notes.append(f"foot-clamped fill above: target moved at most {worst:.2f} px from its landing, {now_top - baseline:+.1f} px in all")
            # A live arrival at the foot, after the clamped landing: on the old page the
            # reader at the foot is followed to the new foot; the armed target must stay.
            fresh = fixture.message(1200, "A fresh message, just arrived.")
            page.evaluate(PAINT_ARM_JS, tid)
            frames(page, 2)
            with api.lock:
                api.base.append(fresh)
                api.messages.append(fresh)
                api.messages.sort(key=lambda m: (str(m["timestamp"]), int(str(m["id"]))))
            browser_waits.wait_until(page, f"() => !!document.querySelector('#discord-log > li[data-id=\"{fresh['id']}\"]')",
                                     f"{label}-clamped: the live arrival never landed", seconds=120)
            settle(page)
            tops = page.evaluate(PAINT_DISARM_JS)
            worst_live = worst_from_landing(tops, baseline)
            now_top = page.evaluate(f"() => document.querySelector('#discord-log > li[data-id=\"{tid}\"]').getBoundingClientRect().top")
            check(worst_live <= 0.5, f"{label}-clamped: the live arrival moved the bookmark target {worst_live:.2f} px from where the jump put it")
            check(abs(now_top - baseline) <= 0.5,
                  f"{label}-clamped: the live arrival left the bookmark target {now_top - baseline:+.1f} px from where the jump put it (baseline {baseline:.1f}, now {now_top:.1f})")
            notes.append(f"live arrival at the foot: target moved at most {worst_live:.2f} px from its landing, {now_top - baseline:+.1f} px in all")
            check(not errors, f"{label}-clamped: the page threw: {errors}")
            context.close()
    finally:
        api.stopping.set()
        api.hold.set()
        server.shutdown()
        server.server_close()
        thread_.join()
    return [f"{label}-clamped: {note}" for note in notes]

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
            report += clamped_walk(pw.chromium, args, label, width, height, touch)
    print(f"load1 at run: {__import__('os').getloadavg()[0]:.0f}")
    for line in report:
        print(line)
    print("bookmark jumpstay browser walk: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())


