#!/usr/bin/env python3
"""Mention completion in real Chromium: typing @ offers people, and a pick really notifies.

`#2859 vibe-talk-composer-at-autocomplete`. The channel box offers the people who may be
mentioned while an `@` token is being typed; a pick writes `@Name` and the send carries the
real `<@id>` mention, which the sent row draws as the named profile link. A person only
mentioned, never heard from, is offered from the server's cache read (`#2870`)
and sends as exactly one real mention; with that read unavailable the held
authors stand alone, an unpicked `@Name`
goes as typed, Escape closes only the popup, and the pick survives a reload in its draft.
The popup stands in the top layer: opening and closing it moves the row being read by
nothing, at phone and desk widths.

Waits are on drawn or server-recorded state, never on elapsed time:
the box clears when a send is queued, not when its post lands, so a
wire assertion first waits for the fake server to record that post.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, cast

import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import TOKEN, Json, check, handler_for, said
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Page

STATE_S = 30.0
ADA_ID = "U0ADA0001"
BO_ID = "U0BO00002"
CY_ID = "U0CY00003"
PROFILE = f"https://acme.slack.com/team/{ADA_ID}"
LINK_ATTRS = 'target="_blank" rel="noopener noreferrer nofollow"'


def rendered(text: str) -> str:
    """The fake server's rendering of a post: picked mentions as their named links."""
    html = (
        text.replace(
            f"<@{ADA_ID}>",
            f'<a class="mention" href="{PROFILE}" {LINK_ATTRS}>@Ada Lovelace</a>',
        )
        .replace(f"<@{BO_ID}>", '<span class="mention">@Bo</span>')
        .replace(f"<@{CY_ID}>", f'<a class="mention" href="https://acme.slack.com/team/{CY_ID}" {LINK_ATTRS}>@Cy</a>')
    )
    return f"<p>{html}</p>"


class MentionCompleteApi(fixture.FakeApi):
    """Ada and Bo have spoken; Cy was only mentioned in Ada's words. Posts are kept."""

    def __init__(self) -> None:
        super().__init__()
        ada = said(0, f"ask <@{CY_ID}> about the rollout", "human")
        ada.update({"author": "Ada Lovelace", "author_id": ADA_ID, "author_is_bot": False,
                    "content_html": rendered(str(ada["content"]))})
        bo = said(1, "the rollout is green", "coder")
        bo.update({"author": "Bo", "author_id": BO_ID, "author_is_bot": True})
        third = said(2, "Third message, so the first row has neighbours.", "coder")
        third.update({"author": "Bo", "author_id": BO_ID, "author_is_bot": True})
        self.messages = [ada, bo, third]
        self.threads = []
        self.bodies: list[Json] = []
        self.people_available = True
        self.people_reads = 0

    def extra_get(self, path: str, query: dict[str, list[str]]) -> tuple[int, Json] | None:
        del query
        if path.endswith("/mention-people"):
            self.people_reads += 1
            if not self.people_available:
                return 404, {"error": "not_found", "detail": "an older server"}
            at = int(fixture.EPOCH.timestamp() * 1000)
            return 200, {"available": True, "people": [
                {"id": BO_ID, "name": "Bo", "bot": True, "last_active_ms": at + 120_000},
                {"id": ADA_ID, "name": "Ada Lovelace", "bot": False, "last_active_ms": at},
                {"id": CY_ID, "name": "Cy", "bot": False, "last_active_ms": at},
            ]}
        return None

    def post(self, path: str, body: Json) -> tuple[int, Json]:
        if path.endswith("/reply"):
            with self.lock:
                self.bodies.append(body)
                posted = said(100 + len(self.bodies), str(body.get("text", "")), "me",
                              str(body["reply_to"]) if body.get("reply_to") else None)
                posted["content_html"] = rendered(str(posted["content"]))
                self.messages.append(posted)
                return 200, {"posted": posted, "parts": [posted]}
        return super().post(path, body)

    def posted_texts(self) -> list[str]:
        with self.lock:
            return [str(body.get("text", "")) for body in self.bodies]


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    return parser.parse_args()


def until(page: Page, script: str, what: str) -> None:
    deadline = time.monotonic() + STATE_S
    while time.monotonic() < deadline and not page.evaluate(script):
        page.wait_for_timeout(25)
    check(bool(page.evaluate(script)), what)


def until_posted(page: Page, api: MentionCompleteApi, count: int, what: str) -> None:
    deadline = time.monotonic() + STATE_S
    while time.monotonic() < deadline and len(api.posted_texts()) < count:
        page.wait_for_timeout(25)
    check(len(api.posted_texts()) >= count, f"{what}: posted {api.posted_texts()}")


POPUP_OPEN = "() => { const p = document.getElementById('mention-popup'); return p && !p.hidden && p.children.length > 0; }"
POPUP_SHUT = "() => { const p = document.getElementById('mention-popup'); return !p || p.hidden; }"


def row_names(page: Page) -> list[str]:
    return cast(
        "list[str]",
        page.evaluate(
            "() => [...document.getElementById('mention-popup').children]"
            ".map((row) => row.children[0].textContent)"
        ),
    )


def open_main(page: Page) -> None:
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 3",
          "the channel did not open with its three messages")


def walk(page: Page, api: MentionCompleteApi, label: str, touch: bool) -> str:
    box = page.locator("#channel-compose-text")
    before = page.evaluate("""() => {
      const row = document.querySelector('#discord-log > li[data-id="200"]');
      return { top: row.getBoundingClientRect().top,
               scroll: document.getElementById('scroll-area').scrollTop };
    }""")
    box.click()
    page.keyboard.type("hi @")
    until(page, "() => document.getElementById('mention-popup').children.length === 3",
          f"{label}: the cache's silent person never joined the popup")
    check(row_names(page) == ["Bo", "Ada Lovelace", "Cy"],
          f"{label}: rows are {row_names(page)}, not Bo, Ada Lovelace, Cy")
    heights = page.evaluate(
        "() => [...document.getElementById('mention-popup').children]"
        ".map((row) => row.getBoundingClientRect().height)")
    check(all(height >= 48 for height in heights),
          f"{label}: a row is under the 48px touch floor: {heights}")
    placed = page.evaluate("""() => {
      const popup = document.getElementById('mention-popup').getBoundingClientRect();
      const box = document.getElementById('channel-compose-text').getBoundingClientRect();
      return { left: popup.left, right: popup.right, bottom: popup.bottom,
               width: popup.width, boxTop: box.top, boxWidth: box.width };
    }""")
    if touch:
        view = page.evaluate("() => document.documentElement.clientWidth")
        check(placed["left"] >= 15 and placed["right"] <= view - 15,
              f"{label}: the phone popup leaves its 16px margins: {placed} in {view}")
    else:
        check(abs(placed["width"] - placed["boxWidth"]) <= 1,
              f"{label}: the desk popup is not the box's width: {placed}")
    check(placed["bottom"] <= placed["boxTop"] + 1,
          f"{label}: the popup covers the box it completes in: {placed}")

    page.keyboard.type("a")
    until(page, "() => document.getElementById('mention-popup').children.length === 1",
          f"{label}: the rows did not narrow to one match")
    check(row_names(page) == ["Ada Lovelace"], f"{label}: the one row is not Ada Lovelace")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value === 'hi @Ada Lovelace '",
          f"{label}: the pick did not write @Name")
    check(api.posted_texts() == [], f"{label}: the pick's Enter sent the message")
    until(page, POPUP_SHUT, f"{label}: the popup stayed open after the pick")
    after = page.evaluate("""() => {
      const row = document.querySelector('#discord-log > li[data-id="200"]');
      return { top: row.getBoundingClientRect().top,
               scroll: document.getElementById('scroll-area').scrollTop };
    }""")
    check(abs(after["top"] - before["top"]) <= 0.5 and after["scroll"] == before["scroll"],
          f"{label}: the popup moved the row being read: {before} -> {after}")

    page.keyboard.press("Enter")
    until(page, f"() => document.querySelector('#discord-log a.mention[href=\"{PROFILE}\"]') !== null",
          f"{label}: the sent mention did not draw as a link")
    until_posted(page, api, 1, f"{label}: the picked send never landed")
    check(api.posted_texts() == [f"hi <@{ADA_ID}>"],
          f"{label}: the wire carried {api.posted_texts()}, not the real mention")
    mention = page.locator(f'#discord-log a.mention[href="{PROFILE}"]').last
    check(mention.get_attribute("href") == PROFILE,
          f"{label}: mention href is {mention.get_attribute('href')}, not {PROFILE}")
    check((mention.text_content() or "").strip() == "@Ada Lovelace",
          f"{label}: mention label is {mention.text_content()!r}")

    # Cy was only mentioned, never heard from (`#2870`): offered from the
    # server's cache, picked, and sent as exactly one real mention whose
    # drawn row is the named link. An unpicked @Name still goes as typed.
    box.click()
    page.keyboard.type("hi @Cy")
    until(page, POPUP_OPEN, f"{label}: a silent person was not offered")
    check(row_names(page) == ["Cy"], f"{label}: silent rows are {row_names(page)}")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value === 'hi @Cy '",
          f"{label}: the silent pick did not write @Name")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value === ''",
          f"{label}: the silent send did not clear the box")
    until_posted(page, api, 2, f"{label}: the silent send never landed")
    check(api.posted_texts()[-1] == f"hi <@{CY_ID}>",
          f"{label}: the wire carried {api.posted_texts()}, not one real mention")
    check(api.posted_texts()[-1].count(f"<@{CY_ID}>") == 1, f"{label}: not exactly one mention")
    until(page, "() => [...document.querySelectorAll('#discord-log a.mention')]"
          ".some((a) => a.textContent.trim() === '@Cy')",
          f"{label}: the silent mention did not draw as its named link")
    box.click()
    page.keyboard.type("hi @Nobody")
    until(page, POPUP_SHUT, f"{label}: an unknown person was offered")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value === ''",
          f"{label}: the unpicked send did not clear the box")
    until_posted(page, api, 3, f"{label}: the unpicked send never landed")
    check(api.posted_texts()[-1] == "hi @Nobody",
          f"{label}: an unpicked name was rewritten: {api.posted_texts()}")

    # Escape closes only the popup, and the pick survives a reload in its draft.
    box.click()
    page.keyboard.type("@b")
    until(page, POPUP_OPEN, f"{label}: the popup did not reopen on @b")
    page.keyboard.press("Escape")
    until(page, POPUP_SHUT, f"{label}: Escape did not close the popup")
    check(page.evaluate("() => document.getElementById('channel-compose-text').value") == "@b",
          f"{label}: Escape changed the words")
    check(page.evaluate("() => document.activeElement.id") == "channel-compose-text",
          f"{label}: Escape took the reader out of the box")
    page.reload(wait_until="load")
    browser_waits.sign_in_if_asked(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    until(page, "() => document.getElementById('channel-compose-text').value === '@b'",
          f"{label}: the draft did not survive the reload")
    box.click()
    page.keyboard.press("End")
    until(page, POPUP_OPEN, f"{label}: the popup did not reopen in the restored draft")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value === '@Bo '",
          f"{label}: the restored draft's pick did not write @Name")
    page.keyboard.press("Enter")
    until(page, "() => document.getElementById('channel-compose-text').value === ''",
          f"{label}: the restored send did not clear the box")
    until_posted(page, api, 4, f"{label}: the restored send never landed")
    check(api.posted_texts()[-1] == f"<@{BO_ID}>",
          f"{label}: the restored draft lost its pick: {api.posted_texts()}")
    return "popup ranks and narrows, Enter picks without sending, the wire carries <@id> and draws the named link, unpicked words go as typed, Escape stays in the box, and the pick survives a reload"


def run(chromium: object, args: argparse.Namespace, label: str, width: int, height: int, touch: bool,
        available: bool = True) -> str:
    api = MentionCompleteApi()
    api.people_available = available
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-mention-complete-") as profile:
            context = chromium.launch_persistent_context(  # type: ignore[attr-defined]
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme="dark",
                device_scale_factor=2.625 if touch else 1, is_mobile=touch, has_touch=touch)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            open_main(page)
            if available:
                note = walk(page, api, label, touch)
            else:
                # The read unavailable (an older server's 404): held authors
                # exactly as #2859 delivered, the same rows and counts.
                box = page.locator("#channel-compose-text")
                box.click()
                page.keyboard.type("hi @")
                until(page, POPUP_OPEN, f"{label}: held authors were not offered")
                until(page, "() => document.getElementById('mention-popup').children.length === 2",
                      f"{label}: held rows changed count")
                check(row_names(page) == ["Bo", "Ada Lovelace"],
                      f"{label}: unavailable rows are {row_names(page)}")
                check(api.people_reads >= 1, f"{label}: the read was never asked")
                page.keyboard.type("Cy")
                until(page, POPUP_SHUT, f"{label}: a silent person appeared without the read")
                note = "unavailable read keeps the held authors exactly"
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{label} {width}x{height}: {note}"
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        report.append(run(playwright.chromium, args, "phone", 412, 915, True))
        report.append(run(playwright.chromium, args, "desk", 1280, 800, False))
        report.append(run(playwright.chromium, args, "unavailable", 412, 915, True, available=False))
    for line in report:
        print(line)
    print("mention_complete_browser: PASSED")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
