#!/usr/bin/env python3
"""A reader's scroll before a read starts is not undone by its start-follow (`#2527`), in Chromium.

`#2527 read-start-follow-after-reader-scroll`. Pressing Read starts a fresh read; when its first
part is ready and the player starts, `#1588`'s start-follow brings the read's row into the band.
On a slow start the reader can scroll away in between; the follow then pulled them back. The
liaison's rule (1220): the reader's latest act wins, so a READER's scroll in that window cancels
the start-follow; the read still starts and plays; a page-made move in the window does not.

The start is made slow on purpose: the fixture (the local-voice API of
`autoscroll_follow_browser.py`) holds every speech prepare until the walk releases it, so the
window is as long as the walk needs and nothing depends on timing. Per frame from the release
until the list is quiet, the walk records `#scroll-area`'s scrollTop.

- reader: the read of the first row is asked for, the reader scrolls the list down by hand (a
  mouse wheel at a desk, a touch drag on a phone), the start is released: the list never moves
  back toward the row (pull-back <= 0.5 px on every frame) and the read plays (its audio fetched,
  the row read).
- key (desk): the same with the reader's PageDown in the list: no pull-back.
- page: the same, but the move in the window is the page's own (a script sets scrollTop, no hand):
  the start-follow still brings the row back into the band.
"""

from __future__ import annotations

import argparse
import os
import re
import tempfile
import threading
import time
from dataclasses import dataclass, field
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal
from urllib.parse import unquote, urlsplit

import autoscroll_follow_browser as follow
from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, Page

IDS = follow.IDS
SCROLL_AWAY_PX = 900


@dataclass
class HeldApi(follow.FakeApi):
    """The follow walk's local-voice API, with every speech prepare held until released."""

    prepare_open: threading.Event = field(default_factory=threading.Event)
    prepares: int = 0


def held_handler(api: HeldApi, web_root: Path) -> type:
    base = follow.handler_for(api, web_root)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802
            # A read long enough to be heard playing for many frames (3 s), so the walk sees the
            # way back to it (the jump-to-reading chip) while it plays.
            ticket = re.fullmatch(r"/api/v1/speech/ticket-([0-9]+)", unquote(urlsplit(self.path).path))
            if ticket:
                with api.lock:
                    api.reads.append(ticket.group(1))
                self.send_bytes(200, "audio/wav", follow.tone_wav(3.0))
                return
            super().do_GET()

        def do_POST(self) -> None:  # noqa: N802
            if unquote(urlsplit(self.path).path).endswith("/speech/prepare"):
                with api.lock:
                    api.prepares += 1
                api.prepare_open.wait(browser_waits.HANG_BACKSTOP_MS / 1000)
            super().do_POST()

    return Handler


# Per frame: scrollTop and where the read's row stands against the port's middle third.
SAMPLER_JS = """(id) => {
  window.__startTrace = [];
  const area = document.getElementById('scroll-area');
  // The row the reader is looking at when the start is released: the one across the port's middle.
  const port0 = area.getBoundingClientRect();
  const middle = (port0.top + port0.bottom) / 2;
  const anchor = [...document.querySelectorAll('#discord-log > li[data-id]')]
    .find((li) => { const b = li.getBoundingClientRect(); return b.top <= middle && b.bottom >= middle; }) || null;
  const chip = document.getElementById('jump-reading');
  const step = () => {
    const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
    const port = area.getBoundingClientRect();
    const box = row ? row.getBoundingClientRect() : null;
    const third = (port.bottom - port.top) / 3;
    window.__startTrace.push({ top: area.scrollTop,
      inBand: !!box && box.top >= port.top + third - 2 && box.bottom <= port.bottom - third + 2,
      seen: !!box && box.top < port.bottom && box.bottom > port.top,
      anchor: anchor ? anchor.getBoundingClientRect().top : null,
      anchorId: anchor ? anchor.getAttribute('data-id') : null,
      playing: !!(window.readAloudOwner && readAloudOwner().nowPlaying),
      chip: !!chip && !chip.hidden && chip.getBoundingClientRect().width > 0 });
    if (window.__startTrace.length < 240) requestAnimationFrame(step);
  };
  requestAnimationFrame(step);
}"""


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def until(page: "Page", script: str, why: str, arg: object = None) -> None:
    page.wait_for_function(script, arg=arg, timeout=browser_waits.HANG_BACKSTOP_MS)
    check(bool(page.evaluate(script, arg)), why)


def sign_in(page: "Page", url: str) -> None:
    page.goto(url, wait_until="load")
    page.fill("#api-token", follow.TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path (#1781)
    # `#1781`: sign-in lands on the channel already.
    page.wait_for_selector(f'#discord-log > li[data-id="{IDS[-1]}"]', timeout=int(follow.STATE_S * 1000))


def reader_scroll(context: "BrowserContext", page: "Page", touch: bool) -> None:
    """The reader's own hand moves the list down: a wheel at a desk, a touch drag on a phone."""
    box = page.locator("#scroll-area").bounding_box()
    assert box is not None
    x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] * 0.75
    if not touch:
        page.mouse.move(x, y)
        page.mouse.wheel(0, SCROLL_AWAY_PX)
        return
    cdp = context.new_cdp_session(page)
    cdp.send("Input.dispatchTouchEvent", {"type": "touchStart", "touchPoints": [{"x": x, "y": y}]})
    steps = 12
    for i in range(1, steps + 1):
        cdp.send("Input.dispatchTouchEvent", {"type": "touchMove", "touchPoints": [{"x": x, "y": y - (box["height"] * 0.6) * i / steps}]})
    cdp.send("Input.dispatchTouchEvent", {"type": "touchEnd", "touchPoints": []})


def walk(context: "BrowserContext", page: "Page", api: HeldApi, url: str, label: str, touch: bool,
         move: str, shots: Path | None) -> str:
    api.prepare_open.clear()
    sign_in(page, url)
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    before = api.prepares
    # `#2003`: pressing Read starts the first message on screen at once: a fresh read, asked for
    # now, whose prepare the fixture holds. The start window is open.
    if touch:
        page.tap("#read-aloud")
    else:
        page.click("#read-aloud")
    until(page, "() => document.documentElement.hasAttribute('data-read-active') && !!document.querySelector('#discord-log > li[data-pending=\"true\"]')",
          f"{label}: the read was not asked for")
    target = str(page.evaluate("() => document.querySelector('#discord-log > li[data-pending=\"true\"]').getAttribute('data-id')"))
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while api.prepares <= before and time.monotonic() < deadline:
        page.wait_for_timeout(25)
    check(api.prepares > before, f"{label}: no speech prepare was asked for the read")
    reads_before = len(api.reads)
    if move == "reader":
        reader_scroll(context, page, touch)
    elif move == "key":
        # The keyboard: the list focused (by script, no hand), then the reader's PageDown.
        page.evaluate("() => document.getElementById('scroll-area').focus({preventScroll: true})")
        for _ in range(3):
            page.keyboard.press("PageDown")
    else:
        page.evaluate(f"() => {{ document.getElementById('scroll-area').scrollTop += {SCROLL_AWAY_PX}; }}")
    # The scroll settles where the hand (or the page) put it.
    until(page, """() => new Promise((done) => { const a = document.getElementById('scroll-area'); let last = a.scrollTop, still = 0;
      const step = () => { if (Math.abs(a.scrollTop - last) < 0.5) still += 1; else { still = 0; last = a.scrollTop; }
        if (still >= 10) done(true); else requestAnimationFrame(step); }; requestAnimationFrame(step); })""",
          f"{label}: the list did not settle after the {move} scroll")
    away = float(page.evaluate("() => document.getElementById('scroll-area').scrollTop"))
    check(away > 200, f"{label}: the {move} scroll moved the list only to {away:.0f} px")
    page.evaluate(SAMPLER_JS, target)
    api.prepare_open.set()
    # The read starts: its audio is fetched (the player started after the start-follow ran).
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while len(api.reads) <= reads_before and time.monotonic() < deadline:
        page.wait_for_timeout(25)
    check(len(api.reads) > reads_before, f"{label}: the read never started (no audio fetched)")
    until(page, "() => (window.__startTrace || []).length >= 240", f"{label}: the frame trace did not finish")
    trace = page.evaluate("() => window.__startTrace")
    assert isinstance(trace, list)
    tops = [float(frame["top"]) for frame in trace]
    pull_back = max(0.0, max(away - top for top in tops))
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-{move}-started.png"))
    if move in ("reader", "key"):
        # Rule 370: the row the reader was looking at stays where it stood (0.5 px), whatever the
        # start redraws or archives above it.
        anchors = [float(frame["anchor"]) for frame in trace if frame["anchor"] is not None]
        drift = max(anchors) - min(anchors) if anchors else 0.0
        moves = [f"f{i}: top {float(frame['top']):.1f}, row {float(frame['anchor']):.1f}, playing {frame['playing']}"
                 for i, frame in enumerate(trace) if i > 0 and frame["anchor"] is not None and trace[i - 1]["anchor"] is not None
                 and abs(float(frame["anchor"]) - float(trace[i - 1]["anchor"])) > 0.25]
        # `#2564`: the move is printed to three decimals, so a 0.484 px compensation residual (a whole-pixel scroll
        # taking back a fractional layout change above the row) is not read as "0.5", at the limit.
        check(drift <= 0.5, f"{label}: the row the reader was looking at ({trace[0]['anchorId']}) moved {drift:.3f} px "
                            f"after the start (limit 0.5); frames where it moved: {moves[:8]}")
        # The way back: while the read plays with its row off screen, the jump-to-reading chip shows.
        playing = [frame for frame in trace if frame["playing"]]
        check(bool(playing), f"{label}: the read was never seen playing in the frame trace")
        check(any(frame["chip"] for frame in playing), f"{label}: the read played with its row off screen and the "
                                                        "jump-to-reading chip never showed (no way back to it)")
        check(pull_back <= 0.5, f"{label}: the reader scrolled to {away:.0f} px before the read began, and its start "
                                f"pulled the list back {pull_back:.0f} px toward the row (limit 0.5): the start-follow undid the reader's act")
        with api.lock:
            played = target in api.reads
        check(played, f"{label}: the read of {target} did not play after the start (audio fetched: {api.reads})")
        return (f"{label}-{move}: scrolled to {away:.0f} px in the window; pull-back {pull_back:.1f} px over {len(tops)} frames; "
                f"the reader's row moved {drift:.3f} px; the read played ({len(playing)} frames), the Reading chip shown")
    # The start-follow ran: the list came back toward the row (into the band, or as far as the
    # list's head allows for the first message) and the row stands in the port.
    check(pull_back > 50 and (any(frame["inBand"] for frame in trace) or bool(trace[-1]["seen"])),
          f"{label}: a page-made move in the window cancelled the start-follow: the list came back {pull_back:.0f} px "
          f"and the row is {'in' if trace[-1]['seen'] else 'out of'} the port")
    return f"{label}-{move}: page moved to {away:.0f} px in the window; the start-follow brought the row back ({pull_back:.0f} px)"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None)
    parser.add_argument("--web-root", type=Path, default=page_sources.served_root())
    parser.add_argument("--all-schemes", action="store_true", help="walk light and dark (default: light)")
    parser.add_argument("--only", action="append", default=[], metavar="LABEL-MOVE",
                        help="walk only this case (desk-light-reader, phone-dark-page, ...); repeatable")
    args = parser.parse_args()
    from playwright.sync_api import sync_playwright
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    schemes: tuple[Literal["light", "dark"], ...] = ("light", "dark") if args.all_schemes else ("light",)
    report: list[str] = []
    with sync_playwright() as pw:
        for size, width, height, touch in (("desk", 1280, 800, False), ("phone", 390, 844, True)):
            for scheme in schemes:
                for move in ("reader", "page") + (("key",) if not touch else ()):
                    label = f"{size}-{scheme}"
                    if args.only and f"{label}-{move}" not in args.only:
                        continue
                    api = HeldApi()
                    server = ThreadingHTTPServer(("127.0.0.1", 0), held_handler(api, page_sources.served(args.web_root)))
                    server.daemon_threads = True
                    threading.Thread(target=server.serve_forever, daemon=True).start()
                    try:
                        with tempfile.TemporaryDirectory(prefix="vibe-talk-read-start-") as profile:
                            context = pw.chromium.launch_persistent_context(
                                profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                                executable_path=os.environ.get("VIBE_TALK_CHROMIUM"),
                                viewport={"width": width, "height": height}, is_mobile=touch, has_touch=touch,
                                color_scheme=scheme)
                            browser_waits.hot_host_timeouts(context)
                            page = context.pages[0]
                            errors: list[str] = []
                            page.on("pageerror", lambda e: errors.append(str(e)))
                            line = walk(context, page, api, f"http://127.0.0.1:{server.server_port}/", label, touch, move, args.screenshots)
                            check(not errors, f"{label}-{move}: page errors: {errors}")
                            print(line, flush=True)
                            report.append(line)
                            context.close()
                    finally:
                        api.prepare_open.set()
                        server.shutdown()
    print(f"read start follow: {len(report)} walk(s) passed")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
