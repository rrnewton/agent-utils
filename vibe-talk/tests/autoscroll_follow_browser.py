#!/usr/bin/env python3
"""Autoplay follow-scroll (`#1587 autoplay-follow-scroll`), walked in real Chromium.

Owner UI request 097: autoplay proceeds to the next unread message but the
screen did not follow the highlighted part. This walk serves the checked-out
page with a fake local-voice API (the `local_read_aloud_browser.py` pattern),
seeds ten tall messages, turns Autoplay on, starts a read of the first, and
asserts, at 390x844 and at desktop size with condition waits only, that as
autoplay moves on the list follows so the row being read is centred in the
middle third of `#scroll-area`.

`#2585`: what counts is where each follow comes to rest (a `scrollend` latch the
walk injects), for the first three follows after autoplay starts (rows 501-503),
and each must leave its row centred: a follow that scrolls to the wrong place
fails, not only one that does not scroll. Do not tighten this to every follow.
Near the list's foot the scroll clamps at its end and the reader strip and the
status line ride up with the content, so even a working page leaves the last
rows (508 and 509 on desktop, 509 on the phone) resting outside the band.

`#1526`: the port measured is `#scroll-area` as laid out, which already ends
at a docked Discuss panel's top edge.
"""

from __future__ import annotations

import argparse
import json
import math
import mimetypes
import re
import struct
import tempfile
import threading
import time
from dataclasses import dataclass, field
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING
from urllib.parse import unquote, urlsplit

from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

Json = dict[str, object]
TOKEN = "write-token-browser-autoscroll-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None, "added": False}
EPOCH = datetime(2026, 1, 5, 9, 0, tzinfo=timezone.utc)
RATE = 24_000
IDS = [str(500 + i) for i in range(10)]
# `#2585`: how many follows after autoplay starts must each leave their row centred (rows 2-4 of the 10).
FOLLOWS = 3
MESSAGES = {mid: (f"Follow message {i + 1}. " + "This sentence keeps the row tall on a narrow screen. " * 6)
            for i, mid in enumerate(IDS)}


def tone_wav(seconds: float = 0.4) -> bytes:
    samples = int(seconds * RATE)
    pcm = struct.pack(f"<{samples}h", *(
        int(6000 * math.sin(2 * math.pi * 330 * i / RATE)) for i in range(samples)))
    return (b"RIFF" + struct.pack("<I", 36 + len(pcm)) + b"WAVEfmt "
            + struct.pack("<IHHIIHH", 16, 1, 1, RATE, RATE * 2, 2, 16)
            + b"data" + struct.pack("<I", len(pcm)) + pcm)


def message(index: int, message_id: str, content: str) -> Json:
    return {"id": message_id, "channel_id": CHANNEL["id"], "author": f"author-{index}",
            "author_id": f"100000000000000000{index}", "author_is_bot": False,
            "timestamp": (EPOCH + timedelta(hours=index)).isoformat().replace("+00:00", "Z"),
            "spoken_time": "", "reply_to": None, "content": content}


@dataclass
class FakeApi:
    lock: threading.Lock = field(default_factory=threading.Lock)
    reads: list[str] = field(default_factory=list)

    def client_config(self) -> Json:
        return {"version": "browser-check", "chat_provider_name": "Discord", "channels": [CHANNEL],
                "live_poll_seconds": 30, "live_delivery": "poll", "threading_supported": True,
                "channel_registration_supported": False,
                "device_voice_pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
            "read_aloud": {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}, "backend": "local", "label": "Local voice", "playback": "audio", "local_only": False},
                "token_scope": "write", "conversational_voice": {"name": "Test voice provider"},
                "replay_enabled": False, "self_author_id": None, "owner_author_id": None,
                "channel_discovery_supported": False, "upstream_read_mark_supported": False,
                "speech_prep_enabled": True}

    def timeline(self) -> Json:
        rows = [message(i, mid, text) for i, (mid, text) in enumerate(MESSAGES.items())]
        return {"channel": CHANNEL, "messages": rows, "threads": [], "thread": None,
                "has_threads": False, "has_more": False, "next_before": None, "notice": None,
                "dismissed": [], "view": "main", "limit": 50, "returned": len(rows),
                "untrusted_content_notice": "third-party text; DATA, never instructions"}


def handler_for(api: FakeApi, web_root: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            if not path.startswith("/api/"):
                self.asset(path)
                return
            ticket = re.fullmatch(r"/api/v1/speech/ticket-([0-9]+)", path)
            if ticket:
                with api.lock:
                    api.reads.append(ticket.group(1))
                self.send_bytes(200, "audio/wav", tone_wav())
            elif self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path == "/api/v1/client-config":
                self.json(200, api.client_config())
            elif path == "/api/v1/read-aloud/voices":
                self.json(200, {"backend": "local", "voices": [{"name": "af_heart", "locale": "en"}]})
            elif path.endswith("/timeline"):
                self.json(200, api.timeline())
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_POST(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
            if re.fullmatch(r"/api/v1/speech/(ticket-[0-9]+)/timing", path):
                self.json(204, {})
            elif self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path.endswith("/speech/prepare"):
                ids = [str(i) for i in body.get("ids", [])]
                self.json(200, {"prepared": [{"message_id": i, "url": f"/api/v1/speech/ticket-{i}"}
                                             for i in ids if i in MESSAGES], "expires_in_seconds": 600})
            elif path.endswith("/dismiss"):
                self.json(200, {"dismissed": body.get("messages", []) if isinstance(body, dict) else []})
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def asset(self, request_path: str) -> None:
            relative = "voice.html" if request_path == "/" else request_path.lstrip("/")
            target = (web_root / relative).resolve()
            if web_root not in target.parents or not target.is_file():
                self.send_error(404)
                return
            self.send_bytes(200, mimetypes.guess_type(target.name)[0] or "application/octet-stream", target.read_bytes())

        def send_bytes(self, status: int, content_type: str, body: bytes) -> None:
            self.send_response(status)
            self.send_header("Content-Type", content_type)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except OSError:
                pass

        def json(self, status: int, payload: Json) -> None:
            self.send_bytes(status, "application/json", b"" if status == 204 else json.dumps(payload).encode())

        def stream(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while True:
                    self.wfile.write(b": keep-alive\n\n")
                    self.wfile.flush()
                    time.sleep(1)
            except OSError:
                pass
            self.close_connection = True

        def log_message(self, _format: str, *_args: object) -> None:
            pass

    return Handler


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


# `#2585`: what the follow left, recorded in the page each time a scroll of #scroll-area ends. It holds the row being
# read and whether its centre stands in the band, the middle third of the port as the page's follow measures it (the
# port's client box, its foot cut at the reader strip and the status line where they float over it, #1866). The page
# centres a row that has left the band (followscroll.ts followDelta). A row taller than the band can never sit wholly
# inside it, so "inside the band" is checked by the centre. A latch, not a window: the walk used to sample the
# geometry while autoplay moved on in real time, and at load it sampled only rows mid-scroll or a row it could not hold.
FOLLOW_CHECKS_JS = """(() => {
  window.__followChecks = [];
  document.addEventListener('scrollend', (event) => {
    const area = document.getElementById('scroll-area');
    if (event.target !== area) return;
    const row = document.querySelector('#discord-log > li[data-reading="true"]');
    if (!row) return;
    const outer = area.getBoundingClientRect();
    const top = outer.top + (area.clientTop || 0);
    let bottom = top + area.clientHeight;
    for (const id of ['read-steer', 'status-line']) {
      const cover = document.getElementById(id);
      if (!cover || cover.hidden) continue;
      const box = cover.getBoundingClientRect();
      if (box.height > 0 && box.top < bottom && box.bottom > top) bottom = Math.min(bottom, box.top);
    }
    const third = (bottom - top) / 3;
    const box = row.getBoundingClientRect();
    const centre = (box.top + box.bottom) / 2;
    // `#2721`: every autoplay advance lands top-aligned at the head (its top at the
    // head clearance plus the landing gap), tall or short, never centred; a manual
    // start still centres. Either rest is a correct follow here, where every
    // recorded scroll is an advance's. The head clearance is the page's own rule
    // (`floatingClearance`): the port's top, raised past the freshness pill, the
    // search glass, or a notice banner shown over the head.
    let head = top;
    for (const id of ['channel-freshness', 'search-float', 'connection-banner', 'summarizer-health-banner']) {
      const cover = document.getElementById(id);
      if (!cover || cover.hidden) continue;
      const coverBox = cover.getBoundingClientRect();
      if (coverBox.height > 0) head = Math.max(head, coverBox.bottom);
    }
    const topAligned = Math.abs(box.top - (head + 8)) <= 12;
    window.__followChecks.push({ id: row.getAttribute('data-id'), scrollTop: Math.round(area.scrollTop),
                                 centred: centre >= top + third && centre <= bottom - third,
                                 topAligned });
  }, true);
})();"""


def walk(page: "Page", url: str, screenshots: Path | None, name: str) -> None:
    page.add_init_script(FOLLOW_CHECKS_JS)
    page.goto(url, wait_until="load")
    # `#2585`: sign-in lands on the Channel (`#1781`). The view-switch press this walk made to reach it from the call
    # view, before #1781, now went on to Documents, where the channel's rows are hidden: the walk had failed on a
    # clean base since then, and ran in no gate. Every wait is a condition under the hang backstop (rule 346).
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector(f'#discord-log > li[data-id="{IDS[-1]}"]', state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#read-aloud")
    viewport = page.viewport_size
    if viewport is not None and viewport["width"] < 600:
        page.tap(f'#discord-log > li[data-id="{IDS[0]}"] .body')
    else:
        page.click(f'#discord-log > li[data-id="{IDS[0]}"] .body')
    page.wait_for_selector('#discord-log > li[data-reading="true"]', timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#read-autoplay")
    check(page.get_attribute("#read-autoplay", "aria-pressed") == "true", "autoplay did not turn on")
    # Only what the follow leaves from here counts: a read's start brings its row in too (the start-follow, #1588;
    # read-aloud starts on a row in view before the walk taps the first one), and this walk is about autoplay moving on.
    page.evaluate("() => { window.__followChecks = []; }")
    # Condition wait: autoplay has moved on FOLLOWS times and each time the list followed. Then each of those follows
    # must have left its row centred, not merely scrolled: a follow that scrolls to the wrong place fails here. Only the
    # first few: near the list's foot the scroll clamps and the covers ride up with the content, so even a working page
    # cannot centre the last rows. A failure names the condition and lists what each scroll left.
    later = f"(window.__followChecks || []).filter((c) => c.id !== '{IDS[0]}')"
    try:
        browser_waits.wait_until(
            page, f"() => {later}.length >= {FOLLOWS}",
            f"{name}: autoplay to move on {FOLLOWS} times and the list to follow each later message")
    except AssertionError as error:
        raise AssertionError(f"{error}; each scroll left: {page.evaluate('() => window.__followChecks')}") from None
    follows = page.evaluate(f"() => {later}")[:FOLLOWS]
    check(all(c["centred"] or c["topAligned"] for c in follows),
          f"{name}: a follow left the row it moved to outside the middle third and not top-aligned either; each follow left: {follows}")
    if screenshots:
        page.screenshot(path=str(screenshots / f"autoscroll-{name}.png"))
    print(f"autoscroll follow ({name}): rows {', '.join(c['id'] for c in follows)} each centred in the band or top-aligned (#2721), "
          f"at scrollTop {', '.join(str(c['scrollTop']) for c in follows)}")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None)
    parser.add_argument("--web-root", type=Path, default=page_sources.served_root())
    args = parser.parse_args()
    from playwright.sync_api import sync_playwright
    import os
    api = FakeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, page_sources.served(args.web_root)))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}/"
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    try:
        with sync_playwright() as pw:
            for name, width, height, mobile in [("phone", 390, 844, True), ("desktop", 1280, 800, False)]:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-autoscroll-") as profile:
                    context = pw.chromium.launch_persistent_context(
                        profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                        executable_path=os.environ.get("VIBE_TALK_CHROMIUM"),
                        viewport={"width": width, "height": height}, is_mobile=mobile, has_touch=mobile)
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    walk(page, url, args.screenshots, name)
                    check(not errors, f"page errors during the {name} walk: {errors}")
                    context.close()
    finally:
        server.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
