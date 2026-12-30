#!/usr/bin/env python3
"""Reverse autoplay and the turn banner (`#3220 vibe-talk-reverse-autoplay`).

The owner's sweep, in real Chromium: start near the foot of a channel with
autoplay running forwards, hear the recent messages out, and the page puts a
banner at the bottom of the screen instead of just stopping. One click on it
switches to reverse and keeps playing from the nearest unread message above,
which the reader reaches at its top, because only the sweep reverses.

This walk serves the checked-out page with a fake local-voice API (the
`autoplay_topalign_browser.py` pattern) and runs that sweep on a phone and a
desk, in light and dark, so `--screenshots` captures the banner and the
reverse read in each. It checks the strip's three states and that their words
fit the box a phone gives them, the banner's count and its place over the
chips, and that the turn really reads backwards and marks what it hears read.
The oldest end, the dismiss, the keys and Back are the page suite's, where no
audio clock decides anything.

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
from typing import TYPE_CHECKING, Literal
from urllib.parse import unquote, urlsplit

from browser_audio import CHROMIUM_AUDIO_ARGS
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

Json = dict[str, object]
TOKEN = "write-token-browser-reverse-autoplay-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None, "added": False}
EPOCH = datetime(2026, 1, 5, 9, 0, tzinfo=timezone.utc)
RATE = 24_000

IDS = [str(600 + at) for at in range(9)]
# Long enough that the list scrolls on a desk too, so a reverse advance has
# somewhere to land and the walk isn't measuring a list that fits the screen.
MESSAGES = {mid: (f"Message {at + 1} opens here. The run finished and the budget landed, "
                  "so the rewrite is a draft rather than a plan. Nothing else moved while it ran, "
                  "and the numbers agree with the ones from last week. "
                  f"That is the whole of message {at + 1}.")
            for at, mid in enumerate(IDS)}
START, NEWEST, TURN = IDS[7], IDS[8], IDS[6]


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
                # The reads the walk steers sound long enough to steer on a loaded
                # host; the newest ends sooner, so the banner isn't a long wait.
                seconds = 8.0 if ticket.group(1) in (START, TURN) else 3.0
                self.send_bytes(200, "audio/wav", tone_wav(seconds))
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


# What the walk reads off the screen: the toggle's state and whether its words
# fit, the banner and where it stands against the foot, and the reading row
# against the visible list.
STATE_JS = """(() => {
  const box = (id) => { const n = document.getElementById(id);
    if (!n) return null; const r = n.getBoundingClientRect();
    return { hidden: n.hidden, top: r.top, bottom: r.bottom, left: r.left, right: r.right,
             width: r.width, height: r.height, text: n.textContent.trim() }; };
  const toggle = document.getElementById('read-autoplay');
  const area = document.getElementById('scroll-area');
  const row = document.querySelector('#discord-log > li[data-reading="true"]');
  const rowBox = row ? row.getBoundingClientRect() : null;
  const areaBox = area ? area.getBoundingClientRect() : null;
  let head = areaBox ? areaBox.top : 0;
  for (const id of ['channel-freshness', 'search-float', 'connection-banner', 'summarizer-health-banner']) {
    const n = document.getElementById(id);
    if (!n || n.hidden) continue;
    const r = n.getBoundingClientRect();
    if (r.height > 0) head = Math.max(head, r.bottom);
  }
  return {
    mode: toggle && toggle.getAttribute('data-autoplay'),
    pressed: toggle && toggle.getAttribute('aria-pressed'),
    toggleText: toggle && toggle.textContent.trim(),
    toggleFits: !!toggle && toggle.scrollWidth <= toggle.clientWidth + 1,
    banner: box('autoplay-turn'), title: box('autoplay-turn-title'), words: box('autoplay-turn-words'),
    go: box('autoplay-turn-go'), dismiss: box('autoplay-turn-dismiss'),
    chips: box('scroll-tools'), status: box('status-line'), strip: box('read-steer'),
    reading: row && row.getAttribute('data-id'),
    rowTop: rowBox && rowBox.top, rowBottom: rowBox && rowBox.bottom,
    head, portTop: areaBox && areaBox.top, portBottom: areaBox && areaBox.bottom,
    screen: { width: document.documentElement.clientWidth, height: document.documentElement.clientHeight },
    archived: [...document.querySelectorAll('#discord-log > li')]
      .filter((n) => n.getAttribute('data-archived') === 'true').map((n) => n.getAttribute('data-id')),
  };
})();"""


def walk(page: "Page", url: str, screenshots: Path | None, name: str) -> None:
    page.goto(url, wait_until="load")
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector(f'#discord-log > li[data-id="{NEWEST}"]', state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    # Read starts the first meaningful visible row (`#2003`); the tap right
    # after it is the read the walk steers, near the foot as the owner starts.
    page.evaluate("() => { const a = document.getElementById('scroll-area'); a.scrollTop = a.scrollHeight; }")
    page.click("#read-aloud")
    viewport = page.viewport_size
    mobile = viewport is not None and viewport["width"] < 600
    if mobile:
        page.tap(f'#discord-log > li[data-id="{START}"] .body')
    else:
        page.click(f'#discord-log > li[data-id="{START}"] .body')
    page.wait_for_selector(f'#discord-log > li[data-reading="true"][data-id="{START}"]',
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    # One button, three states, and the words fit the box in every one of them.
    for want, text in [("forward", "Auto ↓"), ("reverse", "Auto ↑"), ("off", "Auto"), ("forward", "Auto ↓")]:
        page.click("#read-autoplay")
        state = page.evaluate(f"() => {STATE_JS}")
        check(state["mode"] == want and state["toggleText"] == text,
              f"{name}: the toggle stands at {state['mode']} saying {state['toggleText']!r}, wanted {want} saying {text!r}")
        check(state["pressed"] == ("false" if want == "off" else "true"),
              f"{name}: {want} does not carry the shared active state: {state}")
        check(state["toggleFits"], f"{name}: {text!r} does not fit the strip's box, so the arrow is cut off")
    # Forward through the recent pair, then the banner instead of silence.
    browser_waits.wait_until(page, f"() => {{ const s = {STATE_JS}; return s.reading === '{NEWEST}'; }}",
                             f"{name}: forward to go on to the newest message")
    browser_waits.wait_until(page, f"() => {{ const s = {STATE_JS}; return s.banner && !s.banner.hidden; }}",
                             f"{name}: the banner to stand at the end of the forward sweep")
    banner = page.evaluate(f"() => {STATE_JS}")
    check(banner["title"]["text"] == "↑ Play backwards", f"{name}: the banner says {banner['title']['text']!r}")
    check(banner["words"]["text"] == "Nothing unread below · 7 unread above",
          f"{name}: the banner counts {banner['words']['text']!r}")
    check(banner["go"]["height"] >= 48 and banner["dismiss"]["width"] >= 48,
          f"{name}: the banner's targets are under a thumb's 48px: {banner['go']} {banner['dismiss']}")
    check(banner["banner"]["left"] >= 0 and banner["banner"]["right"] <= banner["screen"]["width"] + 1,
          f"{name}: the banner runs off the screen: {banner['banner']} on {banner['screen']}")
    check(banner["banner"]["bottom"] <= banner["screen"]["height"] + 1,
          f"{name}: the banner stands below the foot: {banner['banner']}")
    if banner["chips"] and banner["chips"]["height"] > 0:
        check(banner["banner"]["bottom"] <= banner["chips"]["bottom"] + 1,
              f"{name}: the banner is not at the foot over the chips: {banner['banner']} {banner['chips']}")
    if screenshots:
        page.screenshot(path=str(screenshots / f"reverse-autoplay-{name}-banner.png"))
    # One click, and the older unread is already playing from its top.
    page.click("#autoplay-turn-go")
    browser_waits.wait_until(page, f"() => {{ const s = {STATE_JS}; return s.reading === '{TURN}'; }}",
                             f"{name}: the turn to keep playing from the nearest unread above")
    turned = page.evaluate(f"() => {STATE_JS}")
    check(turned["mode"] == "reverse" and turned["toggleText"] == "Auto ↑" and turned["banner"]["hidden"],
          f"{name}: the turn did not switch the mode and take the banner down: {turned}")
    check(START in turned["archived"] and NEWEST in turned["archived"],
          f"{name}: the messages heard out are not marked read: {turned['archived']}")
    # A reverse advance lands as a forward one does (`#2721`): the message's top
    # at the head of the visible area, its first sentence in view. Near the
    # foot the list may clamp a little short of the head, so the walk pins the
    # row standing in the port's upper half rather than a pixel it can't reach.
    browser_waits.wait_until(
        page,
        f"() => {{ const s = {STATE_JS}; return s.reading === '{TURN}' && s.rowTop >= s.portTop - 1"
        " && s.rowTop <= s.head + (s.portBottom - s.head) / 2; }",
        f"{name}: the reverse advance to land with the message's top in view")
    landed = page.evaluate(f"() => {STATE_JS}")
    if screenshots:
        page.screenshot(path=str(screenshots / f"reverse-autoplay-{name}-reverse.png"))
    print(f"reverse autoplay ({name}): banner {banner['banner']['width']:.0f}x{banner['banner']['height']:.0f} "
          f"at {banner['banner']['top']:.0f}..{banner['banner']['bottom']:.0f} of {banner['screen']['height']:.0f}, "
          f"turned to {landed['reading']} with its top at {landed['rowTop']:.0f} (head {landed['head']:.0f})")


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
            schemes: tuple[Literal["light"], Literal["dark"]] = ("light", "dark")
            cases = [(f"{device}-{scheme}", width, height, mobile, scheme)
                     for device, width, height, mobile in [("phone", 412, 915, True), ("desktop", 1280, 800, False)]
                     for scheme in schemes]
            for name, width, height, mobile, scheme in cases:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-reverse-autoplay-") as profile:
                    context = pw.chromium.launch_persistent_context(
                        profile, args=CHROMIUM_AUDIO_ARGS, headless=True,
                        executable_path=os.environ.get("VIBE_TALK_CHROMIUM"),
                        viewport={"width": width, "height": height}, is_mobile=mobile, has_touch=mobile,
                        color_scheme=scheme)
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    page.add_init_script(
                        f"try {{ localStorage.setItem('vibe-talk.voice.appearance', '{scheme}'); }} catch (e) {{}}")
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
