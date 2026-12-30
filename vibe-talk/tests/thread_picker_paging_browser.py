#!/usr/bin/env python3
"""The thread picker's Pinned filter and Back/Forward paging, in real Chromium.

`#2919 thread-picker-pinned-paging`. Twenty threads stand in the fake server,
paged ten at a time on one cursor, the oldest pinned and the second oldest
bang-bound (pinned by default). The walk opens the picker, pages Back past
what the store first holds (reading the older page on the server's cursor),
pages Forward again, turns the Pinned filter on and finds the oldest thread,
opens it, and checks the place survives close and reopen. Across every turn
the message row being read behind the pop-up must not move (rule 370).

Sizes 390x852 and 1280x800, dark for the full walk and light for a stills
pass, so the matrix covers phone/desktop x light/dark. Pass
--screenshots DIR to keep a PNG of each state for review.
"""

from __future__ import annotations

import argparse
from datetime import datetime, timedelta, timezone
import json
import mimetypes
import os
import re
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal
from urllib.parse import parse_qs, unquote, urlsplit

import offline_cache_browser as fixture
from offline_cache_browser import CHANNEL, SCOPES, TOKEN, Json, check, message
from thread_pin_picker_browser import PinApi
from two_column_browser import Desk
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

WEB_ROOT = fixture.WEB_ROOT
CURSOR = "older-ten"
THREADS = 20


def thread_id(n: int) -> str:
    return f"spaces/A/threads/t{n:02d}"


def stamp(hours_ago: float) -> str:
    at = datetime(2026, 11, 20, 9, 0, tzinfo=timezone.utc) - timedelta(hours=hours_ago)
    return at.strftime("%Y-%m-%dT%H:%M:%SZ")


class PagingApi(PinApi):
    """Twenty threads, t01 the newest; t20 pinned, t19 bang-bound."""

    def __init__(self) -> None:
        super().__init__()
        self.messages = []
        self.threads = []
        index = 0
        for n in range(THREADS, 0, -1):
            tid = thread_id(n)
            root: Json = {"id": tid, "root_message_id": None, "is_root": True,
                          "reply_count": 1, "reply_count_exact": True}
            root_text = (f"!@agent-one thread {n} needs a look" if n == 19
                         else f"Thread {n} root notes")
            root_msg = message(index, root_text, root)
            index += 1
            root_msg["timestamp"] = stamp(n * 5 + 1)
            root["root_message_id"] = root_msg["id"]
            reply_msg = message(index, f"Thread {n} latest reply", {**root, "is_root": False})
            index += 1
            reply_msg["timestamp"] = stamp(n * 5)
            self.messages += [root_msg, reply_msg]
            self.threads.append({
                "id": tid, "root": root_msg, "title": f"Thread {n} root notes",
                "reply_count": 1, "reply_count_exact": True,
                "updated_at": reply_msg["timestamp"]})
        self.threads.sort(key=lambda t: str(t["updated_at"]), reverse=True)
        self.pin_times: dict[str, int] = {thread_id(20): 1_790_000_000_000}
        # Fifty-five newer channel messages stand between the reader and every
        # thread root, so Main's newest page (fifty) holds no root: the picker
        # knows threads only from the directory walk, as on a busy channel.
        for i in range(55):
            filler = message(index, f"Channel chatter {i} about the release train")
            index += 1
            at = datetime(2026, 11, 20, 9, 0, tzinfo=timezone.utc) + timedelta(minutes=i)
            filler["timestamp"] = at.strftime("%Y-%m-%dT%H:%M:%SZ")
            self.messages.append(filler)

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "discuss_available": True}

    def timeline(self, query: dict[str, list[str]]) -> Json:
        answer = super().timeline(query)
        answer["thread_pins_revision"] = self.thread_pins_revision
        view = query.get("view", ["main"])[0]
        if view in ("main", "flat"):
            rows = answer["messages"]
            assert isinstance(rows, list)
            limit = int(query.get("limit", ["50"])[0])
            kept = rows[-limit:]
            answer["messages"] = kept
            answer["has_more"] = len(rows) > limit
            answer["next_before"] = "older-main" if len(rows) > limit else None
            answer["returned"] = len(kept)
            return answer
        if view != "threads":
            return answer
        before = query.get("before", [None])[0]
        rows = self.threads[10:] if before == CURSOR else self.threads[:10]
        answer["threads"] = list(reversed(rows))
        answer["has_more"] = before != CURSOR
        answer["next_before"] = CURSOR if before != CURSOR else None
        answer["returned"] = len(rows)
        return answer

    def thread_pin_list(self) -> Json:
        with self.lock:
            records = [{"thread_id": t, "pinned": p,
                        "updated_ms": self.pin_times.get(t, 1_790_000_000_000)}
                       for t, p in sorted(self.thread_pins.items())]
            return {"channel": CHANNEL, "records": records,
                    "revision": self.thread_pins_revision}

    def set_thread_pin(self, thread_id_: str, pinned: bool) -> Json:
        answer = super().set_thread_pin(thread_id_, pinned)
        if answer["changed"]:
            self.pin_times[thread_id_] = 1_790_000_100_000 + self.thread_pins_revision
        return answer

    def pinned_threads(self, query: dict[str, list[str]]) -> Json:
        with self.lock:
            reserved = {"archive", "agents", "locks", "bridges", "aliases",
                        "turnover-pins", "restore", "restore-reports", "lean-settings"}

            def agent_of(content: str) -> bool:
                words = content.split()
                name = words[0][2:] if words and words[0].startswith("!@") else ""
                return bool(name) and len(name) <= 32 and re.fullmatch(r"[a-z][a-z0-9-]*", name) is not None \
                    and name not in reserved

            roots: dict[str, Json] = {}
            for m in self.messages:
                thread = m.get("thread")
                if isinstance(thread, dict) and thread.get("is_root"):
                    roots[str(thread["id"])] = m
            effective = {tid for tid, root in roots.items() if agent_of(str(root["content"]))}
            for tid, pinned in self.thread_pins.items():
                if pinned:
                    effective.add(tid)
                else:
                    effective.discard(tid)
            by_id = {str(t["id"]): t for t in self.threads}

            def activity(tid: str) -> int:
                known = by_id.get(tid)
                if known is not None:
                    return int(datetime.fromisoformat(
                        str(known["updated_at"]).replace("Z", "+00:00")).timestamp() * 1000)
                return self.pin_times.get(tid, 0)

            ordered = sorted(effective, key=lambda tid: (activity(tid), tid), reverse=True)
            before = query.get("before", [None])[0]
            if before:
                ms_text, _, boundary_id = before.partition(":")
                bound = (int(ms_text), boundary_id)
                ordered = [tid for tid in ordered if (activity(tid), tid) < bound]
            limit = min(99, max(1, int(query.get("limit", ["50"])[0])))
            page_ids = ordered[:limit]
            summaries: list[Json] = []
            for tid in reversed(page_ids):
                known = by_id.get(tid)
                if known is not None:
                    summaries.append({**known, "pinned": True})
                else:
                    at = datetime.fromtimestamp(activity(tid) / 1000, tz=timezone.utc)
                    summaries.append({"id": tid, "root": None, "title": "Thread",
                                      "reply_count": None, "reply_count_exact": False,
                                      "updated_at": at.strftime("%Y-%m-%dT%H:%M:%SZ"),
                                      "pinned": True})
            has_more = len(ordered) > limit
            last = page_ids[-1] if page_ids else None
            return {"channel": CHANNEL, "threads": summaries, "has_more": has_more,
                    "next_before": f"{activity(last)}:{last}" if has_more and last else None,
                    "total": len(effective), "revision": self.thread_pins_revision}


def handler_for(api: PagingApi) -> type[BaseHTTPRequestHandler]:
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
            elif path.endswith("/timeline"):
                self.json(200, api.timeline(parse_qs(parts.query)))
            elif path.endswith("/pinned-threads"):
                self.json(200, api.pinned_threads(parse_qs(parts.query)))
            elif path.endswith("/thread-pins"):
                self.json(200, api.thread_pin_list())
            elif path.endswith("/pins"):
                self.json(200, api.pin_list())
            elif path.endswith("/stream"):
                self.stream()
            else:
                self.json(404, {"error": "not_found", "detail": "not served"})

        def do_PUT(self) -> None:  # noqa: N802
            self.thread_pin_write(True)

        def do_DELETE(self) -> None:  # noqa: N802
            self.thread_pin_write(False)

        def do_POST(self) -> None:  # noqa: N802
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            self.json(404, {"error": "not_found", "detail": "not served"})

        def thread_pin_write(self, pinned: bool) -> None:
            self.rfile.read(int(self.headers.get("Content-Length") or 0))
            path = unquote(urlsplit(self.path).path)
            found = re.fullmatch(r"/api/v1/channels/[^/]+/thread-pins/(.+)", path)
            if not found:
                self.json(404, {"error": "not_found", "detail": "not served"})
            elif SCOPES.get(self.headers.get("Authorization") or "") != "write":
                self.json(403, {"error": "forbidden", "detail": "read only"})
            else:
                self.json(200, api.set_thread_pin(found.group(1), pinned))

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


PICKER_JS = """() => {
    const popup = document.querySelector('.thread-picker-popup');
    if (!popup || popup.hidden) return null;
    const rows = [...popup.querySelectorAll('.thread-picker-thread')].map((row) => ({
        value: row.getAttribute('data-value'),
        pinned: row.hasAttribute('data-pinned'),
        current: row.hasAttribute('data-current'),
        height: row.getBoundingClientRect().height,
    }));
    const label = popup.querySelector('.thread-picker-pagelabel');
    const button = (name) => {
        const found = [...popup.querySelectorAll('.thread-picker-pagebutton')]
            .find((b) => b.getAttribute('aria-label') === name);
        return found ? {disabled: found.disabled, height: found.getBoundingClientRect().height} : null;
    };
    const toggle = popup.querySelector('.thread-picker-pinned-toggle');
    const note = popup.querySelector('.thread-picker-note');
    const reading = [...document.querySelectorAll('#discord-log > li[data-id]')]
        .find((li) => li.getBoundingClientRect().bottom > 0);
    return {rows,
            label: label ? label.textContent.trim() : null,
            back: button('Older threads'), forward: button('Newer threads'),
            toggle: toggle ? {pressed: toggle.getAttribute('aria-pressed'),
                              label: toggle.getAttribute('aria-label'),
                              height: toggle.getBoundingClientRect().height} : null,
            note: note ? note.textContent.trim() : null,
            reading: reading ? {id: reading.getAttribute('data-id'),
                                top: reading.getBoundingClientRect().top} : null,
            overflow: document.documentElement.scrollWidth - window.innerWidth};
}"""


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
    # Named subsets, so a booked run can take one size or scheme at a time.
    sizes = os.environ.get("PICKER_WALK_SIZES", "all")
    schemes = os.environ.get("PICKER_WALK_SCHEMES", "all")
    with sync_playwright() as playwright:
        for label, width, height, touch in (("desk", 1280, 800, False), ("phone", 390, 852, True)):
            if sizes not in ("all", label):
                continue
            if schemes in ("all", "dark"):
                report.append(walk(playwright.chromium, args, label, width, height, touch, "dark", full=True))
            if schemes in ("all", "light"):
                report.append(walk(playwright.chromium, args, label, width, height, touch, "light", full=False))
    for line in report:
        print(line)
    return 0


def walk(chromium: BrowserType, args: argparse.Namespace, label: str,
         width: int, height: int, touch: bool, scheme: Literal["dark", "light"], full: bool) -> str:
    api = PagingApi()
    api.thread_pins[thread_id(20)] = True
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-pickerpage-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme=scheme,
                has_touch=touch, is_mobile=touch)
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, f"pickerpage-{label}-{scheme}", width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            picker_walk(desk, api, full)
            check(not errors, f"{label} {scheme}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height} {scheme}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def picker_state(desk: Desk) -> Json:
    found = desk.page.evaluate(PICKER_JS)
    assert isinstance(found, dict), "the picker pop-up is not standing"
    return found


def row_ids(state: Json) -> list[str]:
    rows = state["rows"]
    assert isinstance(rows, list)
    return [str(row["value"]).removeprefix("thread:") for row in rows if isinstance(row, dict)]


def expect_label(desk: Desk, label: str) -> Json:
    desk.wait_for(
        f"() => document.querySelector('.thread-picker-pagelabel')?.textContent.trim() === {json.dumps(label)}",
        f"the page label did not become {label!r}", seconds=120)
    desk.settled()
    return picker_state(desk)


def reading_still(desk: Desk, before: object, what: str) -> None:
    after = picker_state(desk)["reading"]
    assert isinstance(before, dict) and isinstance(after, dict), "no reading row to measure"
    desk.check(after["id"] == before["id"]
               and abs(float(str(after["top"])) - float(str(before["top"]))) <= 0.5,
               f"{what} moved the row being read: {before} -> {after}")


def picker_walk(desk: Desk, api: PagingApi, full: bool) -> None:
    page: Page = desk.page
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    page.wait_for_selector("#search-toggle", state="visible", timeout=120_000)
    desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length >= 10",
                  "the channel did not open", seconds=120)
    desk.settled()
    page.click("#thread-select")
    state = expect_label(desk, "Page 1")
    desk.check(row_ids(state) == [thread_id(n) for n in range(8, 0, -1)],
               f"page 1 is not the newest eight, oldest of it at the top: {row_ids(state)}")
    forward = state["forward"]
    assert isinstance(forward, dict), "no Forward control"
    desk.check(forward["disabled"] is True, f"Forward stands live on page 1: {forward}")
    for name in ("back", "forward", "toggle"):
        part = state[name]
        assert isinstance(part, dict), f"no {name} control"
        desk.check(float(str(part["height"])) >= 48, f"{name} is under the 48px tap minimum: {part}")
    desk.check(float(str(state["overflow"])) <= 0, f"the pop-up overflows sideways: {state['overflow']}")
    reading = state["reading"]
    desk.shot("1-page1")
    if not full:
        page.click(".thread-picker-pinned-toggle")
        desk.wait_for(
            "() => [...document.querySelectorAll('.thread-picker-thread')]"
            ".map((row) => row.getAttribute('data-value')).join(',')"
            f" === 'thread:{thread_id(20)},thread:{thread_id(19)}'",
            "the filter did not find both pinned threads", seconds=120)
        desk.settled()
        state = picker_state(desk)
        desk.check(state["label"] is None, f"a one-page filter still stands a pager up: {state['label']}")
        desk.shot("2-filter")
        desk.notes.append("stills pass: page 1 and the Pinned filter")
        return

    page.click(".thread-picker-pagebutton[aria-label='Older threads']")
    state = expect_label(desk, "Page 2")
    desk.check(row_ids(state) == [thread_id(10), thread_id(9)],
               f"page 2 is not the rest of the held threads: {row_ids(state)}")
    reading_still(desk, reading, "paging Back within the held threads")
    page.click(".thread-picker-pagebutton[aria-label='Older threads']")
    state = expect_label(desk, "Page 2 of 3")
    desk.check(row_ids(state) == [thread_id(n) for n in range(16, 8, -1)],
               f"the older read did not fill page 2: {row_ids(state)}")
    reading_still(desk, reading, "reading the older page")
    page.click(".thread-picker-pagebutton[aria-label='Older threads']")
    state = expect_label(desk, "Page 3 of 3")
    desk.check(row_ids(state) == [thread_id(n) for n in range(20, 16, -1)],
               f"page 3 is not the oldest stretch: {row_ids(state)}")
    back = state["back"]
    assert isinstance(back, dict)
    desk.check(back["disabled"] is True, "Back stands live on the oldest page")
    reading_still(desk, reading, "paging to the oldest page")
    desk.shot("2-page3")
    page.click(".thread-picker-pagebutton[aria-label='Newer threads']")
    state = expect_label(desk, "Page 2 of 3")
    reading_still(desk, reading, "paging Forward")
    desk.notes.append("paging both ways on the server's cursor; the reading row never moved")

    page.click(".thread-picker-pinned-toggle")
    desk.wait_for(
        "() => [...document.querySelectorAll('.thread-picker-thread')]"
        ".map((row) => row.getAttribute('data-value')).join(',')"
        f" === 'thread:{thread_id(20)},thread:{thread_id(19)}'",
        "the filter did not find the pinned threads off page 1", seconds=120)
    desk.settled()
    state = picker_state(desk)
    rows = state["rows"]
    assert isinstance(rows, list)
    desk.check(all(isinstance(row, dict) and row["pinned"] is True for row in rows),
               f"a filtered row wears no pin: {rows}")
    toggle = state["toggle"]
    assert isinstance(toggle, dict)
    desk.check(toggle["pressed"] == "true" and toggle["label"] == "Show all threads",
               f"the toggle does not say its state: {toggle}")
    reading_still(desk, reading, "turning the filter on")
    desk.shot("3-filter")

    # The place is kept: close with Escape, reopen, and the filter and rows stand.
    page.keyboard.press("Escape")
    desk.wait_for("() => document.querySelector('.thread-picker-popup').hidden",
                  "Escape did not close the pop-up", seconds=120)
    page.click("#thread-select")
    desk.wait_for(
        "() => [...document.querySelectorAll('.thread-picker-thread')]"
        ".map((row) => row.getAttribute('data-value')).join(',')"
        f" === 'thread:{thread_id(20)},thread:{thread_id(19)}'",
        "reopening lost the filtered place", seconds=120)
    desk.settled()
    state = picker_state(desk)
    desk.notes.append("the filtered place survives close and reopen")

    page.click(f".thread-picker-thread[data-value='thread:{thread_id(20)}'] .thread-picker-open")
    desk.wait_for(
        f"() => document.getElementById('thread-select').value === 'thread:{thread_id(20)}'",
        "choosing the oldest pinned thread did not open it", seconds=120)
    desk.wait_for("() => document.querySelector('.thread-picker-popup').hidden",
                  "the pop-up stayed up over the opened thread", seconds=120)
    desk.notes.append("the oldest pinned thread opens from the filter")

    # Stills: Discuss open, and on a phone the keyboard up over the composer.
    if page.locator("#discuss-open").is_visible():
        page.click("#discuss-open")
        desk.settled()
        desk.shot("4-discuss")
    if desk.width < 900:
        page.focus("#channel-compose-text")
        desk.settled()
        desk.shot("5-keyboard")


if __name__ == "__main__":
    raise SystemExit(main())
