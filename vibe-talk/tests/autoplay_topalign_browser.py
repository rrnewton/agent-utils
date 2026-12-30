#!/usr/bin/env python3
"""An autoplay advance lands top-aligned, never centred (`#2721`).

Owner thread 448 via the liaison 1483: on Android, with the banner shown,
autoplay jumps to the next unread message CENTRED, so on a message taller
than the viewport the highlighted sentence is off screen. The advance must
place the message TOP at the top of the visible area (below the header and
any banner), through the shared target landing (`#2617`); during reading
the view keeps following the highlighted sentence (`#1588`), and a manual
scroll is not fought (`#2589`, guarded by its own walk).

This walk serves the checked-out page with a fake local-voice API (the
`autoscroll_follow_browser.py` pattern), with the summaries banner shown
(`summarizer_warning` in client-config, the owner's case). It seeds short
messages around a LONG one (taller than the phone viewport), turns
Autoplay on, reads the first, and asserts after each advance, with
condition waits only: a SHORT advance also lands top-aligned (every
advance, never centred), the long row's top stands at the head of the
visible area with its first highlighted sentence in view, and a MANUAL
start of a short message afterwards is unchanged (not top-aligned).

Negative control: on main the advance centres the tall row, so its first
sentence stands above the visible area and this walk fails there.

Pass --web-root DIR for another page copy. Local fixtures only.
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
TOKEN = "write-token-browser-autoplay-topalign-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None, "added": False}
EPOCH = datetime(2026, 1, 5, 9, 0, tzinfo=timezone.utc)
RATE = 24_000
IDS = ["600", "601", "602", "603", "604"]
# Sixty sentences, not forty (`#3224`): a person reads full width on a phone now and the desk
# row got wider too, so forty came to 678px against a 679px port — the fixture has to clear
# the viewport by a margin no row-width change can eat, not by a pixel either way.
LONG = "Opening sentence of the long message. " + "A further sentence of the long message, long enough to matter. " * 60
# The fifth message is tail content, so the list can scroll the short second
# message to the head on a tall port: with the compact one-line banner the
# scroller grew, and a four-message list clamps a few pixels short of the
# head on desktop (a row nearer the end than a screenful stops where the
# list does, as the landing itself specifies — the promise this walk pins
# is the top-aligned rest where the list can scroll there, as a real
# channel's list can).
MESSAGES = {IDS[0]: "A short first message.",
            IDS[1]: "A short second message. It has a few sentences. None of them is long. Together they still fit the screen. The row stays short. That is the point.",
            IDS[2]: LONG, IDS[3]: "A short fourth message.", IDS[4]: "A short fifth message."}
WARNING = "thread names delayed: N threads unnamed, naming paused on M channels"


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
                "speech_prep_enabled": True, "summarizer_warning": WARNING}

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
                # The short second message sounds longer, so the walk can measure
                # where its advance came to rest before autoplay moves on again.
                self.send_bytes(200, "audio/wav", tone_wav(2.5 if ticket.group(1) == IDS[1] else 0.4))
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


# Where the advance left the long row: its drawn top against the head of the
# visible area (the floating clearance over the list head, banners included,
# plus the landing gap), the port's foot cut at the covers, and the rect of
# the row's first sentence. Measured in the page, once the reading row is the
# long message and any scroll has ended.
REST_JS = """(() => {
  const area = document.getElementById('scroll-area');
  const row = document.querySelector('#discord-log > li[data-reading="true"]');
  if (!area || !row) return null;
  let head = area.getBoundingClientRect().top;
  for (const id of ['channel-freshness', 'search-float', 'connection-banner', 'summarizer-health-banner']) {
    const node = document.getElementById(id);
    if (!node || node.hidden) continue;
    const box = node.getBoundingClientRect();
    if (box.height > 0) head = Math.max(head, box.bottom);
  }
  const top = area.getBoundingClientRect().top + (area.clientTop || 0);
  let bottom = top + area.clientHeight;
  for (const id of ['read-steer', 'status-line']) {
    const cover = document.getElementById(id);
    if (!cover || cover.hidden) continue;
    const box = cover.getBoundingClientRect();
    if (box.height > 0 && box.top < bottom && box.bottom > top) bottom = Math.min(bottom, box.top);
  }
  let drawnTop = row.getBoundingClientRect().top;
  for (const child of row.children) {
    const classes = String(child.className).split(/\\s+/);
    if ((classes.includes('row-seam') && !classes.includes('row-seam-below')) ||
        (classes.includes('bookmark-line') && row.getAttribute('data-bookmark') === 'above')) {
      const box = child.getBoundingClientRect();
      if (box.height > 0) drawnTop = Math.min(drawnTop, box.top);
    }
  }
  const body = row.querySelector('.body') || row;
  const walker = document.createTreeWalker(body, NodeFilter.SHOW_TEXT);
  let sentence = null;
  let node = walker.nextNode();
  while (node) {
    const text = node.textContent || '';
    const end = text.indexOf('. ');
    if (end > 0 || text.trim().length > 8) {
      const range = document.createRange();
      range.setStart(node, 0);
      range.setEnd(node, end > 0 ? end + 1 : Math.min(text.length, 24));
      const rect = range.getBoundingClientRect();
      sentence = { top: rect.top, bottom: rect.bottom };
      break;
    }
    node = walker.nextNode();
  }
  const banner = document.getElementById('summarizer-health-banner');
  const rowBox = row.getBoundingClientRect();
  return { id: row.getAttribute('data-id'), head, drawnTop, top, bottom, sentence,
           centre: (rowBox.top + rowBox.bottom) / 2, rawBottom: top + area.clientHeight,
           rowHeight: rowBox.height, portHeight: area.clientHeight,
           bannerShown: !!banner && !banner.hidden };
})();"""


def walk(page: "Page", url: str, screenshots: Path | None, name: str) -> None:
    page.goto(url, wait_until="load")
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector(f'#discord-log > li[data-id="{IDS[-1]}"]', state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    check(page.evaluate("() => !document.getElementById('summarizer-health-banner').hidden"),
          f"{name}: the summaries banner was not shown")
    # `#2003`: the Read press starts the first meaningful visible message. The
    # list opens on the newest, so scroll to its top first: the first message
    # is then the one started, on phone and desktop alike. A tap on a row
    # already being read would abort it, so the tap is only the fallback
    # where no read started, and the restart where it already ended.
    page.evaluate("() => { const a = document.getElementById('scroll-area'); a.scrollTop = 0; }")
    page.click("#read-aloud")
    viewport = page.viewport_size
    def tap_first() -> None:
        if viewport is not None and viewport["width"] < 600:
            page.tap(f'#discord-log > li[data-id="{IDS[0]}"] .body')
        else:
            page.click(f'#discord-log > li[data-id="{IDS[0]}"] .body')
    try:
        page.wait_for_selector(f'#discord-log > li[data-reading="true"][data-id="{IDS[0]}"]', timeout=3000)
    except Exception:
        tap_first()
        page.wait_for_selector(f'#discord-log > li[data-reading="true"][data-id="{IDS[0]}"]',
                               timeout=browser_waits.HANG_BACKSTOP_MS)
    page.click("#read-autoplay")
    check(page.get_attribute("#read-autoplay", "aria-pressed") == "true", "autoplay did not turn on")
    # The first read may already have ended before autoplay was turned on:
    # start it again, so its natural end is the one autoplay advances from.
    if not page.query_selector(f'#discord-log > li[data-reading="true"][data-id="{IDS[0]}"]'):
        tap_first()
        page.wait_for_selector(f'#discord-log > li[data-reading="true"][data-id="{IDS[0]}"]',
                               timeout=browser_waits.HANG_BACKSTOP_MS)
    # A SHORT message advanced by autoplay also lands top-aligned, never centred
    # (the liaison's spec: EVERY advance). Its tone sounds long enough to measure.
    browser_waits.wait_until(
        page, f"() => {{ const s = {REST_JS}; return s && s.id === '{IDS[1]}' && Math.abs(s.drawnTop - (s.head + 8)) <= 2; }}",
        f"{name}: the short advance to come to rest top-aligned")
    short = page.evaluate(f"() => {REST_JS}")
    check(short["rowHeight"] <= short["portHeight"],
          f"{name}: the second message is not short, so the short-advance case proves nothing: {short}")
    print(f"autoplay top-align ({name}): short row top at {short['drawnTop']:.0f} (head {short['head']:.0f})")
    browser_waits.wait_until(
        page, f"() => {{ const r = document.querySelector('#discord-log > li[data-reading=\"true\"]'); return r && r.getAttribute('data-id') === '{IDS[2]}'; }}",
        f"{name}: autoplay to advance to the long message")
    browser_waits.wait_until(
        page, f"() => {{ const s = {REST_JS}; return s && s.sentence && Math.abs(s.drawnTop - s.head) <= 900; }}",
        f"{name}: the advanced row to come to rest")
    rest = page.evaluate(f"() => {REST_JS}")
    check(rest is not None and rest["id"] == IDS[2], f"{name}: the reading row is not the long message: {rest}")
    check(rest["bannerShown"], f"{name}: the summaries banner left the screen: {rest}")
    check(rest["rowHeight"] > rest["portHeight"],
          f"{name}: the long message is not taller than the viewport, so the walk proves nothing: {rest}")
    check(rest["sentence"] is not None, f"{name}: no first sentence could be measured: {rest}")
    sentence = rest["sentence"]
    check(sentence["top"] >= rest["top"] - 1 and sentence["bottom"] <= rest["bottom"] + 1,
          f"{name}: the first highlighted sentence is outside the visible area "
          f"(sentence {sentence['top']:.0f}..{sentence['bottom']:.0f}, visible {rest['top']:.0f}..{rest['bottom']:.0f}, "
          f"row top {rest['drawnTop']:.0f}, head {rest['head']:.0f}); on main the centred advance leaves it above the port")
    check(abs(rest["drawnTop"] - (rest["head"] + 8)) <= 2,
          f"{name}: the advance did not place the message top at the top of the visible area "
          f"(row top {rest['drawnTop']:.0f}, head {rest['head']:.0f}, gap 8)")
    # A MANUAL start of a short message is unchanged (`#837`/`#1588`): autoplay
    # off, the read stopped, the last short row tapped from the list's foot —
    # it must NOT come to rest top-aligned; it stays where the manual follow
    # leaves it, in view near the foot.
    # `#3220`: the toggle cycles forward, reverse, off, so turning it off from forward is two presses.
    page.click("#read-autoplay")
    check(page.get_attribute("#read-autoplay", "data-autoplay") == "reverse", "autoplay did not cycle to reverse")
    page.click("#read-autoplay")
    check(page.get_attribute("#read-autoplay", "aria-pressed") == "false", "autoplay did not turn off")
    if viewport is not None and viewport["width"] < 600:
        page.tap(f'#discord-log > li[data-id="{IDS[2]}"] .body')
    else:
        page.click(f'#discord-log > li[data-id="{IDS[2]}"] .body')
    browser_waits.wait_until(
        page, "() => !document.querySelector('#discord-log > li[data-reading=\"true\"]')",
        f"{name}: the long read to stop")
    page.evaluate("() => { const a = document.getElementById('scroll-area'); a.scrollTop = a.scrollHeight; }")
    if viewport is not None and viewport["width"] < 600:
        page.tap(f'#discord-log > li[data-id="{IDS[4]}"] .body')
    else:
        page.click(f'#discord-log > li[data-id="{IDS[4]}"] .body')
    browser_waits.wait_until(
        page, f"() => {{ const s = {REST_JS}; return s && s.id === '{IDS[4]}'; }}",
        f"{name}: the manual read of the short fifth message to start")
    manual = page.evaluate(f"() => {REST_JS}")
    check(abs(manual["drawnTop"] - (manual["head"] + 8)) > 40,
          f"{name}: a manual start of a short message landed top-aligned as an advance would: {manual}")
    # Manual behaviour unchanged (`#1587`): the row rests centred in the port's
    # middle third, as the start-follow measures it, not at the head.
    third = (manual["rawBottom"] - manual["top"]) / 3
    check(manual["top"] + third - 1 <= manual["centre"] <= manual["rawBottom"] - third + 1,
          f"{name}: a manual start did not rest centred in the middle third as before: {manual}")
    print(f"autoplay top-align ({name}): manual short row top at {manual['drawnTop']:.0f} (head {manual['head']:.0f}), not top-aligned")
    if screenshots:
        page.screenshot(path=str(screenshots / f"autoplay-topalign-{name}.png"))
    print(f"autoplay top-align ({name}): long row top at {rest['drawnTop']:.0f} (head {rest['head']:.0f}), "
          f"first sentence {sentence['top']:.0f}..{sentence['bottom']:.0f} inside {rest['top']:.0f}..{rest['bottom']:.0f}")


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
                with tempfile.TemporaryDirectory(prefix="vibe-talk-autoplay-topalign-") as profile:
                    context = pw.chromium.launch_persistent_context(
                        profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                        executable_path=os.environ.get("VIBE_TALK_CHROMIUM"),
                        viewport={"width": width, "height": height}, is_mobile=mobile, has_touch=mobile)
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda e: errors.append(str(e)))
                    try:
                        walk(page, url, args.screenshots, name)
                        check(not errors, f"page errors during the {name} walk: {errors}")
                    finally:
                        context.close()
    finally:
        server.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
