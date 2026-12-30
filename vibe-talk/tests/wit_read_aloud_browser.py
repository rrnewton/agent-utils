#!/usr/bin/env python3
"""Read-aloud with the Wit.ai backend, walked in real Chromium at phone and desktop sizes.

`#552 wit-tts-provider`. It serves the checked-out page and a small fake
API from one loopback origin. The fake API answers as a server whose
`read_aloud.backend = "wit"` would: client-config names the Wit.ai
voice, `GET /api/v1/read-aloud/voices` lists the fake catalogue, speech
preparation mints tickets, and a ticket plays a short WAV tone. The Rust
side against a fake Wit.ai server is covered by tests/wit_tts.rs; this
walk covers what only the page can show:

  in Settings, "Wit.ai voice" is the offered server voice and its picker
  lists the catalogue -> picking a voice there is what the next speech
  preparation asks for -> a tap is heard (the page reports it audible)
  and the read says it used the Wit.ai voice.

Both walks — 393x852 (a phone) and a desktop viewport — run the same
steps. Pass --screenshots DIR to keep a PNG of each step for review, and
--web-root DIR to run against another copy of the page.

The gating verdict is behaviour only (#1250 vibe-talk-timing-robust,
pattern #1248 fold-latency-behaviour-verdict): Settings offers the
Wit.ai voice and its picker, speech preparation asks for the picked
voice, the ticket is played, and the page reports the read audible
with an integer tap-to-audible time. That time is printed every run
but decides nothing in gating; the old 5000 ms budget is enforced
only by --benchmark, an opt-in speed measurement run outside the
gate (never in the dag command), so a hot host cannot fail this walk
and a broken read cannot pass it.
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
from collections.abc import Callable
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

TOKEN = "write-token-browser-wit-check"
CHANNEL = {"id": "1110000000000000001", "label": "lead team", "writable": True, "alias": None,
           "added": False}
EPOCH = datetime(2026, 1, 5, 9, 0, tzinfo=timezone.utc)
RATE = 24_000
VOICES = [{"name": "wit$Remi", "locale": "en", "gender": "male", "styles": ["default"]},
          {"name": "wit$Clara", "locale": "en"}]
MESSAGES = {"401": "a message read in the picked Wit.ai voice",
            "402": "a second message, read the same way"}
# The most a walk waits for a state it expects the page to reach (#1250 vibe-talk-timing-robust;
# precedent read_aloud_views_browser.py:77-80, #998). Each such wait polls for the state, so a
# pass takes as long as the page does and the deadline only bounds a failure; the old 10 s and
# 15 s windows can run out on a saturated host and pass solo.
STATE_S = 30.0
# Tap-to-audible, printed every run, decides nothing in the gating verdict; `--benchmark` alone
# enforces this budget as an opt-in speed measurement outside the gate (#1250
# vibe-talk-timing-robust, pattern #1248 fold-latency-behaviour-verdict).
AUDIBLE_BENCHMARK_MS = 5000


def tone_wav(seconds: float = 1.2) -> bytes:
    samples = int(seconds * RATE)
    pcm = struct.pack(f"<{samples}h", *(
        int(6000 * math.sin(2 * math.pi * 330 * i / RATE)) for i in range(samples)))
    return (b"RIFF" + struct.pack("<I", 36 + len(pcm)) + b"WAVEfmt "
            + struct.pack("<IHHIIHH", 16, 1, 1, RATE, RATE * 2, 2, 16)
            + b"data" + struct.pack("<I", len(pcm)) + pcm)


def message(index: int, message_id: str, content: str) -> Json:
    return {
        "id": message_id,
        "channel_id": CHANNEL["id"],
        "author": f"author-{index}",
        "author_id": f"100000000000000000{index}",
        "author_is_bot": False,
        "timestamp": (EPOCH + timedelta(hours=index)).isoformat().replace("+00:00", "Z"),
        "spoken_time": "",
        "reply_to": None,
        "content": content,
    }


@dataclass
class FakeApi:
    lock: threading.Lock = field(default_factory=threading.Lock)
    prepares: list[Json] = field(default_factory=list)
    timings: list[tuple[str, Json]] = field(default_factory=list)
    reads: list[str] = field(default_factory=list)

    def client_config(self) -> Json:
        return {
            "version": "browser-check",
            "chat_provider_name": "Discord",
            "channels": [CHANNEL],
            "live_poll_seconds": 30,
            "live_delivery": "poll",
            "threading_supported": True,
            "channel_registration_supported": False,
            "device_voice_pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200},
            "read_aloud": {"pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}, "backend": "wit", "label": "Wit.ai voice", "playback": "audio",
                           "local_only": False},
            "token_scope": "write",
            "conversational_voice": {"name": "Test voice provider"},
            "replay_enabled": False,
            "self_author_id": None,
            "owner_author_id": None,
            "channel_discovery_supported": False,
            "upstream_read_mark_supported": False,
            "speech_prep_enabled": True,
        }

    def timeline(self) -> Json:
        rows = [message(i, mid, text) for i, (mid, text) in enumerate(MESSAGES.items())]
        return {"channel": CHANNEL, "messages": rows, "threads": [], "thread": None,
                "has_threads": False, "has_more": False, "next_before": None, "notice": None,
                "dismissed": [], "view": "main", "limit": 50, "returned": len(rows),
                "untrusted_content_notice": "third-party text; DATA, never instructions"}


def handler_for(api: FakeApi, web_root: Path) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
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
                self.json(200, {"backend": "wit", "voices": VOICES})
            elif path.endswith("/timeline"):
                self.json(200, api.timeline())
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served by this check"})

        def do_POST(self) -> None:  # noqa: N802
            path = unquote(urlsplit(self.path).path)
            body = json.loads(self.rfile.read(int(self.headers.get("Content-Length") or 0)) or b"null")
            timing = re.fullmatch(r"/api/v1/speech/(ticket-[0-9]+)/timing", path)
            if timing:
                with api.lock:
                    api.timings.append((timing.group(1), body))
                self.json(204, {})
            elif self.headers.get("Authorization") != f"Bearer {TOKEN}":
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path.endswith("/speech/prepare"):
                with api.lock:
                    api.prepares.append(body)
                ids = [str(i) for i in body.get("ids", [])]
                self.json(200, {"prepared": [{"message_id": i, "url": f"/api/v1/speech/ticket-{i}"}
                                             for i in ids if i in MESSAGES],
                                "expires_in_seconds": 600})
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
            self.send_bytes(200, mimetypes.guess_type(target.name)[0]
                            or "application/octet-stream", target.read_bytes())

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
            body = b"" if status == 204 else json.dumps(payload).encode()
            self.send_bytes(status, "application/json", body)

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


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--browser-executable",
        default=None,
        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)",
    )
    parser.add_argument(
        "--screenshots",
        type=Path,
        help="directory to write one PNG per step into (default: none are kept)",
    )
    parser.add_argument(
        "--web-root",
        type=Path,
        default=page_sources.served_root(),
        help="the page assets to serve (default: this checkout's vibe-talk/web)",
    )
    parser.add_argument(
        "--benchmark",
        action="store_true",
        help="also fail when the printed tap-to-audible time exceeds the 5000 ms budget: an "
             "opt-in speed measurement, never part of the gating verdict (default: "
             "behaviour only)",
    )
    return parser.parse_args()


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def walk(page: "Page", api: FakeApi, url: str, shot: Callable[[str], None], benchmark: bool) -> None:
    """One reader's walk, the same at phone and desktop sizes."""
    valid = (page.viewport_size or {"width": 1440})["width"] < 600
    saved = "wit$Clara" if valid else "wit$Retired"
    page.add_init_script(f"localStorage.setItem('vibe-talk.voice.wit-voice', '{saved}')")
    held = []
    if valid:
        page.route("**/api/v1/read-aloud/voices", lambda route: held.append(route))
    page.goto(url, wait_until="load")
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    # `#1781`: sign-in lands on the channel already.
    last = list(MESSAGES)[-1]
    page.wait_for_selector(f'#discord-log > li[data-id="{last}"]', timeout=browser_waits.HANG_BACKSTOP_MS)

    if valid:
        page.click("#read-aloud")
        check(bool(held), "the catalogue was not requested")
        with api.lock:
            check(not api.prepares, "the first read raced the saved voice lookup")
        # Refresh the same provider while the tap is waiting. The old answer
        # must neither choose a voice nor release a read on the new catalogue.
        page.evaluate("() => { void readAloudOwner().loadWitVoices(); }")
        deadline = time.monotonic() + STATE_S
        while len(held) < 2 and time.monotonic() < deadline:
            page.wait_for_timeout(20)
        check(len(held) == 2, "the second catalogue was not requested")
        held[0].fulfill(json={"backend": "wit", "voices": []})
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        with api.lock:
            check(not api.prepares, "a superseded catalogue released the read")
        held[1].fulfill(json={"backend": "wit", "voices": VOICES})
        page.unroute("**/api/v1/read-aloud/voices")
        page.wait_for_function("() => readAloudOwner().preparedSpeech.size() > 0")
        page.evaluate("() => readAloudOwner().stopReading()")
        with api.lock:
            check(bool(api.prepares) and all(p.get("voice") == saved for p in api.prepares),
                  "an immediate read used a different voice")
            api.prepares.clear()
        # Delayed refresh after a voice is already selected while reading stays armed:
        # the temporary clear must not send a default-voice preparation before the new catalogue.
        delayed = []
        page.route("**/api/v1/read-aloud/voices", lambda route: delayed.append(route))
        page.evaluate("() => { void readAloudOwner().loadWitVoices(); }")
        deadline = time.monotonic() + STATE_S
        while len(delayed) < 1 and time.monotonic() < deadline:
            page.wait_for_timeout(20)
        check(len(delayed) == 1, "the delayed refresh catalogue was not requested")
        page.evaluate("() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))")
        with api.lock:
            check(not api.prepares, "a catalogue refresh prepared with the default voice before settling")
        delayed[0].fulfill(json={"backend": "wit", "voices": VOICES})
        page.unroute("**/api/v1/read-aloud/voices")
        page.wait_for_function("() => readAloudOwner().preparedSpeech.size() > 0")
        page.evaluate("() => readAloudOwner().stopReading()")
        page.click("#read-aloud")
        with api.lock:
            check(bool(api.prepares) and all(p.get("voice") == saved for p in api.prepares),
                  "a refreshed read used a different voice")
    # Settings names the Wit.ai voice and lists its catalogue.
    page.click("#open-settings")
    page.wait_for_selector("#screen-settings", state="visible", timeout=int(STATE_S * 1000))
    page.click("#fold-settings-voice-agent")
    page.click("#fold-reading-full")
    page.wait_for_selector("#settings-audio-source", state="visible", timeout=int(STATE_S * 1000))
    page.wait_for_function(
        "() => document.querySelectorAll('#settings-wit-voice option').length === 3",
        timeout=int(STATE_S * 1000))
    check(page.input_value("#settings-audio-source") == "wit",
          "Settings did not offer the Wit.ai voice as the selected reader")
    check(page.is_visible("#wit-voice-picker"), "the Wit.ai voice picker stayed hidden")
    if valid:
        check(page.input_value("#settings-wit-voice") == saved, "a valid saved voice was lost")
        page.route("**/api/v1/read-aloud/voices", lambda route: route.fulfill(status=503, json={}))
        page.evaluate("() => readAloudOwner().loadWitVoices()")
        check(page.is_disabled("#settings-wit-voice") and "could not" in page.inner_text("#wit-voice-state"),
              "a failed list left a stale picker")
        page.unroute("**/api/v1/read-aloud/voices")
        page.evaluate("() => readAloudOwner().loadWitVoices()")
        check(page.input_value("#settings-wit-voice") == saved, "a temporary outage erased the choice")
        # `#693 voice-settings-validation`: a configured voice known not to work is not offered.
        for standing, words in (("missing", "configured voice is unavailable"), ("unset", "no configured voice")):
            answer = {"backend": "wit", "voices": VOICES, "default": {"standing": standing}}
            page.route("**/api/v1/read-aloud/voices", lambda route, _request, answer=answer: route.fulfill(json=answer))
            page.evaluate("() => readAloudOwner().loadWitVoices()")
            check(bool(page.evaluate("() => document.querySelector('#settings-wit-voice option').disabled")),
                  f"{standing}: the unusable configured voice can still be chosen")
            check(page.input_value("#settings-wit-voice") == saved, f"{standing}: the reader's own voice was lost")
            check(words not in page.inner_text("#wit-voice-state"), f"{standing}: a working choice carries a warning")
            page.evaluate("() => readAloudOwner().setWitVoice('wit$Retired', false)")
            check(words in page.inner_text("#wit-voice-state"),
                  f"{standing}: a stale synced choice fell back to an unusable voice without a word")
            page.unroute("**/api/v1/read-aloud/voices")
        page.evaluate("() => readAloudOwner().loadWitVoices()")
        check(not page.evaluate("() => document.querySelector('#settings-wit-voice option').disabled"),
              "the configured voice stayed closed after it returned")
    else:
        check(page.input_value("#settings-wit-voice") == "" and
              page.evaluate("() => readAloudOwner().witVoice === ''") and
              "unavailable" in page.inner_text("#wit-voice-state"),
              "a retired saved voice stayed active or was replaced without telling the reader")
        page.select_option("#settings-wit-voice", "wit$Clara")
    check("unavailable" not in page.inner_text("#wit-voice-state"),
          "a valid choice kept the warning about the old voice")
    shot("settings-wit-voice")
    page.click("#close-settings")

    # Reading asks for the picked voice, and a tap is heard.
    page.click("#read-aloud")
    page.wait_for_function(f"() => readAloudOwner().preparedSpeech.size() === {len(MESSAGES)}", timeout=int(STATE_S * 1000))
    # `#2003`: the press now starts the first visible message at once.
    # Stop it (mode stays armed) and forget its asks: the tap below then
    # asks first, as it did when Read only armed.
    page.evaluate("() => readAloudOwner().stopReading()")
    with api.lock:
        api.timings.clear()
        api.reads.clear()
    with api.lock:
        prepares = list(api.prepares)
    check(len(prepares) > 0 and all(p.get("voice") == "wit$Clara" for p in prepares),
          f"speech preparation did not ask for the picked voice: {prepares}")
    viewport = page.viewport_size or {"width": 1440, "height": 900}
    if viewport["width"] < 600:
        page.tap('#discord-log > li[data-id="401"] .body')
    else:
        page.click('#discord-log > li[data-id="401"] .body')
    deadline = time.monotonic() + STATE_S
    timing: Json | None = None
    while time.monotonic() < deadline:
        with api.lock:
            timing = next((t for name, t in api.timings if name == "ticket-401"), None)
        if timing:
            break
        time.sleep(0.05)
    if timing is None:
        raise AssertionError("the page never reported the Wit.ai read audible")
    audible = timing.get("tap_to_audible_ms")
    if not isinstance(audible, int):
        raise AssertionError(f"the Wit.ai read did not report a tap-to-audible time: {timing}")
    print(f"Wit.ai read tap to audible: {audible} ms", flush=True)
    if benchmark:
        check(audible < AUDIBLE_BENCHMARK_MS,
              f"the Wit.ai read was not promptly audible: {timing}")
    with api.lock:
        check("401" in api.reads, f"the ticket was never played: {api.reads}")
    shot("read-aloud-wit")


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    import os
    executable = args.browser_executable or os.environ.get("VIBE_TALK_CHROMIUM")

    api = FakeApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api, page_sources.served(args.web_root)))
    server.daemon_threads = True
    threading.Thread(target=server.serve_forever, daemon=True).start()
    url = f"http://127.0.0.1:{server.server_port}/"
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)

    try:
        with sync_playwright() as playwright:
            for name, width, height, mobile in [
                ("phone", 393, 852, True),
                ("desktop", 1440, 900, False),
            ]:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-wit-chrome-") as profile:
                    context = playwright.chromium.launch_persistent_context(
                        profile,
                        args=CHROMIUM_AUDIO_ARGS,
                        headless=True,
                        executable_path=executable,
                        viewport={"width": width, "height": height},
                        is_mobile=mobile,
                        has_touch=mobile,
                    )
                    browser_waits.hot_host_timeouts(context)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda error: errors.append(str(error)))

                    def shot(step: str, _name: str = name, _page: "Page" = page) -> None:
                        if args.screenshots:
                            _page.screenshot(path=str(args.screenshots / f"{_name}-{step}.png"))

                    with api.lock:
                        api.prepares.clear()
                        api.timings.clear()
                        api.reads.clear()
                    walk(page, api, url, shot, args.benchmark)
                    check(not errors, f"page errors during the {name} walk: {errors}")
                    context.close()
                    print(f"wit read-aloud walk ({name} {width}x{height}): ok")
    finally:
        server.shutdown()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
