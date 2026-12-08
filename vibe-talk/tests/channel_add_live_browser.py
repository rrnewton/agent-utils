#!/usr/bin/env python3
"""`#2797 vibe-talk-channel-add-state`: adding a channel from Settings > Browse, through the real router.

The owner, 2026-12-04: "I added a new channel ... when I went back to my channel list it was not there
... tried to add it again, it said it was already added and a minute later it did appear". The server
had refused the add twice, because the service limited the read that checks a new channel, and the page
said so only as a status line in an operator's words; the add that worked then read "Already added".

This walk runs the release binary with a Slack provider whose Web API is a fake served here (the
provider side only: `auth.test`, `users.conversations`, `conversations.info`, `conversations.history`,
`conversations.replies`, `users.info`), so every request the page makes goes through the real router,
the real add route, the real Slack client and its rate-limit handling. In current Chromium, at a phone's
size (dark) and a desk's (light):

  Browse lists the channels; the one already configured reads "Already added" -> Add on a channel whose
  lookup the fake holds: "Adding…" -> released: "Added", and the bar's picker has it at once, with no
  read of the list or client-config after the add -> Add on a channel whose check the fake rate-limits
  once: the server waits that out once and checks again, so the add lands with no retry on the page
  (two checks, no more) -> Add on a channel limited twice: past the server's one wait, so "Retrying in
  1 s" with Cancel, not in the picker; the page clock brought forward: the page's one retry lands with
  no click, "Added", in the picker -> Add on a channel limited four times (the owner's case): the page's
  retry is refused too, so the row reads "Not added" with Try again and the line says it was not added
  because Slack is busy; Try again: "Added", in the picker. Through Add -> Adding… -> Added and Add ->
  Retrying -> Not added the tapped row and its neighbour hold their place (ui-rules R12, 0.5 px).

Then a short list on a tall desk window (Browse searched down to one row): the tapped row holds
wherever the page had room to scroll back by the shift; where it had not, the shift is measured and
printed as it is.

Waits are on conditions; the page's retry countdown runs on Playwright's page clock, paused and brought
forward. The one wait on time is a lower bound: after a 429 with `Retry-After: 0` the server's Slack
client holds that method for 50 ms, so the walk lets at least 0.25 s pass after the fake's last 429
before it starts the next case, which keeps each case's count of 429s its own; load can only lengthen
it (owner rule 346). `--screenshots DIR` keeps a PNG of the
Browse panel in each state; `--binary PATH` runs another build. The walk prints the tree's commit.
"""

from __future__ import annotations

import argparse
import json
import socket
import subprocess
import tempfile
import threading
import time
import urllib.error
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Literal

from playwright.sync_api import Page, sync_playwright

import browser_waits

ROOT = Path(__file__).resolve().parent.parent
READ_TOKEN = "channel-add-walk-read-token-not-a-real-credential"
WRITE_TOKEN = "channel-add-walk-write-token-not-a-real-credential"
SLACK_TOKEN = "channel-add-walk-slack-token-never-sent-anywhere"
LEAD = "C0WALKLEAD1"
# The conversations the fake's account is in, by id: Browse lists them as "#name".
CONVERSATIONS = {
    LEAD: "lead-team",
    "C0WALKOPS02": "ops-room",
    "C0WALKREL03": "release-train",
    "C0WALKNEW04": "new-room",
    "C0WALKBSY05": "busy-room",
}
# What the server's Slack client holds a method for after a 429 with `Retry-After: 0` is 50 ms; the
# walk lets at least this much pass after the fake's last 429 before the next add.
AFTER_LIMIT_S = 0.25


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


class FakeSlack:
    """The provider side: the Slack Web API methods this walk's server calls, answered from memory."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        # conversations.history answers left to refuse with a rate limit, by conversation.
        self.limited: dict[str, int] = {}
        self.last_limit = 0.0
        # While set, conversations.info waits for `released` before it answers.
        self.hold_info = False
        self.released = threading.Event()
        self.calls: list[str] = []
        self.history_calls: dict[str, int] = {}

    def limit(self, conversation: str, times: int) -> None:
        with self.lock:
            self.limited[conversation] = times

    def quiet_since_limit(self) -> bool:
        with self.lock:
            return time.monotonic() - self.last_limit >= AFTER_LIMIT_S

    def answer(self, method: str, form: dict[str, str]) -> tuple[int, dict[str, object], dict[str, str]]:
        with self.lock:
            self.calls.append(method)
        channel = form.get("channel", "")
        if method == "auth.test":
            return 200, {"ok": True, "user_id": "U0WALKBOT1", "user": "walk-bot", "team_id": "T0WALK001"}, {}
        if method == "users.info":
            user = form.get("user", "U0WALKADA1")
            return 200, {"ok": True, "user": {"id": user, "name": "ada", "real_name": "Ada",
                                              "profile": {"display_name": "Ada", "real_name": "Ada"}}}, {}
        if method == "users.conversations":
            channels = [{"id": cid, "name": name, "is_channel": True} for cid, name in CONVERSATIONS.items()]
            return 200, {"ok": True, "channels": channels, "response_metadata": {"next_cursor": ""}}, {}
        if method == "conversations.info":
            with self.lock:
                hold = self.hold_info
            if hold:
                self.released.wait(timeout=browser_waits.HANG_BACKSTOP_MS / 1000)
            if channel not in CONVERSATIONS:
                return 200, {"ok": False, "error": "channel_not_found"}, {}
            return 200, {"ok": True, "channel": {"id": channel, "name": CONVERSATIONS[channel], "is_channel": True}}, {}
        if method == "conversations.history":
            with self.lock:
                self.history_calls[channel] = self.history_calls.get(channel, 0) + 1
                left = self.limited.get(channel, 0)
                if left > 0:
                    self.limited[channel] = left - 1
                    self.last_limit = time.monotonic()
            if left > 0:
                return 429, {"ok": False, "error": "ratelimited"}, {"Retry-After": "0"}
            if channel not in CONVERSATIONS:
                return 200, {"ok": False, "error": "channel_not_found"}, {}
            messages = [{"type": "message", "ts": f"1764870{n:03d}.000100", "user": "U0WALKADA1",
                         "text": f"Note {n} in {CONVERSATIONS[channel]}."} for n in range(3, 0, -1)]
            return 200, {"ok": True, "messages": messages, "has_more": False}, {}
        if method == "conversations.replies":
            return 200, {"ok": True, "messages": [], "has_more": False}, {}
        return 200, {"ok": False, "error": "not_in_this_walk"}, {}


def slack_handler(fake: FakeSlack) -> type[BaseHTTPRequestHandler]:
    class Handler(BaseHTTPRequestHandler):
        def do_POST(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            length = int(self.headers.get("Content-Length") or 0)
            form = {key: values[0] for key, values in urllib.parse.parse_qs(self.rfile.read(length).decode()).items()}
            answer: tuple[int, dict[str, object], dict[str, str]]
            if self.headers.get("Authorization") != f"Bearer {SLACK_TOKEN}":
                answer = (200, {"ok": False, "error": "invalid_auth"}, {})
            else:
                answer = fake.answer(self.path.rstrip("/").rsplit("/", 1)[-1], form)
            status, body, headers = answer
            data = json.dumps(body).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            for name, value in headers.items():
                self.send_header(name, value)
            self.end_headers()
            self.wfile.write(data)

        def log_message(self, *_args: object) -> None:
            pass

    return Handler


def call(base: str, path: str, token: str) -> dict[str, object]:
    req = urllib.request.Request(base + path)
    req.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(req, timeout=15) as res:
        parsed: object = json.loads(res.read() or b"null")
    assert isinstance(parsed, dict)
    return parsed


ROWS_JS = """() => [...document.querySelectorAll('#channel-directory-list > li')].map((li) => {
  const kids = [...li.children];
  const button = kids.find((kid) => kid.tagName === 'BUTTON');
  const status = kids.find((kid) => kid.tagName === 'SPAN' && !kid.classList.contains('directory-name'));
  return [kids[0].textContent, status ? status.textContent : '', button ? button.textContent : '',
          button ? button.disabled : false].join(' | ');
})"""


def row(page: Page, name: str) -> str:
    rows: list[str] = page.evaluate(ROWS_JS)
    found = [one for one in rows if one.startswith(f"{name} |")]
    return found[0] if found else f"{name} | (no row)"


def wait_row(page: Page, name: str, wanted: str) -> None:
    browser_waits.wait_until(
        page,
        f"() => ({ROWS_JS})().includes({json.dumps(f'{name} | {wanted}')})",
        f"the row {name} to read {wanted!r}",
    )


def said(page: Page) -> str:
    return str(page.evaluate("() => document.getElementById('channel-directory-add-state').textContent"))


def picker_has(page: Page, channel: str) -> bool:
    return bool(page.evaluate(
        "(id) => [...document.getElementById('discord-channel').options].some((o) => o.value === id)", channel))


def show_row(page: Page, name: str) -> None:
    """Scroll the row named `name` to the middle of the screen."""
    page.evaluate(
        """(name) => { const li = [...document.querySelectorAll('#channel-directory-list > li')]
             .find((one) => one.children[0].textContent === name);
           li.querySelector('button').scrollIntoView({block: 'center'}); }""", name)


def press(page: Page, name: str, scroll: bool = True) -> None:
    """Press the button on the row named `name`."""
    if scroll:
        show_row(page, name)
    page.locator("#channel-directory-list > li", has_text=name).locator("button").click()


def row_tops(page: Page, names: list[str]) -> list[float]:
    """Where the rows named `names` are on screen, top edges in CSS px."""
    tops: list[float] = page.evaluate(
        """(names) => names.map((name) => [...document.querySelectorAll('#channel-directory-list > li')]
             .find((one) => one.children[0].textContent === name).getBoundingClientRect().top)""", names)
    return tops


def held(before: list[float], after: list[float], what: str) -> None:
    """ui-rules R12: the rows did not move (0.5 px, the page's trace threshold)."""
    moved = max(abs(a - b) for a, b in zip(before, after))
    check(moved <= 0.5, f"{what}: the rows moved {moved:.2f} px ({before} -> {after})")


def shoot(page: Page, shots: Path | None, tag: str, state: str) -> None:
    if shots is None:
        return
    page.evaluate("() => document.getElementById('browse-channel-fields').scrollIntoView({block: 'start'})")
    page.screenshot(path=str(shots / f"{tag}-{state}.png"))


def wait_quiet(page: Page, fake: FakeSlack) -> None:
    """Let at least AFTER_LIMIT_S pass since the fake's last 429: a lower bound, never a budget."""
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    while not fake.quiet_since_limit():
        check(time.monotonic() < deadline, "the fake's rate limit never went quiet")
        page.wait_for_timeout(50)


def walk(page: Page, base: str, fake: FakeSlack, shots: Path | None, tag: str) -> None:
    watch = browser_waits.SetupWatch(page)
    reads_after_add: list[str] = []
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    page.goto(base + "/", wait_until="load")
    browser_waits.enter_main(page, watch, ready="#open-settings")
    page.clock.install()
    page.click("#open-settings")
    watch.wait_for("#close-settings", "Settings")
    if page.get_attribute("#fold-settings-channels", "aria-expanded") != "true":
        page.click("#fold-settings-channels")
    watch.wait_for("#open-browse-channels", "Browse channels")
    page.click("#open-browse-channels")
    wait_row(page, "#lead-team", "Already added |  | false")
    wait_row(page, "#ops-room", " | Add | false")
    shoot(page, shots, tag, "already-added")

    # Adding, then added: the bar's picker has it at once, from the add's own answer.
    with fake.lock:
        fake.hold_info = True
        fake.released.clear()
    page.on("request", lambda request: reads_after_add.append(request.method + " " + request.url)
            if request.method == "GET" and (request.url.endswith("/api/v1/channels")
                                            or "/api/v1/client-config" in request.url) else None)
    show_row(page, "#ops-room")
    watched = ["#ops-room", "#release-train"]
    at_rest = row_tops(page, watched)
    press(page, "#ops-room", scroll=False)
    wait_row(page, "#ops-room", " | Adding… | true")
    held(at_rest, row_tops(page, watched), "Add -> Adding…")
    shoot(page, shots, tag, "adding")
    show_row(page, "#ops-room")
    adding = row_tops(page, watched)
    with fake.lock:
        fake.hold_info = False
    fake.released.set()
    wait_row(page, "#ops-room", "Added |  | false")
    held(adding, row_tops(page, watched), "Adding… -> Added")
    check(picker_has(page, "C0WALKOPS02"), "the added channel is not in the bar's picker")
    check(said(page).startswith('Added. "#ops-room" is now in'), f"the line after an add: {said(page)!r}")
    check(reads_after_add == [], f"the list was read again instead of taken from the add's answer: {reads_after_add}")
    shoot(page, shots, tag, "added")

    # Limited once, briefly: the server waits it out once for the person, and the add lands.
    wait_quiet(page, fake)
    with fake.lock:
        before = fake.history_calls.get("C0WALKREL03", 0)
    fake.limit("C0WALKREL03", 1)
    press(page, "#release-train")
    wait_row(page, "#release-train", "Added |  | false")
    check(picker_has(page, "C0WALKREL03"), "the add that waited is not in the bar's picker")
    with fake.lock:
        checks = fake.history_calls.get("C0WALKREL03", 0) - before
    check(checks == 2, f"the add checked the channel {checks} times, not once, a wait, and once more")

    # Limited past the server's one wait: the page retries once by itself, and the add lands.
    page.clock.pause_at(int(page.evaluate("() => Date.now()")) + 1000)
    wait_quiet(page, fake)
    fake.limit("C0WALKNEW04", 2)
    press(page, "#new-room")
    wait_row(page, "#new-room", "Retrying in 1 s | Cancel | false")
    check(said(page) == '"#new-room" was not added yet: Slack is busy. Retrying in 1 s.',
          f"the line while the add waits for its retry: {said(page)!r}")
    check(not picker_has(page, "C0WALKNEW04"), "a channel waiting for its retry is in the picker")
    shoot(page, shots, tag, "retrying")
    page.clock.fast_forward(1000)
    wait_row(page, "#new-room", "Added |  | false")
    check(picker_has(page, "C0WALKNEW04"), "the retried add is not in the bar's picker")

    # Limited past the retry too (the owner's case): not added, Try again, then added.
    wait_quiet(page, fake)
    fake.limit("C0WALKBSY05", 4)
    show_row(page, "#busy-room")
    busy = ["#busy-room", "#new-room"]
    at_rest = row_tops(page, busy)
    press(page, "#busy-room", scroll=False)
    wait_row(page, "#busy-room", "Retrying in 1 s | Cancel | false")
    held(at_rest, row_tops(page, busy), "Add -> Retrying")
    wait_quiet(page, fake)
    page.clock.fast_forward(1000)
    wait_row(page, "#busy-room", "Not added | Try again | false")
    held(at_rest, row_tops(page, busy), "Retrying -> Not added")
    check(said(page) == '"#busy-room" was not added: Slack is busy right now, so it could not be checked. '
          "Try again in a moment.", f"the line after the retry was refused: {said(page)!r}")
    check(not picker_has(page, "C0WALKBSY05"), "a refused channel is in the picker")
    check("Already added" not in row(page, "#busy-room"), "a refused add says Already added")
    shoot(page, shots, tag, "not-added")
    press(page, "#busy-room")
    wait_row(page, "#busy-room", "Added |  | false")
    check(picker_has(page, "C0WALKBSY05"), "the channel added on Try again is not in the bar's picker")
    page.clock.resume()


SCROLL_ROOM_JS = """() => {
  const list = document.getElementById('channel-directory-list');
  let el = list.parentElement;
  while (el && !(el.scrollHeight > el.clientHeight && /(auto|scroll)/.test(getComputedStyle(el).overflowY))) el = el.parentElement;
  const s = el || document.scrollingElement;
  return s.scrollHeight - s.clientHeight - s.scrollTop;
}"""


def short_list(page: Page, base: str, fake: FakeSlack) -> str:
    """ui-rules R12 on a short list with little or no room to scroll: a tall desk window, Browse
    searched down to one row. The page keeps the tapped row still by scrolling back by however far
    the redraw above it moved the list; with no room left to scroll, it cannot. The row must hold
    wherever the page had the room; where it had not, the shift is measured and reported as it is."""
    watch = browser_waits.SetupWatch(page)
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.add_init_script("try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    page.goto(base + "/", wait_until="load")
    browser_waits.enter_main(page, watch, ready="#open-settings")
    page.click("#open-settings")
    watch.wait_for("#close-settings", "Settings")
    if page.get_attribute("#fold-settings-channels", "aria-expanded") != "true":
        page.click("#fold-settings-channels")
    watch.wait_for("#open-browse-channels", "Browse channels")
    page.click("#open-browse-channels")
    wait_row(page, "#ops-room", " | Add | false")
    page.fill("#channel-directory-search", "ops")
    page.press("#channel-directory-search", "Enter")
    browser_waits.wait_until(page, f"() => ({ROWS_JS})().length === 1", "Browse searched down to one row")
    show_row(page, "#ops-room")
    room = float(page.evaluate(SCROLL_ROOM_JS))
    before = row_tops(page, ["#ops-room"])
    press(page, "#ops-room", scroll=False)
    wait_row(page, "#ops-room", "Added |  | false")
    after = row_tops(page, ["#ops-room"])
    moved = abs(after[0] - before[0])
    report = (f"short list (1 row, 1280x2400): scroll room before the add {room:.1f} px; "
              f"the tapped row moved {moved:.2f} px ({before[0]:.2f} -> {after[0]:.2f})")
    # Held wherever the page had the room to scroll back; a shift larger than the room is the limit.
    check(moved <= 0.5 or room + 0.5 < moved, f"the row moved although the page had room: {report}")
    return report


def tree_commit() -> str:
    head = subprocess.run(["git", "-C", str(ROOT), "rev-parse", "HEAD"], capture_output=True, text=True)
    dirty = subprocess.run(["git", "-C", str(ROOT), "status", "--porcelain", "--", "."], capture_output=True, text=True)
    return f"{head.stdout.strip() or 'unknown'}{' (with uncommitted changes)' if dirty.stdout.strip() else ''}"


def main() -> int:
    parser = argparse.ArgumentParser(description=(__doc__ or "").split("\n", 1)[0])
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk", help="the vibe-talk build to run")
    parser.add_argument("--screenshots", type=Path, default=None, help="keep a PNG of the Browse panel in each state here")
    args = parser.parse_args()
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    print(f"channel add walk: tree {tree_commit()}, binary {args.binary}", flush=True)
    fake = FakeSlack()
    slack = ThreadingHTTPServer(("127.0.0.1", 0), slack_handler(fake))
    threading.Thread(target=slack.serve_forever, daemon=True).start()
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    try:
        with tempfile.TemporaryDirectory(prefix="channel-add-walk-") as tmp:
            work = Path(tmp)
            (work / "vibe-talk.toml").write_text(
                f'[server]\nbind = "127.0.0.1:{port}"\n'
                '[[providers]]\nkey = "slack"\nkind = "slack"\n'
                f'api_base = "http://127.0.0.1:{slack.server_address[1]}/api"\n'
                f'token = "{SLACK_TOKEN}"\nlive_poll_seconds = 0\n'
                "channel_registration = true\nchannel_discovery = true\nregistered_channels_writable = false\n"
                f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
                f'[[channels]]\nid = "{LEAD}"\nlabel = "lead team"\nwritable = false\nprovider = "slack"\n'
                f'[storage]\npath = "{work}/store.sqlite3"\n'
            )
            server_log = work / "server.log"
            with server_log.open("wb") as log:
                server = subprocess.Popen(
                    [str(args.binary), "--config", str(work / "vibe-talk.toml"), "--skip-startup-probe"],
                    cwd=work, stdout=log, stderr=subprocess.STDOUT,
                )
            try:
                browser_waits.wait_for_server(server, lambda: call(base, "/healthz", READ_TOKEN), server_log)
                with sync_playwright() as pw:
                    browser = pw.chromium.launch()
                    combos: list[tuple[int, int, Literal["dark", "light"], str]] = [
                        (412, 915, "dark", "phone-dark"), (412, 915, "light", "phone-light"),
                        (1280, 800, "light", "desk-light"), (1280, 800, "dark", "desk-dark")]
                    for width, height, scheme, tag in combos:
                        context = browser.new_context(viewport={"width": width, "height": height}, color_scheme=scheme)
                        browser_waits.hot_host_timeouts(context)
                        walk(context.new_page(), base, fake, args.screenshots, tag)
                        context.close()
                        # The next walk adds the same channels to a fresh server state.
                        call_delete_added(base)
                    context = browser.new_context(viewport={"width": 1280, "height": 2400}, color_scheme="light")
                    browser_waits.hot_host_timeouts(context)
                    print("channel add walk: " + short_list(context.new_page(), base, fake), flush=True)
                    context.close()
                    call_delete_added(base)
                    browser.close()
            finally:
                server.terminate()
                server.wait(timeout=browser_waits.HANG_BACKSTOP_MS / 1000)
    finally:
        slack.shutdown()
    print("channel add browser: phone (412x915 dark) and desk (1280x800 light) walks passed", flush=True)
    return 0


def call_delete_added(base: str) -> None:
    """Take the channels this walk added off the list again, through the real route, for the next walk."""
    for channel in CONVERSATIONS:
        if channel == LEAD:
            continue
        req = urllib.request.Request(f"{base}/api/v1/channels/{channel}", method="DELETE")
        req.add_header("Authorization", f"Bearer {WRITE_TOKEN}")
        try:
            with urllib.request.urlopen(req, timeout=15) as res:
                res.read()
        except urllib.error.HTTPError as error:
            # A channel that walk never added is not on the list.
            if error.code != 404:
                raise


if __name__ == "__main__":
    raise SystemExit(main())
