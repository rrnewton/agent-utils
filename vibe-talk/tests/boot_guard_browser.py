#!/usr/bin/env python3
"""A start act that throws never leaves the page with no screen (`#2569 walk-boot-signin-stall`), in Chromium.

The boot ran its start acts in a plain loop: one that threw skipped every act after it, the sign-in screen's
included, and left a page with no screen at all. This walk breaks one act on purpose in the real browser: the
page script is served with the control bar's start act rewritten to throw. At 393x852 by touch and 1280x800,
in light and dark:

- the sign-in screen still comes up;
- the page's error panel, in its flow above the screens and never over the sign-in, and on a phone 16 px from
  each side (R10), says once
  "Couldn't start the control bar; the rest of the page works.";
- past the panel's 12 s self-clear time the sentence still stands and the sign-in field has not moved (0.5 px),
  and x takes it away (a boot failure stays until the reader dismisses it, the liaison's 1286);
- the failure is logged once to the console, and nothing escapes as an uncaught page error;
- the rest of the page works: signing in reaches the main screen.

Pass --screenshots DIR for one still of each case's error state.
"""

from __future__ import annotations

import argparse
import re
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal

import offline_cache_browser as fixture
from offline_cache_browser import TOKEN, FakeApi, check, handler_for
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page, Route

SIZES = (("phone", 393, 852, True), ("desk", 1280, 800, False))
SCHEMES: tuple[Literal["light", "dark"], ...] = ("light", "dark")
SENTENCE = "Couldn't start the control bar; the rest of the page works."
# The control bar's start act's call, as the page build serves it (the build keeps the page's names).
ACT = re.compile(re.escape("barPlacement.set(barPlacement.stored())"))
BROKEN = '(() => { throw new Error("forced by the walk: the control bar"); })()'


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory for one PNG of each case's error state")
    return parser.parse_args()


def break_the_control_bar(route: Route) -> None:
    """Serve the page script with the control bar's start act throwing, and nothing else changed."""
    answer = route.fetch()
    body = answer.text()
    found = len(ACT.findall(body))
    check(found == 1, f"the page script holds the control bar's start call {found} times, not once")
    route.fulfill(response=answer, body=ACT.sub(lambda _match: BROKEN, body))


def walk(chromium: BrowserType, label: str, width: int, height: int, touch: bool, scheme: Literal["light", "dark"],
         shots: Path | None) -> str:
    api = FakeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    case = f"{label}-{scheme}"
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-boot-guard-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, viewport={"width": width, "height": height},
                color_scheme=scheme, has_touch=touch, is_mobile=touch)
            browser_waits.hot_host_timeouts(context)
            page: Page = context.pages[0]
            errors: list[str] = []
            logged: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.on("console", lambda message: logged.append(message.text) if message.type == "error" else None)
            page.route("**/assets/voice.*.js", break_the_control_bar)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            browser_waits.wait_until(page, "() => !document.getElementById('screen-signin').hidden",
                                     f"{case}: the sign-in screen after the control bar's start act threw")
            said = page.evaluate("() => ({ text: document.getElementById('error').textContent,"
                                 " shown: !document.getElementById('error-wrap').hidden })")
            check(bool(said["shown"]) and said["text"] == SENTENCE,
                  f"{case}: the error panel did not say {SENTENCE!r} (shown {said['shown']}, said {said['text']!r})")
            boxes = page.evaluate("""() => { const box = (id) => { const r = document.getElementById(id).getBoundingClientRect();
                return { top: r.top, bottom: r.bottom }; };
                return { panel: box('error-wrap'), screen: box('screen-signin'), field: box('api-token') }; }""")
            check(boxes["panel"]["bottom"] <= boxes["screen"]["top"] + 1 and boxes["panel"]["bottom"] <= boxes["field"]["top"],
                  f"{case}: the error panel stands over the sign-in screen: {boxes}")
            if shots is not None:
                page.screenshot(path=str(shots / f"{case}-start-failed.png"))
            if touch:
                # R10 (docs/ui-rules.md): the phone's 16 px side margins, the panel's edges with the page's column.
                edges = page.evaluate("() => { const r = document.getElementById('error-wrap').getBoundingClientRect();"
                                      " return { left: r.left, right: window.innerWidth - r.right }; }")
                check(abs(float(edges["left"]) - 16) <= 0.5 and abs(float(edges["right"]) - 16) <= 0.5,
                      f"{case}: the error panel stands {edges['left']:.1f} px and {edges['right']:.1f} px from the screen's "
                      "sides, not the phone's 16 px margin (R10)")
            # The liaison's 1286: a boot failure stays until x, so the sign-in field never moves on its own while a
            # token is typed. Past the panel's 12 s self-clear by the page's own clock: a timer armed now, after the
            # panel's, can fire only after it.
            field_top = float(page.evaluate("() => document.getElementById('api-token').getBoundingClientRect().top"))
            page.evaluate("() => new Promise((done) => setTimeout(done, 12_500))")
            later = page.evaluate("() => ({ shown: !document.getElementById('error-wrap').hidden,"
                                  " field: document.getElementById('api-token').getBoundingClientRect().top })")
            check(bool(later["shown"]), f"{case}: the boot failure's sentence took itself away after the panel's self-clear time")
            moved = abs(float(later["field"]) - field_top)
            check(moved <= 0.5, f"{case}: the sign-in field moved {moved:.3f} px while the sentence stood (limit 0.5)")
            page.click("#dismiss-error")
            browser_waits.wait_until(page, "() => document.getElementById('error-wrap').hidden", f"{case}: x taking the sentence away")
            once = [line for line in logged if "couldn't start the control bar" in line]
            check(len(once) == 1, f"{case}: the failure was logged {len(once)} times, not once: {logged}")
            check(not errors, f"{case}: a start act's throw escaped as a page error: {errors}")
            # The rest of the page works: sign in, past the first-run Welcome where it shows, to the main screen.
            page.fill("#api-token", TOKEN)
            page.click("#save-token")
            browser_waits.wait_until(page, "() => !document.getElementById('screen-welcome').hidden"
                                           " || !document.getElementById('screen-main').hidden",
                                     f"{case}: the Welcome or main screen after signing in")
            if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
                page.click("#welcome-start")
            browser_waits.wait_until(page, "() => !document.getElementById('screen-main').hidden",
                                     f"{case}: the main screen after signing in")
            context.close()
            return (f"{case} {width}x{height}: sign-in up after the throw; the panel said {SENTENCE!r} above the sign-in "
                    f"(panel foot {boxes['panel']['bottom']:.0f} px, screen top {boxes['screen']['top']:.0f} px); "
                    f"logged once; after the self-clear time the sentence stood and the field moved {moved:.3f} px; "
                    "x took it away; signed in to the main screen")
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
    with sync_playwright() as playwright:
        for label, width, height, touch in SIZES:
            for scheme in SCHEMES:
                print(walk(playwright.chromium, label, width, height, touch, scheme, args.screenshots), flush=True)
    print(f"boot guard: {len(SIZES) * len(SCHEMES)} case(s) passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
