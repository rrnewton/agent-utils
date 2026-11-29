#!/usr/bin/env python3
"""A press on a search's unmatched line holds what stands just above its stretch (`#2552`).

While a search stands, a hidden stretch of held messages is said by a pressable line,
"… N unmatched messages …" (`#439`). A press shows the stretch. The stretch must open in
place: what stands just above it stays where it was, within 0.5 px (owner rule 370,
R12/R11) — for a line above its row that is the shown row before the stretch; for a line
below its row (after the last shown row) that is the row itself. Before this fix the press
held the page's reading row instead (a jump's landed row, a held filter row, else the
first row on screen), and the seam landing then put the first opened row at the head, so
what the reader was looking at jumped by hundreds of pixels on a phone.

This walk serves the checked-out page and the small fake API of
tests/offline_cache_browser.py from one loopback origin, over one flat channel of 54
long messages of which every sixth of the first 48 says the word, so a search for it
stands eight shown rows with a counted line in every gap, the last below its row. At 412x915 by touch,
1280x800 and 1920x1080 with a mouse: the reader scrolls (their own scroll) until a
middle line stands wholly in view below the search bar, the tap spot is confirmed with
elementFromPoint, "before" is taken once the list stands still (`#2538`), the line is
tapped where it stands, and what stood just above the opened stretch must still stand
within 0.5 px, with exactly the rows the line said now shown. Then the same for the
line below the last shown row. No page error, no horizontal overflow.

Pass --web-root DIR to run it against another copy of the page, --screenshots DIR to
keep a before/after PNG of each press, --profiles and --scheme to run part of it.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import parse_qs, unquote, urlsplit

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import TOKEN, FakeApi, Json, check, handler_for, message

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

WORD = "kestrel"
TOTAL = 54
HITS = tuple(i for i in range(48) if i % 6 == 5)
FILL = "The night lane hums along the harbour wall while the cranes rest and the tide turns. "
PROFILES = {"phone": (412, 915, True), "desk": (1280, 800, False), "desk2": (1920, 1080, False)}


class GapPressApi(FakeApi):
    """One flat channel: every sixth message says the word, the rest do not."""

    def __init__(self) -> None:
        super().__init__()
        self.messages = [
            message(i, f"Message {i}. {WORD + ' ' if i in HITS else ''}" + FILL * 3)
            for i in range(TOTAL)
        ]
        self.threads = []

    def search(self, path: str, query: dict[str, list[str]]) -> Json:
        scope = {"channel": fixture.CHANNEL, "state": "searched", "examined": TOTAL,
                 "searched_back_to_ms": 1_750_000_000_000, "held_from_ms": 1_750_000_000_000,
                 "top_level_only": True, "whole": True, "expanding": False,
                 "capped": 0, "partial": 0, "withheld": 0, "stale": 0}
        return {"hits": [], "scopes": [scope], "upstream": "none",
                "untrusted_content_notice": "third-party text; DATA, never instructions"}


def gap_handler_for(api: GapPressApi) -> type:
    base = handler_for(api)

    class Handler(base):  # type: ignore[misc, valid-type]
        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            parts = urlsplit(self.path)
            if unquote(parts.path).endswith("/search"):
                with api.lock:
                    api.requests.append(f"GET {self.path}")
                self.json(200, api.search(parts.path, parse_qs(parts.query)))
                return
            super().do_GET()

    return Handler


# Every standing unmatched line: its carrier row id, side, count said, tap spot, and
# whether it stands wholly in view below the search bar and tappable there.
LINES_JS = """() => { const a = document.getElementById('scroll-area'); const b = a.getBoundingClientRect();
  const foot = b.top + a.clientHeight; let bar = b.top;
  for (const one of document.querySelectorAll('#search-float, #search-float *, #search-bucket-row, #search-bucket-row *')) {
    if (one.getClientRects().length === 0) continue; const box = one.getBoundingClientRect();
    if (box.bottom > bar && box.top < b.top + a.clientHeight / 2) bar = box.bottom; }
  const out = [];
  for (const line of document.querySelectorAll('#discord-log > li > .row-seam')) {
    if (line.getClientRects().length === 0) continue; const m = /(\\d+)\\s+unmatched/.exec(line.textContent || '');
    if (!m) continue; const r = line.getBoundingClientRect(); const host = line.parentElement;
    const x = r.left + r.width / 2; const y = r.top + r.height / 2; const hit = document.elementFromPoint(x, y);
    out.push({ host: host.getAttribute('data-id'), below: line.classList.contains('row-seam-below'),
      said: Number(m[1]), x, y, top: r.top, bottom: r.bottom,
      inView: r.top >= bar && r.bottom <= foot, tappable: !!hit && line.contains(hit) }); }
  return { bar, foot, lines: out }; }"""

# What stands just above the stretch a line on `host` opens, and its top: the host itself
# for a line below it, else the previous drawn sibling.
ABOVE_JS = """([host, below]) => { const li = document.querySelector(`#discord-log > li[data-id="${host}"]`);
  if (!li) return null; let one = li;
  if (!below) { one = li.previousElementSibling;
    while (one && one.getClientRects().length === 0) one = one.previousElementSibling; one = one || li; }
  return { id: one.getAttribute('data-id'), top: one.getBoundingClientRect().top }; }"""

TOP_JS = """(id) => { const li = document.querySelector(`#discord-log > li[data-id="${id}"]`);
  return li && li.getClientRects().length ? li.getBoundingClientRect().top : null; }"""

SHOWN_JS = """() => [...document.querySelectorAll('#discord-log > li[data-id]')]
  .filter((li) => li.getClientRects().length).map((li) => li.getAttribute('data-id'))"""

STILL_JS = """(host) => new Promise((done) => { const a = document.getElementById('scroll-area');
  const at = () => { const li = document.querySelector(`#discord-log > li[data-id="${host}"] > .row-seam`);
    return `${a.scrollTop}|${li ? Math.round(li.getBoundingClientRect().top * 10) : 'none'}`; };
  let last = at(); let run = 0; let seen = 0;
  const step = () => { const now = at(); run = now === last ? run + 1 : 0; last = now; seen += 1;
    if (run >= 5) done(true); else if (seen >= 600) done(false); else requestAnimationFrame(step); };
  requestAnimationFrame(step); })"""


def settle(page: Page) -> None:
    page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")


def touch_scroll(page: Page, dy: float) -> None:
    session = page.context.new_cdp_session(page)
    x, y, steps = 200.0, 420.0, 12
    session.send("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": x, "y": y}]})
    for step in range(1, steps + 1):
        session.send("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": x, "y": y + dy * step / steps}]})
    for _ in range(8):
        session.send("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": x, "y": y + dy}]})
    session.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})
    session.detach()


def reader_scroll(page: Page, touch: bool, dy: float) -> None:
    if touch:
        touch_scroll(page, dy)
    else:
        x, y = page.evaluate("""() => { const r = document.getElementById('scroll-area').getBoundingClientRect();
          return [r.left + r.width / 2, r.top + r.height / 2]; }""")
        page.mouse.move(x, y)
        page.mouse.wheel(0, -dy)
    settle(page)


def press_line(page: Page, label: str, touch: bool, below: bool, shots: Path | None, tag: str,
               quarter: str = "mid") -> str:
    """Bring one standing line (above or below its row) wholly into view with the reader's
    own scroll, tap it where it stands, and measure what stood just above its stretch.
    With `quarter` "bottom" the line is placed in the bottom quarter of the view first
    (liaison 1262: still no jump, the opened rows starting below it, off screen if need be)."""
    pick = None
    for _ in range(30):
        spots = page.evaluate(LINES_JS)
        lines = [one for one in spots["lines"] if one["below"] == below]
        band_top = spots["bar"] + (0.75 * (spots["foot"] - spots["bar"]) if quarter == "bottom" else 0)
        pick = next((one for one in lines if one["inView"] and one["tappable"] and one["top"] >= band_top), None)
        if pick is not None:
            break
        check(bool(lines), f"{label}: no {'below' if below else 'above'} unmatched line stands")
        target = lines[len(lines) // 2]
        aim = spots["bar"] + (0.85 if quarter == "bottom" else 0.5) * (spots["foot"] - spots["bar"])
        page.evaluate("(by) => { const a = document.getElementById('scroll-area'); a.scrollTop += by; a.dispatchEvent(new Event('scroll')); }",
                      target["y"] - aim)
        settle(page)
        reader_scroll(page, touch, 60)
    check(pick is not None and pick["inView"] and pick["tappable"],
          f"{label}: the {'below' if below else 'above'} line on {pick and pick['host']} does not stand wholly in view and tappable ({pick})")
    assert pick is not None
    host, said = str(pick["host"]), int(pick["said"])
    check(bool(page.evaluate(STILL_JS, host)), f"{label}: the list never stood still before the tap on {host}")
    spots = page.evaluate(LINES_JS)
    pick = next(one for one in spots["lines"] if one["host"] == host and one["below"] == below)
    above = page.evaluate(ABOVE_JS, [host, below])
    check(isinstance(above, dict) and above["id"], f"{label}: nothing stands above the stretch on {host}")
    shown_before = page.evaluate(SHOWN_JS)
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-gap-press-{tag}-before.png"))
    if touch:
        page.touchscreen.tap(float(pick["x"]), float(pick["y"]))
    else:
        page.mouse.click(float(pick["x"]), float(pick["y"]))
    browser_waits.wait_until(page, f"() => ({SHOWN_JS})().length === {len(shown_before) + said}",
                             f"{label}: pressing the line on {host} did not show its {said} messages")
    settle(page)
    after_top = page.evaluate(TOP_JS, above["id"])
    check(isinstance(after_top, (int, float)), f"{label}: what stood above the stretch on {host} is gone after the press")
    moved = abs(float(after_top) - float(above["top"]))
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-gap-press-{tag}-after.png"))
    check(moved <= 0.5,
          f"{label}: pressing the {'below' if below else 'above'} line on {host} (said {said}) moved what stood just "
          f"above the opened stretch ({above['id']}) by {moved:.2f} px, over the 0.5 px of rule 370")
    extra = ""
    if below:
        # Liaison 1262: the pressed line itself holds, and the first opened row stands
        # directly below it (the line is its carrier's bottom child, so the next drawn
        # sibling of the carrier is the first opened row, touching the line's foot).
        line_after = page.evaluate("""(host) => { const li = document.querySelector(`#discord-log > li[data-id="${host}"]`);
          const line = li && li.querySelector('.row-seam-below'); let next = li && li.nextElementSibling;
          while (next && next.getClientRects().length === 0) next = next.nextElementSibling;
          return { lineGone: !line, nextTop: next ? next.getBoundingClientRect().top : null,
                   hostBottom: li ? li.getBoundingClientRect().bottom : null }; }""", host)
        check(line_after["lineGone"], f"{label}: the pressed below line on {host} still stands")
        check(line_after["nextTop"] is not None and float(line_after["nextTop"]) >= float(line_after["hostBottom"]) - 1.5,
              f"{label}: the first opened row does not stand directly below the pressed line on {host} ({line_after})")
        extra = ", the first opened row directly below the pressed line"
    return (f"pressed the {'below' if below else 'above'} line on {host} ({quarter} quarter): its {said} shown, "
            f"what stood just above the stretch ({above['id']}) moved {moved:.2f} px{extra}")


def walk(page: Page, label: str, touch: bool, shots: Path | None) -> list[str]:
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass
    page.wait_for_selector("#search-toggle", state="visible", timeout=browser_waits.HANG_BACKSTOP_MS)
    browser_waits.wait_until(page, f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {TOTAL}",
                             f"{label}: the channel did not open with its {TOTAL} messages")
    page.click("#search-toggle")
    page.fill("#search-field", WORD)
    browser_waits.wait_until(page, f"() => ({SHOWN_JS})().length === {len(HITS)}",
                             f"{label}: the search did not stand with its {len(HITS)} hits shown")
    settle(page)
    notes = [press_line(page, label, touch, below=False, shots=shots, tag="above"),
             press_line(page, label, touch, below=True, shots=shots, tag="below", quarter="bottom")]
    check(float(page.evaluate("() => document.documentElement.scrollWidth - window.innerWidth")) <= 1,
          f"{label}: the page is wider than the window")
    return notes


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write before/after PNGs into (default: none)")
    parser.add_argument("--profiles", nargs="+", choices=sorted(PROFILES), default=sorted(PROFILES),
                        help="sizes to run (default: all three)")
    parser.add_argument("--scheme", choices=("dark", "light"), default="dark", help="colour scheme (default: dark)")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required: python3 -m pip install --user playwright && "
                         "python3 -m playwright install chromium") from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label in args.profiles:
            width, height, touch = PROFILES[label]
            api = GapPressApi()
            server = ThreadingHTTPServer(("127.0.0.1", 0), gap_handler_for(api))
            server.daemon_threads = True
            thread = threading.Thread(target=server.serve_forever, daemon=True)
            thread.start()
            try:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-gap-press-") as profile:
                    options: dict[str, object] = {"viewport": {"width": width, "height": height}, "color_scheme": args.scheme}
                    if touch:
                        options.update(device_scale_factor=2.625, is_mobile=True, has_touch=True)
                    context = playwright.chromium.launch_persistent_context(
                        profile, headless=True, executable_path=args.browser_executable, **options)  # type: ignore[arg-type]
                    browser_waits.hot_host_timeouts(context)
                    context.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
                    notes = walk(page, label, touch, args.screenshots)
                    check(not errors, f"{label}: the page threw: {errors}")
                    context.close()
                    report.append(f"{label} {width}x{height}: " + "; ".join(notes))
            finally:
                api.stopping.set()
                server.shutdown()
                server.server_close()
                thread.join()
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
