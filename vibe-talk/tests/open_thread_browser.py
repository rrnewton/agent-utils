#!/usr/bin/env python3
"""Opening a thread from a thread-only channel's composer (`#2858`).

`#2858 vibe-talk-discord-bridge-open-threads`, viewer slice. Against the REAL
server (the release binary, `--fake-discord` as its only fake, a throwaway store
and message cache in `browser_scratch`): two writable channels, a thread-only
one seeded through the test-only fake-seed route's `thread_container` flag with
two roots and a plain text one, both before any load, so the page learns what
each channel is from the served timeline and nothing else.

The walk counts what a screenshot cannot: exactly one visible title field in
the thread-only channel and none in the text one, whose send body carries no
`open_thread_title`; an empty title sends zero requests and says what is
missing; a titled send grows the served thread list by exactly one, under the
typed title, and opens that thread; a reply inside it is one send request and
exactly one served message there, beside the root. No error banner, no page
errors. Sends are counted at the page's own requests — the posting request
(`POST .../reply`), never its outcome ask (`.../reply/outcome`, which posts
nothing) — and thread counts at the served timeline, because the DOM
virtualises its cards.

`--screenshots DIR` is the ungated evidence matrix instead of the walk: phone
and desktop, light and dark, keyboard closed and open — eight stills, each the
changed composer filled (title and words) and asserted before the shutter,
never a state only posed for the camera. The keyboard is `scripts/
screenshots.py`'s validated method (`shrink_keyboard`): the field focused
first, the viewport really shrunk by 336px and reported shrunk, the focused
field inside what remains. BUILD.txt names the assets the live shell served,
not a build directory's newest guess. Condition waits only.
"""

from __future__ import annotations

import argparse
import datetime
import json
import re
import subprocess
import time
import urllib.parse
import urllib.request
from collections.abc import Callable
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import browser_scratch
import browser_waits
from documents_browser import HANG_BACKSTOP_MS, READ_TOKEN, ROOT, WRITE_TOKEN, call, check, free_port

if TYPE_CHECKING:
    from playwright.sync_api import Browser, Page, Request

FORUM = "100000000000000101"
TEXT = "100000000000000102"
ROOTS = (("9001", "Earlier thread root about caching."),
         ("9002", "Second thread root about deploys."))
TEXT_WORDS = "A plain message from the text channel."
TITLE = "A new topic from the composer"
OPENING = "The first words of the new thread, written under its title."
REPLY = "One reply inside the new thread."
# A phone keyboard's height, as scripts/screenshots.py takes it (KEYBOARD_PX).
KEYBOARD_PX = 336

Json = dict[str, object]
# One posting request the page made: its path and its JSON body.
Sent = tuple[str, Json]


class Server:
    """One throwaway real server with `--fake-discord`, both channels seeded."""

    def __init__(self, work: Path, binary: Path) -> None:
        port = free_port()
        self.base = f"http://127.0.0.1:{port}"
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "open-thread-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{FORUM}"\nlabel = "topics"\nwritable = true\n'
            f'[[channels]]\nid = "{TEXT}"\nlabel = "general"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n')
        self.log = work / "server.log"
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log.open("wb"), stderr=subprocess.STDOUT)
        browser_waits.wait_for_server(
            self.process, lambda: call(self.base, "GET", "/healthz", READ_TOKEN), self.log)
        now = int(time.time() * 1000)
        for index, (thread, words) in enumerate(ROOTS):
            self.seed(FORUM, {"author": "someone", "text": words,
                              "at_ms": now - (30 - index) * 60_000,
                              "thread_container": True, "thread_id": thread,
                              "thread_root": True, "reply_count": 0})
        self.seed(TEXT, {"author": "someone", "text": "A plain text channel message.",
                         "at_ms": now - 60_000})
        # Untagged write-token reads bring both channels into the server's copy
        # behind their dated or pending answers (`timeline` re-issues those),
        # before a page's cache-first read asks.
        for channel in (FORUM, TEXT):
            self.timeline(channel, "view=main&limit=50")

    def seed(self, channel: str, body: Json) -> None:
        call(self.base, "POST", f"/api/v1/channels/{channel}/fake-seed", WRITE_TOKEN, body)

    def timeline(self, channel: str, query: str) -> Json:
        """One untagged timeline read, consumed as the page consumes it.

        It answers the copy or pending at once and reads upstream behind it
        (`#3204 vibe-talk-no-copy-dated-answer`), so the same read is
        re-issued while it is `older_pending` or answers empty and dated
        (a cold view, whose behind read or its armed retry has not landed).
        A dated page holding rows is returned as it stands: a caller that
        needs more of them polls its own condition (`served_until`), whose
        re-reads cross the server's 45 s refresh schedule where a held
        view's refresh was dropped for it. The hang backstop (120 s, past
        that schedule) only ends the wait, on the last answer read.
        """
        deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
        while True:
            page = call(self.base, "GET", f"/api/v1/channels/{channel}/timeline?{query}", WRITE_TOKEN)
            pending = bool(page.get("older_pending")) or (
                bool(page.get("refresh_failed")) and not page.get("messages") and not page.get("threads"))
            if not pending or time.monotonic() >= deadline:
                return page
            time.sleep(0.05)

    def threads(self) -> list[Json]:
        return cast(list[Json], self.timeline(FORUM, "view=threads")["threads"])

    def contents(self, channel: str, query: str) -> list[str]:
        messages = cast(list[Json], self.timeline(channel, query)["messages"])
        return [str(message.get("content", "")) for message in messages]

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)


def until(page: Page, script: str, why: str) -> None:
    try:
        browser_waits.wait_until(page, script, why)
    except AssertionError as error:
        state = page.evaluate(
            """() => ({url: location.href,
              rows: document.querySelectorAll('#discord-log > li[data-id]').length,
              composer: document.getElementById('channel-compose-text')?.checkVisibility(),
              title: document.getElementById('channel-thread-title')?.checkVisibility(),
              view: document.getElementById('thread-select')?.value,
              state: document.getElementById('channel-compose-state')?.textContent,
              error: document.getElementById('error-wrap')?.hidden})""")
        raise AssertionError(f"{error}; the page stood at {state}") from error


def served_until(page: Page, holds: Callable[[], bool], why: str) -> None:
    """Poll a served condition, pumping the page meanwhile; the backstop only reports a hang."""
    deadline = time.monotonic() + HANG_BACKSTOP_MS / 1000
    while not holds():
        check(time.monotonic() < deadline, f"waiting for {why}: still false at the hang backstop")
        page.wait_for_timeout(50)


def title_fields(page: Page) -> int:
    """Visible thread-title fields anywhere on the page, counted, not assumed one by id."""
    return int(cast(float, page.evaluate(
        "() => [...document.querySelectorAll('#channel-thread-title, [id$=\"thread-title\"]')]"
        ".filter((field, index, all) => all.indexOf(field) === index && field.checkVisibility()).length")))


def open_channel(page: Page, server: Server, channel: str, what: str) -> None:
    """Open a channel in Main and wait until its served timeline is drawn."""
    page.goto(f"{server.base}/?c={channel}&v=main", wait_until="load")
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 1"
                " && document.getElementById('channel-compose-text').checkVisibility()"
                " && document.getElementById('thread-select').value === 'main'",
          f"{what} did not open in Main with its composer")


def new_page(browser: Browser, width: int, height: int, touch: bool,
             scheme: Literal["light", "dark", "no-preference"] = "no-preference",
             ) -> tuple[Page, list[Sent], list[str]]:
    ctx = browser.new_context(viewport={"width": width, "height": height},
                              has_touch=touch, is_mobile=touch, color_scheme=scheme,
                              device_scale_factor=2.625 if touch else 1)
    browser_waits.hot_host_timeouts(ctx)
    page = ctx.new_page()
    sent: list[Sent] = []
    errors: list[str] = []

    def record(request: Request) -> None:
        path = urllib.parse.urlsplit(request.url).path
        if request.method == "POST" and (path.endswith("/reply") or "/reply/" in path):
            sent.append((path, cast(Json, json.loads(request.post_data or "{}"))))

    page.on("request", record)
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    return page, sent, errors


def posts(sent: list[Sent], channel: str) -> list[Json]:
    """The posting requests to one channel; an outcome ask posts nothing and is not one."""
    return [body for path, body in sent if path == f"/api/v1/channels/{channel}/reply"]


def check_clean(page: Page, errors: list[str], where: str) -> None:
    check(bool(page.evaluate("() => document.getElementById('error-wrap').hidden")),
          f"{where}: the error banner stands: {page.text_content('#error-wrap')!r}")
    check(not errors, f"{where}: the page threw: {errors}")


def walk(browser: Browser, server: Server) -> None:
    page, sent, errors = new_page(browser, 412, 915, touch=True)
    # The thread list may still be the dated copy the setup's Main reads left;
    # re-reading it is what lands the seeded roots in it.
    served_until(page, lambda: len(server.threads()) == 2, "the seeded threads to be listed")
    check(len(server.threads()) == 2, f"the forum did not start with two threads: {server.threads()}")

    open_channel(page, server, FORUM, "the thread-only channel")
    until(page, "() => document.getElementById('channel-thread-title').checkVisibility()",
          "the title field never showed in the thread-only channel")
    check(title_fields(page) == 1, f"the forum shows {title_fields(page)} title fields, not one")

    # The text channel: no title field, and its send is the ordinary body.
    open_channel(page, server, TEXT, "the text channel")
    check(title_fields(page) == 0, f"the text channel shows {title_fields(page)} title fields")
    page.locator("#channel-compose-text").fill(TEXT_WORDS)
    page.locator("#channel-send").click()
    served_until(page, lambda: TEXT_WORDS in server.contents(TEXT, "view=main&limit=200"),
                 "the text send to be served")
    text_posts = posts(sent, TEXT)
    check(len(text_posts) == 1, f"the text send made {len(text_posts)} posting requests: {text_posts}")
    check("open_thread_title" not in text_posts[0],
          f"the text send body carries a thread title: {text_posts[0]}")

    # An empty title: nothing is sent, and the composer says what is missing.
    open_channel(page, server, FORUM, "the thread-only channel again")
    until(page, "() => document.getElementById('channel-thread-title').checkVisibility()",
          "the title field did not come back in the thread-only channel")
    page.locator("#channel-compose-text").fill(OPENING)
    before = len(sent)
    page.locator("#channel-send").click()
    until(page, "() => document.getElementById('channel-compose-state').textContent"
                " === 'A thread title is missing.'"
                " && document.activeElement.id === 'channel-thread-title'",
          "the empty title was not named, with the reader put in the field")
    check(len(sent) == before, f"the empty title still sent requests: {sent[before:]}")
    check(len(server.threads()) == 2, "the empty title listed a thread")

    # The titled send: the served list grows by one, under the title, and opens.
    page.locator("#channel-thread-title").fill(TITLE)
    page.locator("#channel-send").click()
    served_until(page, lambda: len(server.threads()) == 3, "the served thread list to grow by one")
    opened = [thread for thread in server.threads() if thread.get("title") == TITLE]
    check(len(opened) == 1, f"the new thread is not listed once under its title: {server.threads()}")
    thread = str(opened[0]["id"])
    forum_posts = posts(sent, FORUM)
    check(len(forum_posts) == 1 and forum_posts[0].get("open_thread_title") == TITLE,
          f"the opening was not one titled posting request: {forum_posts}")
    until(page, f"() => document.getElementById('thread-select').value === {json.dumps(f'thread:{thread}')}"
                " && document.getElementById('thread-card').checkVisibility()"
                f" && document.getElementById('discord-log').textContent.includes({json.dumps(OPENING)})",
          "the new thread did not open on its root")
    check(title_fields(page) == 0, "the title field stands inside the opened thread")

    # A reply inside it: one posting request, exactly one served message there.
    page.locator("#channel-compose-text").fill(REPLY)
    page.locator("#channel-send").click()
    query = f"view=thread&thread_id={urllib.parse.quote(thread, safe='')}&limit=50"
    served_until(page, lambda: REPLY in server.contents(FORUM, query),
                 "the reply to be served in the new thread")
    check(server.contents(FORUM, query) == [OPENING, REPLY],
          f"the thread holds {server.contents(FORUM, query)}, not its root and one reply")
    forum_posts = posts(sent, FORUM)
    check(len(forum_posts) == 2, f"opening and reply made {len(forum_posts)} posting requests")
    check(forum_posts[1].get("thread_id") == thread and "open_thread_title" not in forum_posts[1],
          f"the reply was not addressed inside the thread alone: {forum_posts[1]}")
    check(len(server.threads()) == 3, "the reply listed another thread")
    check_clean(page, errors, "the walk")
    page.context.close()
    print("open thread: one title field in the forum and none in text, the text body untitled, "
          "an empty title sent nothing and said so, the titled send listed and opened one "
          "thread, and one reply landed inside it")


def shrink_keyboard(page: Page, width: int, focus: str) -> None:
    """scripts/screenshots.py's validated keyboard: focus first, shrink for real, field inside."""
    page.locator(focus).click()
    until(page, f"() => document.activeElement === document.querySelector({json.dumps(focus)})",
          f"{focus} did not take the focus")
    height = "() => (window.visualViewport ? window.visualViewport.height : window.innerHeight)"
    closed = int(cast(float, page.evaluate(height)))
    shrunk = closed - KEYBOARD_PX
    page.set_viewport_size({"width": width, "height": shrunk})
    until(page, f"() => (window.visualViewport ? window.visualViewport.height : window.innerHeight) === {shrunk}",
          "the viewport did not report the keyboard's shrink")
    check(int(cast(float, page.evaluate(height))) == shrunk and shrunk != closed,
          f"the keyboard-open height is not {closed} minus {KEYBOARD_PX}")
    # What a real keyboard does next: the browser scrolls the focused field into what remains.
    page.evaluate("() => document.activeElement.scrollIntoView({block: 'nearest'})")
    page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")
    if not page.evaluate(f"() => document.activeElement === document.querySelector({json.dumps(focus)})"):
        page.locator(focus).click()
    until(page, f"() => document.activeElement === document.querySelector({json.dumps(focus)})",
          f"{focus} did not hold the focus after the shrink")
    rect = cast(dict[str, float], page.evaluate(
        f"() => {{ const r = document.querySelector({json.dumps(focus)}).getBoundingClientRect();"
        " return {top: r.top, bottom: r.bottom}; }"))
    check(rect["top"] >= -1 and rect["bottom"] <= shrunk + 1,
          f"the focused field ({rect}) is outside the shrunk viewport (0..{shrunk})")


def stills(browser: Browser, server: Server, folder: Path) -> None:
    folder.mkdir(parents=True, exist_ok=True)
    names: list[str] = []
    for regime, width, height, touch in (("phone", 412, 915, True), ("desktop", 1280, 800, False)):
        for scheme in ("light", "dark"):
            page, _sent, errors = new_page(browser, width, height, touch, scheme)
            open_channel(page, server, FORUM, f"the thread-only channel ({regime} {scheme})")
            until(page, f"() => document.documentElement.getAttribute('data-theme') === {json.dumps(scheme)}"
                        " && document.getElementById('channel-thread-title').checkVisibility()",
                  f"the {scheme} forum with its title field never stood")
            page.locator("#channel-thread-title").fill(TITLE)
            page.locator("#channel-compose-text").fill(OPENING)
            for keyboard in ("keyboard-closed", "keyboard-open"):
                if keyboard == "keyboard-open":
                    shrink_keyboard(page, width, "#channel-compose-text")
                check(title_fields(page) == 1,
                      f"{regime} {scheme} {keyboard}: {title_fields(page)} title fields")
                state = cast(dict[str, object], page.evaluate(
                    """() => { const title = document.getElementById('channel-thread-title');
                      const r = title.getBoundingClientRect();
                      return {title: title.value, top: r.top, bottom: r.bottom,
                        words: document.getElementById('channel-compose-text').value,
                        send: document.getElementById('channel-send').checkVisibility(),
                        height: window.visualViewport ? window.visualViewport.height : window.innerHeight}; }"""))
                check(state["title"] == TITLE and state["words"] == OPENING and state["send"] is True,
                      f"{regime} {scheme} {keyboard}: the changed composer is not filled: {state}")
                check(cast(float, state["top"]) >= -1
                      and cast(float, state["bottom"]) <= cast(float, state["height"]) + 1,
                      f"{regime} {scheme} {keyboard}: the title field is off screen: {state}")
                check_clean(page, errors, f"{regime} {scheme} {keyboard}")
                name = f"open-thread-{regime}-{scheme}-{keyboard}.png"
                page.screenshot(path=str(folder / name))
                names.append(name)
            page.context.close()
    write_build_stamp(server, folder)
    check(len(names) == 8, f"{len(names)} stills, not eight")
    print(f"open_thread_browser: {len(names)} stills in {folder}")
    for name in names:
        print(f"  {name}")


def write_build_stamp(server: Server, folder: Path) -> None:
    """BUILD.txt from what the live shell served, plus the checkout it was built from."""
    with urllib.request.urlopen(f"{server.base}/", timeout=HANG_BACKSTOP_MS / 1000) as answer:
        shell = answer.read().decode("utf-8", "replace")
    assets = sorted(set(re.findall(r"/assets/voice\.[0-9a-f]+\.(?:js|css)", shell)))
    script = [asset for asset in assets if asset.endswith(".js")]
    check(len(script) == 1 and len(assets) == 2, f"the served shell names {assets}, not one voice js and css")
    page_build = script[0].split(".")[1]

    def git(*argv: str) -> str:
        return subprocess.run(["git", "-C", str(ROOT.parent), *argv],
                              capture_output=True, text=True).stdout.strip() or "unknown"

    (folder / "BUILD.txt").write_text(
        f"commit {git('rev-parse', 'HEAD')}\n"
        f"commit-date {git('log', '-1', '--format=%cI', 'HEAD')}\n"
        f"captured {datetime.datetime.now(datetime.timezone.utc).isoformat()}\n"
        f"working-tree {'dirty' if git('status', '--porcelain') != 'unknown' else 'clean'}\n"
        f"page-build {page_build}\n"
        + "".join(f"asset {asset}\n" for asset in assets),
        encoding="utf-8")


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--screenshots", type=Path, default=None,
                        help="write the eight-still evidence matrix and BUILD.txt here, "
                             "instead of running the counted walk")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    args = parser.parse_args()
    args.binary = args.binary.absolute()  # the server runs in its scratch directory
    if not args.binary.exists():
        raise SystemExit(f"no server binary at {args.binary}: cargo build --release first")
    from playwright.sync_api import sync_playwright
    with browser_scratch.run_scratch("open-thread-") as work:
        server = Server(work, args.binary)
        try:
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                if args.screenshots is not None:
                    stills(browser, server, args.screenshots)
                else:
                    walk(browser, server)
                browser.close()
        finally:
            server.close()
    print("open_thread_browser: PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
