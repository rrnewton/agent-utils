#!/usr/bin/env python3
"""A refresh notice goes when it stops being true (`#3235`).

A rate-limited provider paints one dated page notice rather than a failure
per view (`#3331`). A failed refresh draws its pill with a dismiss control,
a later success clears it, dismissing one notice doesn't hide a different
error under it, and the older-history error names vibe-talk. Phone and
desk, both schemes.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import offline_cache_browser as fixture
from offline_cache_browser import TOKEN, Json, check, handler_for
from two_column_browser import ColumnsApi, Desk
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType

MEASURE_JS = """() => {
    const drawn = (e) => Boolean(e) && e.getClientRects().length > 0;
    const box = (e) => { const r = e.getBoundingClientRect();
        return {left: r.left, top: r.top, right: r.right, bottom: r.bottom}; };
    const hit = (e) => { if (!drawn(e)) return false; const r = e.getBoundingClientRect();
        const found = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
        return found === e || e.contains(found); };
    const area = document.getElementById('scroll-area').getBoundingClientRect();
    const inList = (e) => { if (!drawn(e)) return false; const r = e.getBoundingClientRect();
        return r.bottom > area.top && r.top < area.bottom; };
    const badge = [...document.querySelectorAll('#discord-log .thread-badge')].find(inList) || null;
    const strips = [...document.querySelectorAll('#discord-log .reactions')].filter(inList);
    const strip = strips.length ? strips[strips.length - 1] : null;
    const reactions = strip ? [...strip.querySelectorAll('.reaction')] : [];
    const byId = (id) => document.getElementById(id);
    return {
        fresh: drawn(byId('channel-freshness')) ? box(byId('channel-freshness')) : null,
        update: drawn(byId('page-update')) ? box(byId('page-update')) : null,
        glass: drawn(byId('search-toggle')) ? box(byId('search-toggle')) : null,
        badge: badge ? {...box(badge), id: badge.closest('li')?.getAttribute('data-id')} : null,
        status: drawn(byId('status-line')) && !byId('status-line').hidden ? box(byId('status-line')) : null,
        reactions: reactions.map(box),
        hits: {update: hit(byId('page-update')), glass: hit(byId('search-toggle')), badge: hit(badge),
               reactions: reactions.map(hit), dismiss: hit(byId('dismiss-status'))},
    };
}"""

BADGE_ON_LINE_JS = """() => {
    const pill = document.getElementById('channel-freshness');
    const area = document.getElementById('scroll-area');
    const badge = [...document.querySelectorAll('#discord-log .thread-badge')]
        .find((e) => e.getClientRects().length && e.getBoundingClientRect().bottom > area.getBoundingClientRect().top);
    return Boolean(badge) && Math.abs(badge.getBoundingClientRect().top - pill.getBoundingClientRect().top) < 2;
}"""

FOOT_CLEAR_JS = """() => {
    const toast = document.getElementById('status-line');
    if (toast.hidden || !toast.getClientRects().length) return false;
    const area = document.getElementById('scroll-area').getBoundingClientRect();
    const strips = [...document.querySelectorAll('#discord-log .reactions')]
        .filter((e) => { const r = e.getBoundingClientRect(); return r.bottom > area.top && r.top < area.bottom; });
    if (!strips.length) return false;
    const t = toast.getBoundingClientRect();
    // Clear is the condition the walk asserts below -- no reaction chip of the last card
    // intersects the toast -- not the strip ending above the toast's top. On a loaded host
    // the pill's rise over the composer (`placeChipsOverComposer`, driven by resize
    // observers a starved main thread delivers late) lands after the scroll: the strip
    // then stands wholly below the pill, clear of it, while its bottom is still below
    // the pill's top, so the old proxy never held and the wait ran out its deadline
    // against a state that was already good (#1765).
    return [...strips[strips.length - 1].querySelectorAll('.reaction')].every((chip) => {
        const r = chip.getBoundingClientRect();
        return !(r.left < t.right - 0.5 && t.left < r.right - 0.5
                 && r.top < t.bottom - 0.5 && t.top < r.bottom - 0.5);
    });
}"""


class ChipApi(ColumnsApi):
    failed = True
    rate_limited = True
    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        if self.failed:
            answer["refresh_failed"] = "vibe-talk couldn't reach the chat service for this channel."
            answer["as_of"] = "2026-01-05T08:00:00Z"
            if self.rate_limited:
                answer["stale_reason"] = "provider_rate_limited"
        return answer

    """The live-pill channel, with reaction chips on its first and last messages."""

    def __init__(self) -> None:
        super().__init__()
        for index in (0, len(self.messages) - 1):
            self.messages[index]["reactions"] = [{"emoji": "👀", "count": 1}, {"emoji": "✅", "count": 2}]


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per state into")
    return parser.parse_args()


def num(value: object) -> float:
    assert isinstance(value, (int, float)), f"{value!r} is not a number"
    return float(value)


def box_of(found: Json, name: str) -> dict[str, object]:
    value = found[name]
    assert isinstance(value, dict), f"{name} is {value!r}, not a box"
    return value


def meets(one: dict[str, object], other: dict[str, object]) -> bool:
    return (num(one["left"]) < num(other["right"]) - 0.5 and num(other["left"]) < num(one["right"]) - 0.5
            and num(one["top"]) < num(other["bottom"]) - 0.5 and num(other["top"]) < num(one["bottom"]) - 0.5)


def clear(desk: Desk, found: Json, names: list[str], where: str) -> None:
    for index, name in enumerate(names):
        for other in names[index + 1:]:
            desk.check(found[name] is not None, f"{where}: {name} is not drawn: {found}")
            desk.check(found[other] is not None, f"{where}: {other} is not drawn: {found}")
            desk.check(not meets(box_of(found, name), box_of(found, other)),
                       f"{where}: {name} covers {other}: {found[name]} / {found[other]}")


def open_channel(desk: Desk, touch: bool) -> None:
    page = desk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    # `#1781`: sign-in lands on the channel, open in All.
    desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length === 24",
                  "the channel did not open in All")
    desk.wait_for("() => document.getElementById('channel-freshness').textContent.startsWith('Live')",
                  "the pill does not say the channel is live")
    page.evaluate("() => { document.getElementById('page-update').hidden = false; }")
    desk.wait_for("() => !document.getElementById('page-update').hidden"
                  " && document.getElementById('page-update').getClientRects().length > 0",
                  "the reload chip did not appear beside the pill")
    desk.settled()


def banner_walk(desk: Desk, api: ChipApi) -> None:
    page = desk.page
    desk.wait_for("() => document.getElementById('channel-freshness').textContent.includes('rate-limited since')",
                  "the rate limit drew no dated page notice")
    shown = page.evaluate("""() => [...document.querySelectorAll('body *')]
        .filter((e) => e.getClientRects().length && getComputedStyle(e).visibility !== 'hidden'
            && [...e.childNodes].some((n) => n.nodeType === 3 && n.textContent.includes('rate-limited since')))
        .map((e) => e.id || e.className)""")
    desk.check(shown == ["channel-freshness"], f"the ceiling was painted on {shown}, not one surface")
    desk.check(page.locator("#side-freshness").is_hidden(), "the side line repeated the ceiling")
    desk.shot("0-rate-limited")
    api.rate_limited = False
    page.reload(wait_until="load")
    desk.wait_for("() => document.getElementById('channel-freshness').textContent.includes('Refresh failed')",
                  "the failed refresh drew no pill")
    desk.check(not page.locator("#channel-freshness-dismiss").is_hidden(), "the pill has no dismiss control")
    desk.shot("1-refresh-failed")
    page.click("#channel-freshness-dismiss")
    desk.wait_for("() => document.getElementById('channel-freshness').hidden", "the X didn't dismiss it")
    # A different error must not be hidden by that dismissal.
    page.evaluate("""() => { const n=document.getElementById('status-line');
      document.getElementById('status').textContent="vibe-talk couldn't get older history.";
      n.removeAttribute('data-idle'); n.hidden=false; }""")
    desk.wait_for("() => !document.getElementById('status-line').hidden", "the second error stayed hidden")
    words = page.locator("#status").text_content() or ""
    desk.check("vibe-talk" in words and "Slack" not in words, f"the error names the wrong counterparty: {words!r}")
    desk.shot("2-second-error")
    api.failed = False
    page.reload(wait_until="load")
    desk.wait_for("() => { const p=document.getElementById('channel-freshness');"
                  " return !p.textContent.includes('Refresh failed'); }",
                  "a successful refresh left the failure standing")
    desk.shot("3-success-clears")
    desk.notes.append("a failed refresh showed with its X, the X dismissed it without hiding a different error, and success cleared it")


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int,
         scale: float, touch: bool, stacked: bool, scheme: Literal["dark", "light"] = "dark") -> str:
    api = ChipApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-floating-chips-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme=scheme,
                device_scale_factor=scale, is_mobile=touch, has_touch=touch)
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, label, width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length > 0", "no channel")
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
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required: python3 -m pip install --user playwright && "
                         "python3 -m playwright install chromium") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report = []
    with sync_playwright() as playwright:
        for scheme in ("dark", "light"):
            report.append(walk(playwright.chromium, args, f"phone-412-{scheme}", 412, 915, 2.6, True, True, scheme))
            report.append(walk(playwright.chromium, args, f"desk-1280-{scheme}", 1280, 800, 1.0, False, False, scheme))
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
