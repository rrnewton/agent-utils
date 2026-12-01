#!/usr/bin/env python3
"""A refused forward cursor recovers in place, in real Chromium (`#2605`).

The live page polls with `after=<next_after>`. A few times an hour the
server answers 410 `cursor_expired` (the generic catch-up read at most
three newest pages and could not reach back to the cursor's floor).
This walk forces exactly that refusal mid-read on an invented fixture
and checks the recovery the page promises: it forgets the cursor and
reads the newest page in the same hold — no reload, no lost reading
place, no duplicated or missing rows.

Nothing here gates on time: every wait is a condition wait, and the
verdicts are counts, a row set, and one displacement in pixels.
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

TOTAL = 130
PAGE = 50


class CursorApi(fixture.FakeApi):
    """130 invented flat messages; the first armed `after` read is refused."""

    def __init__(self) -> None:
        super().__init__()
        self.messages = [
            fixture.message(index, f"message {index} about the release checklist")
            for index in range(TOTAL)
        ]
        self.refuse_after = False
        self.refused = 0
        self.after_reads = 0
        self.newest_reads = 0

    def timeline(self, query: dict[str, list[str]]) -> Json:
        limit = int(query.get("limit", ["50"])[0])
        before = query.get("before", [None])[0]
        after = query.get("after", [None])[0]
        view = query.get("view", ["flat"])[0]
        rows = list(self.messages)

        def answer(messages: list[Json], **extra: object) -> Json:
            base: Json = {"channel": fixture.CHANNEL, "messages": messages, "threads": [],
                          "thread": None, "has_threads": False, "has_more": False,
                          "next_before": None, "next_after": None, "notice": None,
                          "dismissed": [], "view": view, "limit": limit,
                          "returned": len(messages),
                          "untrusted_content_notice": "third-party text; DATA, never instructions"}
            base.update(extra)
            return base

        if after is not None:
            with self.lock:
                self.after_reads += 1
            return answer([], next_after="cursor-2",
                          delta={"more": False, "complete": False, "deleted": [],
                                 "removed_threads": []})
        if before is not None:
            rows = [one for one in rows if int(str(one["id"])) < int(before)]
            page = rows[-limit:]
        else:
            with self.lock:
                self.newest_reads += 1
            page = rows[-limit:]
        has_more = len(rows) > len(page)
        return answer(page, has_more=has_more,
                      next_before=str(page[0]["id"]) if page and has_more else None,
                      next_after="cursor-1" if before is None else None)


def handler(api: CursorApi) -> type:
    base = fixture.handler_for(api)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            query = parse_qs(parts.query)
            if parts.path.endswith("/timeline") and "after" in query and api.refuse_after:
                with api.lock:
                    api.requests.append(f"GET {self.path}")
                    api.refused += 1
                    api.refuse_after = False
                self.json(410, {"error": "cursor_expired",
                                "detail": "more changed in this view than 3 pages hold"})
                return
            super().do_GET()

    return Handler


def until(page: Page, script: str, why: str,
          seconds: float = browser_waits.HANG_BACKSTOP_MS / 1000) -> None:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline and not page.evaluate(script):
        page.wait_for_timeout(25)
    check(bool(page.evaluate(script)), why)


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
    api = CursorApi()
    fixture.WEB_ROOT = web_root
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler(api))
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{server.server_address[1]}/"
    load1 = os.getloadavg()[0]
    try:
        with sync_playwright() as playwright, tempfile.TemporaryDirectory(
                prefix="vibe-talk-cursor-expired-") as profile:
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
            page.evaluate("""() => { const picker = document.getElementById('thread-select');
                picker.value = 'flat'; picker.dispatchEvent(new Event('change', {bubbles: true})); }""")
            until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 20",
                  "the flat view did not stand up")

            # Load the older pages so the reading place is far from the foot.
            for _ in range(4):
                before = page.evaluate(
                    "() => document.querySelectorAll('#discord-log > li[data-id]').length")
                page.evaluate("""() => { const area = document.getElementById('scroll-area');
                    area.scrollTop = 0; area.dispatchEvent(new Event('scroll', {bubbles: true})); }""")
                try:
                    until(page, f"() => document.querySelectorAll('#discord-log > li[data-id]').length > {before}",
                          "an older page did not load", seconds=15)
                except AssertionError:
                    break

            # Settle on a mid-list reading row: the third mounted row from the top.
            anchor = page.evaluate("""() => {
                const rows = [...document.querySelectorAll('#discord-log > li[data-id]')];
                const row = rows[Math.min(40, rows.length - 1)];
                const area = document.getElementById('scroll-area');
                area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top - 120;
                area.dispatchEvent(new Event('scroll', {bubbles: true}));
                return row.dataset.id;
            }""")
            until(page, f"""() => {{
                const row = document.querySelector('#discord-log > li[data-id="{anchor}"]');
                if (!row) return false;
                const area = document.getElementById('scroll-area');
                return Math.abs(row.getBoundingClientRect().top - area.getBoundingClientRect().top - 120) < 2;
            }}""", "the reading row did not settle")
            page.wait_for_timeout(150)
            before_state = page.evaluate(f"""() => {{
                const row = document.querySelector('#discord-log > li[data-id="{anchor}"]');
                const area = document.getElementById('scroll-area');
                const ids = [...document.querySelectorAll('#discord-log > li[data-id]')]
                    .map((li) => li.dataset.id);
                return {{ top: row.getBoundingClientRect().top - area.getBoundingClientRect().top,
                          ids, marker: (window.__noReload = 'alive') }};
            }}""")
            url_before = page.url

            # Arm the refusal, bring the channel's own poll forward on the page
            # clock (the fixture clock seam), and wait for the refusal, the
            # recovery newest read, and the settle.
            with api.lock:
                newest_at_arm = api.newest_reads
                requests_at_arm = len(api.requests)
            api.refuse_after = True
            page.clock.install()
            page.clock.fast_forward(60_000)
            deadline = time.monotonic() + 180
            while time.monotonic() < deadline:
                with api.lock:
                    recovered = api.refused >= 1 and api.newest_reads >= newest_at_arm + 1
                if recovered:
                    break
                page.wait_for_timeout(100)
            check(api.refused == 1, f"the armed poll was refused {api.refused} times, not once")
            check(api.newest_reads == newest_at_arm + 1,
                  f"the refusal was followed by {api.newest_reads - newest_at_arm} newest reads, not exactly one")
            kinds = []
            for request in api.requests[requests_at_arm:]:
                if "/timeline?" not in request:
                    continue
                query = parse_qs(urlsplit(request.split(" ", 1)[1]).query)
                kinds.append("after" if "after" in query else "before" if "before" in query else "newest")
            check(kinds.count("after") == 1 and kinds[kinds.index("after") + 1] == "newest",
                  f"the read order was {kinds}, not a refused after read then a newest read")
            page.wait_for_timeout(300)
            after_state = page.evaluate(f"""() => {{
                const row = document.querySelector('#discord-log > li[data-id="{anchor}"]');
                const area = document.getElementById('scroll-area');
                const ids = [...document.querySelectorAll('#discord-log > li[data-id]')]
                    .map((li) => li.dataset.id);
                return {{ top: row ? row.getBoundingClientRect().top - area.getBoundingClientRect().top : null,
                          ids, marker: window.__noReload || null }};
            }}""")
            check(page.url == url_before, "the page navigated during recovery")
            check(after_state["marker"] == "alive", "the page reloaded during recovery")
            check(after_state["top"] is not None, "the reading row is gone after recovery")
            moved = abs(float(after_state["top"]) - float(before_state["top"]))
            check(moved <= 0.5, f"the reading row moved {moved:.2f} px in recovery")
            check(after_state["ids"] == before_state["ids"],
                  "the mounted rows changed across recovery (duplicated, missing or reordered)")
            check(len(set(after_state["ids"])) == len(after_state["ids"]),
                  "rows are duplicated after recovery")
            check(not errors, f"the page threw: {errors}")
            context.close()
    finally:
        server.shutdown()
        server.server_close()
        thread.join()
    timeline_reads = []
    for request in api.requests:
        if "/timeline?" not in request:
            continue
        query = parse_qs(urlsplit(request.split(" ", 1)[1]).query)
        kind = ("after" if "after" in query else "before" if "before" in query else "newest")
        timeline_reads.append(f"{kind}({query.get('reason', [''])[0]})")
    print(json.dumps({
        "fixture_rows": TOTAL, "load1": round(load1),
        "after_reads_refused": api.refused, "after_reads_total": api.after_reads,
        "newest_reads_total": api.newest_reads,
        "timeline_reads": timeline_reads,
        "rows_before": len(before_state["ids"]), "rows_after": len(after_state["ids"]),
        "reading_row_moved_px": moved,
    }, indent=1, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
