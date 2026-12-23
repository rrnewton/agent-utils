#!/usr/bin/env python3
"""The X on the right of the search bar closes it and puts the view back, in real Chromium.

`#1968 vibe-talk-search-close-x`. The owner, 2026-11-20: closing search by tapping the
magnifier again is not obvious, so the open bar grows a prominent X at its right-hand end.
This drives the real page (fixture API only, served on a kernel-picked loopback port):

  at 412x915 and 1280x800, in light and dark, keyboard closed (and open on the phone,
  played as a shrunken `visualViewport` the way tests/search_scroll_browser.py plays it):
  sign in, park mid-list, open search from the magnifier, type a query that filters,
  then click `#search-close` -> the bar folds, the query is cleared, every row is back,
  and: where the search's entry landed the reader on the newest hits, the hit they found
  stays where it stood (`#2423`; it used to put back the parked row), and where hits stood
  on the parked screen (no landing), the reader is on the parked row at the parked offset.
  The X itself: named "Close search", at least 44px square, the rightmost control in
  `#search-float`, overlapping neither the field nor any chip on the bar. And what a tap there
  reaches (`#2515`): `elementFromPoint` at the X's centre and four points inset from its corners
  returns the X, with the `#2490` date caption shown (the opened bar's focused, empty field; it
  steps aside under the phone keyboard) and hidden (a query typed). The negative control: the page
  with the caption raised over the bar's controls and taking taps loses points of the X to it.

Pass --screenshots DIR to keep a PNG of the open bar and the restored view per profile.
"""

from __future__ import annotations

import argparse
import os
import tempfile
from datetime import datetime
from pathlib import Path
from typing import TYPE_CHECKING
from zoneinfo import ZoneInfo

import bookmark_browser as fixture
import search_clear_stays_browser as clear_walk
from bookmark_browser import AGENT, CHANNEL, TOKEN, FakeApi, Json, check, serve
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, Page, Playwright

ZONE = "America/New_York"
NOW = datetime(2026, 10, 12, 12, 0, tzinfo=ZoneInfo(ZONE))
OWNER = {"author": "owner", "author_id": "1000000000000000007", "author_is_bot": False}
KEYBOARD_PX = 340

IOS_VIEWPORT_JS = """(() => {
    const real = window.visualViewport;
    const events = new EventTarget();
    const sim = {height: null, offsetTop: 0};
    const fake = {
        get width() { return real.width; },
        get height() { return sim.height === null ? real.height : sim.height; },
        get offsetTop() { return sim.offsetTop; },
        get offsetLeft() { return 0; },
        get pageTop() { return window.scrollY + sim.offsetTop; },
        get pageLeft() { return window.scrollX; },
        get scale() { return real.scale; },
        addEventListener: (type, fn, options) => events.addEventListener(type, fn, options),
        removeEventListener: (type, fn, options) => events.removeEventListener(type, fn, options),
    };
    Object.defineProperty(window, 'visualViewport', {configurable: true, get: () => fake});
    window.__iosKeyboard = (height) => { sim.height = height; events.dispatchEvent(new Event('resize')); };
    window.__iosClose = () => { sim.height = null; events.dispatchEvent(new Event('resize')); };
})();"""

STATE_JS = """() => {
  const area = document.getElementById('scroll-area');
  const shown = [...document.querySelectorAll('#discord-log > li[data-id]:not(.search-hidden)')];
  const clip = area.getBoundingClientRect();
  const visible = shown.filter((li) => { const r = li.getBoundingClientRect();
    return r.bottom > clip.top && r.top < clip.bottom; });
  const box = (el) => { const r = el.getBoundingClientRect();
    return {left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height}; };
  const close = document.getElementById('search-close');
  const bar = document.getElementById('search-float');
  // A control takes taps. The date caption (`#2490`) is the bar's last line, painted under the
  // controls; its box reaches up behind them over the bar's rounded foot and takes no taps there
  // (pointer-events: none; only its own line does, through ::after), so it is not a control here.
  const others = [...bar.children].filter((el) => el !== close && !el.hidden
    && getComputedStyle(el).pointerEvents !== 'none');
  return {top: area.scrollTop,
    firstVisible: visible.length ? visible[0].dataset.id : null,
    shown: shown.length,
    closeHidden: close.hidden, closeLabel: close.getAttribute('aria-label'),
    closeBox: box(close), barBox: box(bar),
    fieldHidden: document.getElementById('search-field').hidden,
    query: document.getElementById('search-field').value,
    searching: document.getElementById('screen-main').hasAttribute('data-searching'),
    overlap: others.some((el) => { const r = el.getBoundingClientRect(); const c = close.getBoundingClientRect();
      return r.left < c.right && c.left < r.right && r.top < c.bottom && c.top < r.bottom; })};
}"""


# `#2515 search-close-x-hit-test`: what a tap at the X actually reaches. A box comparison cannot see a
# layer stacked over the bar or a pseudo-element's hit area (the `#2490` caption's line takes taps
# through `::after`), so the X is hit-tested at its centre and four points inset from its corners
# (inside its rounded hit area). Each must land on the X or inside it; a miss names what took it.
X_HITS_JS = """() => {
    const close = document.getElementById('search-close');
    const r = close.getBoundingClientRect();
    const misses = [];
    for (const [fx, fy] of [[0.5, 0.5], [0.3, 0.3], [0.7, 0.3], [0.3, 0.7], [0.7, 0.7]]) {
        const hit = document.elementFromPoint(r.left + fx * r.width, r.top + fy * r.height);
        if (!(hit === close || (hit && close.contains(hit)))) {
            misses.push({at: [fx, fy], hit: hit ? (hit.id || String(hit.className) || hit.tagName) : null});
        }
    }
    const hint = document.getElementById('search-date-hint');
    const caption = Boolean(hint) && hint.getClientRects().length > 0 && getComputedStyle(hint).visibility !== 'hidden';
    return {misses: misses, caption: caption};
}"""

# The negative control's page: the date caption raised over the bar's controls, its box taking taps.
CAPTION_UNDER = "  z-index: -1;\n  /* The containing block is the bar's padding box"
CAPTION_OVER = "  z-index: 5;\n  /* The containing block is the bar's padding box"
CAPTION_NO_TAPS = "  white-space: nowrap;\n  pointer-events: none;\n}\n\n/* The caption line's taps"
CAPTION_TAPS = "  white-space: nowrap;\n  pointer-events: auto;\n}\n\n/* The caption line's taps"


def x_hits(page: Page) -> Json:
    found = page.evaluate(X_HITS_JS)
    return found if isinstance(found, dict) else {}


def message_id(index: int) -> str:
    return f"88000000000000000{index:02d}"


class CloseApi(FakeApi):
    """Forty messages today; needle in the last fifteen, haystack in all."""

    def __post_init__(self) -> None:
        for index in range(40):
            sent = NOW.replace(hour=8, minute=0).timestamp() + index * 300
            stamp = datetime.fromtimestamp(sent, tz=ZoneInfo("UTC")).isoformat().replace("+00:00", "Z")
            words = f"haystack note {index}" + (" needle" if index >= 25 else "")
            self.messages.append({
                "id": message_id(index), "channel_id": CHANNEL["id"], "timestamp": stamp,
                "spoken_time": "", "reply_to": None, **(OWNER if index % 2 else AGENT),
                "content": words,
            })

    def client_config(self) -> Json:
        return {**super().client_config(), "owner_author_id": OWNER["author_id"],
                "discuss_available": True}


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help="directory holding the page to serve")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per stage into")
    return parser.parse_args()


def number(state: Json, key: str) -> float:
    value = state.get(key)
    return float(value) if isinstance(value, (int, float)) else 0.0


def box_of(state: Json, key: str) -> dict[str, float]:
    value = state.get(key)
    if not isinstance(value, dict):
        return {}
    return {str(k): float(v) if isinstance(v, (int, float)) else 0.0 for k, v in value.items()}


def sign_in(page: Page, keyboard: bool) -> None:
    """Sign in (the keyboard up first where it is played) and wait for the channel's 40 rows."""
    if keyboard:
        page.evaluate(f"() => window.__iosKeyboard(window.innerHeight - {KEYBOARD_PX})")
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    page.wait_for_function("() => document.querySelectorAll('#discord-log > li[data-id]').length === 40",
                           timeout=10_000)


def walk(page: Page, label: str, shots: Path | None, keyboard: bool) -> None:
    def state() -> Json:
        found = page.evaluate(STATE_JS)
        return found if isinstance(found, dict) else {}

    def shot(name: str) -> None:
        if shots is not None:
            page.screenshot(path=str(shots / f"{label}-{name}.png"))

    sign_in(page, keyboard)
    check(state().get("closeHidden") is True, f"{label}: the X stands with the search closed")

    # Park mid-list, then search from there: the place the X must put back.
    page.evaluate("() => { const a = document.getElementById('scroll-area'); a.scrollTop = Math.round((a.scrollHeight - a.clientHeight) / 2); }")
    page.wait_for_function("() => document.getElementById('scroll-area').scrollTop > 100", timeout=10_000)
    parked = state()
    # `#1734`: with a hit on the parked screen the search's entry lands nowhere; with none it lands the
    # reader on the newest hits. Which of the two the X then honours differs (`#2423`, below).
    # The screen the reader sees: above an open keyboard (the shrunken `visualViewport`) and the dock.
    hit_parked = page.evaluate("""() => { const area = document.getElementById('scroll-area');
      const clip = area.getBoundingClientRect();
      let foot = clip.top + area.clientHeight;
      const visual = window.visualViewport;
      if (visual && visual.height > 0) foot = Math.min(foot, visual.offsetTop + visual.height);
      const dock = document.getElementById('dock');
      if (dock && dock.getClientRects().length) { const top = dock.getBoundingClientRect().top; if (top > clip.top && top < foot) foot = top; }
      return [...document.querySelectorAll('#discord-log > li[data-id]')].some((li) => {
        const r = li.getBoundingClientRect();
        return /needle/.test(li.textContent || '') && r.bottom > clip.top && r.top < foot; }); }""")
    page.click("#search-toggle")
    page.wait_for_selector("#search-close", state="visible", timeout=10_000)
    if keyboard:
        # The viewport shrank before sign-in, while nothing typing held the focus, so the page
        # only decides the keyboard is up when opening focuses the field — and the focusin
        # listener defers that decision a task (`afterThisTask`). The X is visible before it
        # lands, and the date caption steps aside only under `data-keyboard="open"`, so wait
        # for the decision itself rather than racing the deferred task (the farm solo of
        # 2026-12-22 red this walk alone, and a probe found the caption still standing in
        # five of eight openings).
        browser_waits.wait_until(
            page, "() => document.documentElement.getAttribute('data-keyboard') === 'open'",
            f"{label}: the page deciding the keyboard is up once the field takes the focus")
    open_state = state()
    box = box_of(open_state, "closeBox")
    check(open_state.get("closeLabel") == "Close search", f"{label}: the X is named {open_state.get('closeLabel')!r}")
    check(box.get("width", 0.0) >= 44 and box.get("height", 0.0) >= 44,
          f"{label}: the X target is {box.get('width')}x{box.get('height')}, under 44px")
    bar = box_of(open_state, "barBox")
    check(abs(box.get("right", 0.0) - bar.get("right", 0.0)) <= 6,
          f"{label}: the X is not at the right of the bar ({box.get('right')} vs bar {bar.get('right')})")
    check(open_state.get("overlap") is not True, f"{label}: the X overlaps another control on the bar")
    # `#2515`: a tap at the X reaches the X, with the date caption shown (it steps aside under the
    # phone keyboard, so there it is hidden here too) ...
    hits = x_hits(page)
    check(hits.get("caption") is (not keyboard),
          f"{label}: the date caption {'stands' if keyboard else 'does not stand'} on the opened bar's empty field: {hits}")
    check(hits.get("misses") == [], f"{label}: a tap at the X reaches something else, caption shown={hits.get('caption')}: {hits}")
    shot("search-open")

    page.fill("#search-field", "needle")
    page.wait_for_function("() => document.querySelectorAll('#discord-log > li[data-id]:not(.search-hidden)').length === 15",
                           timeout=10_000)
    # ... and hidden, with a query typed.
    hits = x_hits(page)
    check(hits.get("caption") is False, f"{label}: the date caption stands over a typed query: {hits}")
    check(hits.get("misses") == [], f"{label}: a tap at the X reaches something else, caption hidden: {hits}")
    # `#2423`: where the entry landed the reader on the newest hits (none stood where they parked),
    # the hit their eye is on is what they found, and the X keeps it where it stands.
    seen = clear_walk.hits(page)
    found = clear_walk.hit_list(seen)
    check(bool(found), f"{label}: no hit stands on the screen after the search's entry ({seen})")
    target = str(found[0].get("id"))
    found_top = clear_walk.number(found[0].get("top"))
    shot("search-typed")
    page.click("#search-close")
    page.wait_for_function("() => document.querySelectorAll('#discord-log > li[data-id]:not(.search-hidden)').length === 40",
                           timeout=10_000)
    page.wait_for_function("() => document.getElementById('search-field').hidden && document.getElementById('search-close').hidden",
                           timeout=10_000)
    after = state()
    check(after.get("query") == "", f"{label}: the X left the query {after.get('query')!r} in the field")
    check(after.get("searching") is not True, f"{label}: the X left the bar's room at the head of the list")
    if hit_parked:
        # Typed where hits stood and closed with nothing found: the parked row and scroll come back
        # (`#243`, `#1968`; the liaison's scope for `#2423`).
        check(after.get("firstVisible") == parked.get("firstVisible"),
              f"{label}: the row at the head changed {parked.get('firstVisible')} -> {after.get('firstVisible')}")
        check(abs(number(after, "top") - number(parked, "top")) <= 2,
              f"{label}: closing with the X moved the scroll from {number(parked, 'top')} to {number(after, 'top')}")
    else:
        # `#2423` (owner 2026-11-27, liaison 1116): landed on the results, the found hit stays put,
        # where `#1968` used to put the parked row back.
        kept = page.evaluate("(id) => { const row = document.querySelector(`#discord-log > li[data-id=\"${id}\"]`); "
                             "return row ? row.getBoundingClientRect().top : null; }", target)
        check(isinstance(kept, (int, float)) and abs(float(kept) - found_top) <= 0.5,
              f"{label}: closing with the X moved the found hit {target} from {found_top} to {kept}")
    shot("search-closed-by-x")
    if keyboard:
        page.evaluate("() => window.__iosClose()")


def launch(playwright: Playwright, args: argparse.Namespace, profile: str, width: int, height: int,
           touch: bool, scheme: str) -> BrowserContext:
    context = playwright.chromium.launch_persistent_context(
        profile, headless=True, executable_path=args.browser_executable, timezone_id=ZONE,
        viewport={"width": width, "height": height}, color_scheme=scheme,  # type: ignore[arg-type]
        device_scale_factor=2.625 if touch else 1, is_mobile=touch, has_touch=touch,
    )
    browser_waits.hot_host_timeouts(context)
    context.add_init_script(IOS_VIEWPORT_JS)
    return context


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required") from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    web_root = page_sources.served(args.web_root)
    report: list[str] = []
    profiles = (("phone", 412, 915, True, (False, True)), ("desk", 1280, 800, False, (False,)))
    with sync_playwright() as playwright:
        for scheme in ("light", "dark"):
            for label, width, height, touch, keyboards in profiles:
                for keyboard in keyboards:
                    api = CloseApi()
                    server, thread, url = serve(api, web_root)
                    try:
                        with tempfile.TemporaryDirectory(prefix="vibe-talk-search-close-") as profile:
                            context = launch(playwright, args, profile, width, height, touch, scheme)
                            context.clock.set_fixed_time(NOW)
                            page = context.pages[0]
                            errors: list[str] = []
                            page.on("pageerror", lambda error: errors.append(str(error)))
                            page.goto(url, wait_until="load")
                            name = f"{scheme}-{label}-{'keyboard' if keyboard else 'nokeyboard'}"
                            walk(page, name, args.screenshots, keyboard)
                            check(not errors, f"{name}: the page threw: {errors}")
                            context.close()
                            report.append(f"{name} {width}x{height}: the X closed search and kept the found hit (or the parked row) where it stood; "
                                          f"all 5 hit points reached the X with the date caption {'hidden (keyboard up) and hidden' if keyboard else 'shown and hidden'}")
                    finally:
                        api.stopping.set()
                        server.shutdown()
                        server.server_close()
                        thread.join()
        # THE NEGATIVE CONTROL (`#2515`): the page with the date caption raised over the bar's controls,
        # its box taking taps, built from patched sources exactly as the page is. The X's box is the same,
        # so only the hit test can see it: it must lose points of the X to the caption.
        with tempfile.TemporaryDirectory(prefix="vibe-talk-search-close-control-") as copy:
            control_root = page_sources.variant(web_root, Path(copy), [
                ("voice.css", CAPTION_UNDER, CAPTION_OVER), ("voice.css", CAPTION_NO_TAPS, CAPTION_TAPS)])
            api = CloseApi()
            server, thread, url = serve(api, control_root)
            try:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-search-close-") as profile:
                    context = launch(playwright, args, profile, 1280, 800, False, "light")
                    context.clock.set_fixed_time(NOW)
                    page = context.pages[0]
                    page.goto(url, wait_until="load")
                    sign_in(page, False)
                    page.click("#search-toggle")
                    page.wait_for_selector("#search-close", state="visible", timeout=10_000)
                    control = x_hits(page)
                    context.close()
            finally:
                api.stopping.set()
                server.shutdown()
                server.server_close()
                thread.join()
            found = control.get("misses")
            misses: list[object] = list(found) if isinstance(found, list) else []
            check(control.get("caption") is True and len(misses) > 0
                  and all(isinstance(m, dict) and m.get("hit") == "search-date-hint" for m in misses),
                  f"control: with the caption raised over the bar and taking taps, the X lost no point to it: {control}")
            report.append(f"control light-desk 1280x800: the caption raised over the bar took {len(misses)} of the X's 5 points "
                          "(the box check alone cannot see it)")
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
