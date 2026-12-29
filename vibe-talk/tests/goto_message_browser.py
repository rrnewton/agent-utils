#!/usr/bin/env python3
"""Go to message, in real Chromium at 1280x800 and 390x852, light and dark.

`#2927 goto-message`. Ctrl+Cmd+M (Ctrl+Alt+M off a Mac) opens a modal; the
reader pastes a message number in whatever shape an agent produced it —
`(:1863):` is the owner's example — and Enter jumps to that message with a
tapped short reference's landing, Back included. What resolves to nothing
stays in the modal with plain words. The fake server answers the resolve
read as the real route does (strictly in the channel; the Rust half is
tested in `tests/goto_refs.rs`).

Pass --screenshots DIR to keep a PNG of each state for review: the modal
open, the landing, and the unresolved saying, at each size and scheme.
"""

from __future__ import annotations

import argparse
import json
import mimetypes
import os
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal
from urllib.parse import parse_qs, unquote, urlsplit

import offline_cache_browser as fixture
from offline_cache_browser import CHANNEL, SCOPES, TOKEN, Json, check, message
from two_column_browser import Desk
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

WEB_ROOT = fixture.WEB_ROOT
SIZES = (("desk", 1280, 800, False), ("phone", 390, 852, True))
THREAD = "spaces/A/threads/one"
CHAN = str(CHANNEL["id"])


class GotoApi(fixture.FakeApi):
    """One thread, and a Main message citing its answer by a mangled number."""

    def __init__(self) -> None:
        super().__init__()
        root = {"id": THREAD, "root_message_id": "201", "is_root": True,
                "reply_count": 1, "reply_count_exact": True}
        self.messages = [
            message(0, "main channel announcement"),
            message(1, "a thread root", root),
            message(2, "an answer in the thread", {**root, "is_root": False}),
            message(3, "the answer is in (:1863): and 🧵60"),
        ]
        self.threads = [{
            "id": THREAD, "root": self.messages[1], "title": "a thread root",
            "reply_count": 1, "reply_count_exact": True,
            "updated_at": self.messages[2]["timestamp"],
        }]

    def resolve(self, query: dict[str, list[str]]) -> tuple[int, Json]:
        kind = (query.get("kind") or [""])[0]
        n = (query.get("n") or [""])[0]
        if kind == "message" and n == "1863":
            return 200, {"channel": CHANNEL, "service": "discord", "kind": "message",
                         "message": "202", "thread": THREAD}
        if kind == "thread" and n == "60":
            return 200, {"channel": CHANNEL, "service": "discord", "kind": "thread",
                         "message": None, "thread": THREAD}
        return 404, {"error": "unresolved_ref",
                     "detail": f"No {kind or 'message'} {n} in this channel."}


def handler_for(api: GotoApi) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *_args: object) -> None:
            pass

        def do_GET(self) -> None:  # noqa: N802
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            if not path.startswith("/api/"):
                self.asset(path)
                return
            scope = SCOPES.get(self.headers.get("Authorization") or "")
            if scope is None:
                self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
            elif path == "/api/v1/client-config":
                self.json(200, api.client_config(scope))
            elif path.endswith("/short-refs/resolve"):
                status, payload = api.resolve(parse_qs(parts.query))
                self.json(status, payload)
            elif path.endswith("/timeline"):
                self.json(200, api.timeline(parse_qs(parts.query)))
            elif path.endswith("/pins"):
                self.json(200, api.pin_list())
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served"})

        def do_POST(self) -> None:  # noqa: N802
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            self.json(404, {"error": "not_found", "detail": "not served"})

        def asset(self, request_path: str) -> None:
            relative = "voice.html" if request_path == "/" else request_path.lstrip("/")
            target = (WEB_ROOT / relative).resolve()
            if WEB_ROOT not in target.parents or not target.is_file():
                self.send_error(404)
                return
            body = target.read_bytes()
            self.send_response(200)
            self.send_header("Content-Type",
                             mimetypes.guess_type(target.name)[0] or "application/octet-stream")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def json(self, status: int, payload: Json) -> None:
            body = json.dumps(payload).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            try:
                self.wfile.write(body)
            except OSError:
                pass

        def stream(self) -> None:
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                while not api.stopping.wait(1):
                    self.wfile.write(b": keep-alive\n\n")
                    self.wfile.flush()
            except OSError:
                pass

    return Handler


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=WEB_ROOT,
                        help="directory holding the page to serve")
    parser.add_argument("--screenshots", type=Path,
                        help="directory to write one PNG per state into (default: none)")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    globals()["WEB_ROOT"] = fixture.WEB_ROOT
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, touch in SIZES:
            for scheme in ("dark", "light"):
                report.append(walk(playwright.chromium, args, f"{label}-{scheme}",
                                   width, height, touch, scheme))
    for line in report:
        print(line)
    return 0


def walk(chromium: BrowserType, args: argparse.Namespace, label: str,
         width: int, height: int, touch: bool, scheme: Literal["light", "dark"]) -> str:
    api = GotoApi()
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-goto-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme=scheme,
                has_touch=touch, is_mobile=touch)
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, f"goto-{label}", width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            goto_walk(desk, api)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height} {scheme}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def goto_walk(desk: Desk, api: GotoApi) -> None:
    page: Page = desk.page
    page.fill("#api-token", TOKEN)
    page.click("#save-token")
    try:
        page.wait_for_function("() => !document.getElementById('screen-welcome').hidden || !document.getElementById('screen-main').hidden", timeout=3_000)
        if page.evaluate("() => !document.getElementById('screen-welcome').hidden"):
            page.click("#welcome-start")
    except Exception:
        pass  # no first-run Welcome on this path
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length >= 3",
                  "the channel did not open")
    desk.settled()
    desk.shot("main")

    # The chord opens the box with its field focused.
    page.keyboard.press("Control+Meta+m")
    desk.wait_for("() => !document.getElementById('goto-message').hidden",
                  "Ctrl+Cmd+M did not open the box")
    focused = page.evaluate("() => document.activeElement?.id")
    check(focused == "goto-message-field", f"the field does not hold the focus: {focused}")
    desk.settled()
    desk.shot("modal-open")

    # The mangled shape jumps: the answer lands, highlighted, in its thread.
    page.fill("#goto-message-field", "(:1863):")
    page.keyboard.press("Enter")
    desk.wait_for("""() => {
      const row = document.querySelector('#discord-log > li[data-id="202"]');
      return row && (row.querySelector('.linked-marker') || row.classList.contains('linked')
        || row.getAttribute('data-landed') === 'true');
    }""", "(:1863): did not land on its message")
    check(page.evaluate("() => document.getElementById('goto-message').hidden"),
          "the box stayed open over the landing")
    desk.settled()
    desk.shot("landing")

    # Back returns to the citing message's place.
    page.go_back()
    desk.wait_for("""() => {
      const row = document.querySelector('#discord-log > li[data-id="203"]');
      const heading = document.getElementById('thread-heading');
      return row && (!heading || heading.hidden);
    }""", "Back did not return from the jump")
    desk.settled()
    desk.shot("back")

    # The bar button and Ctrl+Alt+M open it too; an unknown number stays
    # in the box with plain words. The button stands in the open search bar,
    # beside the glass, so the reader opens the bar first.
    page.click("#search-toggle")
    page.wait_for_selector("#goto-message-open", state="visible", timeout=10_000)
    page.click("#goto-message-open")
    desk.wait_for("() => !document.getElementById('goto-message').hidden",
                  "the bar button did not open the box")
    page.fill("#goto-message-field", "424242")
    page.keyboard.press("Enter")
    desk.wait_for("""() => {
      const error = document.getElementById('goto-message-error');
      return error && !error.hidden && error.textContent.includes('424242');
    }""", "an unknown number is not answered in plain words")
    check(page.evaluate("() => !document.getElementById('goto-message').hidden"),
          "an unknown number closed the box")
    desk.settled()
    desk.shot("unresolved")
    page.keyboard.press("Escape")
    desk.wait_for("() => document.getElementById('goto-message').hidden",
                  "Esc did not close the box")

    overflow = page.evaluate("() => document.documentElement.scrollWidth - window.innerWidth")
    check(overflow <= 0, f"the page overflows sideways: {overflow}")
    desk.notes.append("the chord and button open the box, (:1863): jumps, Back returns, "
                      "an unknown number stays with plain words")


if __name__ == "__main__":
    raise SystemExit(main())
