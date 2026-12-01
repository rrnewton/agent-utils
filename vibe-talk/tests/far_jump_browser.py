#!/usr/bin/env python3
"""Reads and rows held for a far jump and for Newest, at scale (`#2592 vibe-talk-far-jump-read-counts`).

The daily measured block for optimized incremental loading (owner 426)
needs named numbers, not estimates: how many upstream reads a jump to a
far message costs, how many rows the page holds before and after it,
and what the Newest jump costs against its O(1) target. This walk
serves the real page and a fake chat upstream over an invented
5,000-message channel (no real messages or ids), searches for a word
that stands in one old message, clicks the hit, and counts:

  reads during the jump (every upstream request the fake API logged,
  split by kind), rows held before and after, then the same for
  clicking Newest.

Nothing here gates on time: every wait is a condition wait, and every
gated assertion is a count. The walk also prints, report-only, the wall
time from each action (the search, the jump click, Newest, and a scroll
back) to the next paint after its result stands; those figures ride on
host load, are printed beside the run's load1, and are never asserted
(owner rule 346). Run directly to print the table.
"""

from __future__ import annotations

import argparse
import json
import os
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import parse_qs, urlsplit

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import Json, check

if TYPE_CHECKING:
    from playwright.sync_api import Page

TOTAL = 5_000
TARGET_INDEX = 120
TARGET_WORD = "farword"

# Pure-count ceilings (owner rule 346: counts may gate, times never do).
# First measured runs: 1 search read, 0 jump reads, 52 rows held, 0 Newest
# reads. The ceilings state the contract, not the measurement: a jump and
# Newest are constant-cost (never a walk back through the middle), and the
# held rows stay window-sized, never the whole fixture.
MAX_SEARCH_READS = 2  # one ask, plus at most one resumed page
MAX_JUMP_READS = 2
MAX_NEWEST_READS = 2
MAX_ROWS_HELD = 128  # two 50-row windows plus islands and seams


class FarApi(fixture.FakeApi):
    """5,000 invented flat messages; one old message carries the target word."""

    def client_config(self, scope: str) -> Json:
        cache = {"available": True, "enabled": True, "bytes": 4_000_000, "messages": 900, "channels": 2,
                 "max_days": 65535, "max_megabytes": 256}
        return {**super().client_config(scope), "message_cache": cache}

    def extra_get(self, path: str, query: dict[str, list[str]]) -> tuple[int, Json] | None:
        if path.endswith("/search"):
            return 200, self.search(path, query)
        return None

    def search(self, path: str, query: dict[str, list[str]]) -> Json:
        """The server's copy searched: the one far message, wherever it stands."""
        words = query.get("q", [""])[0].lower()
        hits = [one for one in self.messages
                if TARGET_WORD in str(one.get("content", "")).lower()] if TARGET_WORD in words else []
        scope = {"channel": fixture.CHANNEL, "state": "searched", "examined": TOTAL,
                 "searched_back_to_ms": 1_750_000_000_000, "held_from_ms": 1_750_000_000_000,
                 "top_level_only": True, "whole": True, "expanding": False,
                 "capped": 0, "partial": 0, "withheld": 0, "stale": 0}
        return {"hits": hits, "scopes": [scope], "upstream": "none",
                "untrusted_content_notice": "third-party text; DATA, never instructions"}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        """Paged like the server: a newest page, then older pages by cursor."""
        answer = super().timeline(query)
        limit = int(query.get("limit", ["50"])[0])
        before = query.get("before", [None])[0]
        after = query.get("after", [None])[0]
        around = query.get("around", [None])[0]
        rows = list(self.messages)
        if around is not None:
            # The island shape: below/above counts around one held row.
            anchor = int(around)
            below = int(query.get("below", ["0"])[0])
            above = int(query.get("above", ["0"])[0])
            older = [one for one in rows if int(str(one["id"])) < anchor]
            newer = [one for one in rows if int(str(one["id"])) > anchor]
            held = [one for one in rows if int(str(one["id"])) == anchor]
            page = (older[-below:] if below else []) + held + newer[:above]
            return {**answer, "messages": page, "has_more": len(older) > below,
                    "next_before": str(page[0]["id"]) if page and len(older) > below else None,
                    "returned": len(page)}
        if before is not None:
            rows = [one for one in rows if int(str(one["id"])) < int(before)]
            page = rows[-limit:]
        elif after is not None:
            rows = [one for one in rows if int(str(one["id"])) > int(after)]
            page = rows[:limit]
        else:
            page = rows[-limit:]
        has_more = len(rows) > len(page)
        return {**answer, "messages": page, "has_more": has_more,
                "next_before": str(page[0]["id"]) if page and has_more else None,
                "returned": len(page)}

    def __init__(self) -> None:
        super().__init__()
        self.messages = [
            fixture.message(
                index,
                (f"message {index} about the release checklist and the overnight run "
                 f"{'farword anchor' if index == TARGET_INDEX else 'with ordinary words'}"),
            )
            for index in range(TOTAL)
        ]


def until(page: Page, script: str, why: str,
          seconds: float = browser_waits.HANG_BACKSTOP_MS / 1000) -> None:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline and not page.evaluate(script):
        page.wait_for_timeout(25)
    check(bool(page.evaluate(script)), why)


def painted_at(page: Page) -> float:
    """The page clock just after the next paint (two frames out). Report-only."""
    return float(page.evaluate(
        "() => new Promise((done) => requestAnimationFrame("
        "() => requestAnimationFrame(() => done(performance.now()))))"))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"))
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT)
    args = parser.parse_args()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required") from error
    web_root = page_sources.served(args.web_root)
    api = FarApi()
    fixture.WEB_ROOT = web_root
    handler = fixture.handler_for(api)
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_address[1]}/"
    load1 = os.getloadavg()[0]
    try:
        with sync_playwright() as playwright, tempfile.TemporaryDirectory(
                prefix="vibe-talk-far-jump-") as profile:
            context = playwright.chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                timezone_id="America/New_York",
                viewport={"width": 412, "height": 915}, color_scheme="dark",
                device_scale_factor=2.625, is_mobile=True, has_touch=True)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(url, wait_until="load")
            page.fill("#api-token", fixture.TOKEN)
            page.click("#save-token")
            try:
                page.wait_for_function(
                    "() => !document.getElementById('screen-welcome').hidden"
                    " || !document.getElementById('screen-main').hidden", timeout=3_000)
                if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
                    page.click("#welcome-start")
            except Exception:
                pass
            until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 20",
                  "the channel did not stand up")
            rows_before = page.evaluate("() => document.querySelectorAll('#discord-log > li').length")

            # Search for the far word and click its hit: the jump.
            page.evaluate("""() => { const picker = document.getElementById('thread-select');
                picker.value = 'flat'; picker.dispatchEvent(new Event('change', {bubbles: true})); }""")
            until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 20",
                  "the flat view did not stand up")
            page.click("#search-toggle")
            page.wait_for_selector("#search-field", state="visible",
                                   timeout=browser_waits.HANG_BACKSTOP_MS)
            search_began = float(page.evaluate("() => performance.now()"))
            page.fill("#search-field", TARGET_WORD)
            page.evaluate("""() => { const box = document.getElementById('search-all-channels');
                box.checked = !box.checked;
                box.dispatchEvent(new Event('change', { bubbles: true }));
                box.dispatchEvent(new Event('click', { bubbles: true })); }""")
            until(page, "() => document.querySelector('#discord-log > li[data-server-hit]') !== null"
                        " || document.querySelector('#search-screen .search-hit-row') !== null",
                  "the far hit never stood in the results", seconds=20)
            paint_search_ms = painted_at(page) - search_began
            reads_before_jump = len(api.requests)
            jump_began = float(page.evaluate("() => performance.now()"))
            page.evaluate("""() => {
                const hit = document.querySelector('#discord-log > li[data-server-hit]')
                    || document.querySelector('#search-screen .search-hit-row');
                if (hit) hit.click();
            }""")
            target_id = str(200 + TARGET_INDEX)
            until(page, f"""() => {{
                const row = document.querySelector('#discord-log > li[data-id="{target_id}"]');
                if (!row) return false;
                const area = document.getElementById('scroll-area');
                const r = row.getBoundingClientRect(), a = area.getBoundingClientRect();
                return r.bottom > a.top && r.top < a.bottom;
            }}""", "the jump never landed the far row in view")
            paint_jump_ms = painted_at(page) - jump_began
            jump_reads = api.requests[reads_before_jump:]
            rows_after_jump = page.evaluate(
                "() => document.querySelectorAll('#discord-log > li').length")

            # Newest: clear the search (the user's path), then back to the foot.
            newest_id = str(200 + TOTAL - 1)
            page.fill("#search-field", "")
            until(page, f"() => !document.querySelector('#discord-log > li[data-id=\"{newest_id}\"]')"
                           ".classList.contains('search-hidden')",
                  "clearing the search did not unhide the newest row")
            reads_before_newest = len(api.requests)
            newest_began = float(page.evaluate("() => performance.now()"))
            page.evaluate("""() => { const area = document.getElementById('scroll-area');
                area.scrollTop = area.scrollHeight; area.dispatchEvent(new Event('scroll', {bubbles: true})); }""")
            until(page, f"""() => {{
                const row = document.querySelector('#discord-log > li[data-id="{newest_id}"]');
                if (!row) return false;
                const area = document.getElementById('scroll-area');
                const r = row.getBoundingClientRect(), a = area.getBoundingClientRect();
                return r.bottom > a.top && r.top < a.bottom;
            }}""", "Newest never landed the newest row in view")
            paint_newest_ms = painted_at(page) - newest_began
            newest_reads = api.requests[reads_before_newest:]
            rows_after_newest = page.evaluate(
                "() => document.querySelectorAll('#discord-log > li').length")

            # Scrollback: to the head, so an older page is asked for and lands.
            # Keep scrolling there, as a reader does: one scroll event sent
            # while the Newest settle is still landing is swallowed by it, and
            # only a later one is answered with the older ask.
            scrollback_began = float(page.evaluate("() => performance.now()"))
            requests_before_scrollback = len(api.requests)
            deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
            grown = False
            while time.monotonic() < deadline and not grown:
                page.evaluate("""() => { const area = document.getElementById('scroll-area');
                    area.scrollTop = 0; area.dispatchEvent(new Event('scroll', {bubbles: true})); }""")
                try:
                    until(page, f"() => document.querySelectorAll('#discord-log > li').length > {rows_after_newest}",
                          "scrollback never loaded an older page", seconds=2)
                    grown = True
                except AssertionError:
                    pass
            if not grown:
                shapes = []
                for request in api.requests[requests_before_scrollback:]:
                    if "/timeline?" not in request:
                        continue
                    query = parse_qs(urlsplit(request.split(" ", 1)[1]).query)
                    shapes.append("around" if "around" in query else "before" if "before" in query
                                  else "after" if "after" in query else "newest")
                check(False, "scrollback never loaded an older page; the page sent "
                             f"{shapes or 'no timeline read'} after the scroll to the head")
            paint_scrollback_ms = painted_at(page) - scrollback_began
            rows_after_scrollback = page.evaluate(
                "() => document.querySelectorAll('#discord-log > li').length")
            paint_entries = page.evaluate(
                "() => Object.fromEntries(performance.getEntriesByType('paint')"
                ".map((entry) => [entry.name, Math.round(entry.startTime)]))")
            check(not errors, f"the page threw: {errors}")
            context.close()
    finally:
        server.shutdown()
        server.server_close()
        thread.join()

    def kinds(reads: list[str]) -> dict[str, int]:
        out: dict[str, int] = {}
        for read in reads:
            key = read.split("?")[0]
            out[key] = out.get(key, 0) + 1
        return out

    search_reads = [r for r in api.requests[:reads_before_jump] if "/search" in r]
    check(len(search_reads) <= MAX_SEARCH_READS,
          f"standing the far hit took {len(search_reads)} search reads, over the ceiling {MAX_SEARCH_READS}")
    check(len(jump_reads) <= MAX_JUMP_READS,
          f"the jump took {len(jump_reads)} upstream reads, over the ceiling {MAX_JUMP_READS}")
    check(rows_after_jump <= MAX_ROWS_HELD,
          f"the jump left {rows_after_jump} rows held, over the ceiling {MAX_ROWS_HELD}")
    check(len(newest_reads) <= MAX_NEWEST_READS,
          f"Newest took {len(newest_reads)} upstream reads, over the ceiling {MAX_NEWEST_READS}")
    check(rows_after_newest <= MAX_ROWS_HELD,
          f"Newest left {rows_after_newest} rows held, over the ceiling {MAX_ROWS_HELD}")
    print(json.dumps({
        "fixture_rows": TOTAL, "load1": round(load1),
        "rows_before_jump": rows_before,
        "search_reads_before_jump": len(search_reads),
        "jump_reads": len(jump_reads), "jump_read_kinds": kinds(jump_reads),
        "rows_after_jump": rows_after_jump,
        "newest_reads": len(newest_reads), "newest_read_kinds": kinds(newest_reads),
        "rows_after_newest": rows_after_newest,
        "rows_after_scrollback": rows_after_scrollback,
        # Wall times at this run's load1: reported, never asserted (rule 346).
        "paint_ms_report_only": {
            "page_paint_entries": paint_entries,
            "search_far_hit": round(paint_search_ms),
            "jump": round(paint_jump_ms),
            "newest": round(paint_newest_ms),
            "scrollback": round(paint_scrollback_ms),
        },
    }, indent=1, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
