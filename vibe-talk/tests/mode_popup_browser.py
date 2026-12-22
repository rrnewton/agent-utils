#!/usr/bin/env python3
"""The mode popup in a real browser (`#3359 vibe-talk-mode-popup`).

The owner's priority-0 ask, measured rather than assumed, on a phone
(412x915, touch) and a desk (1280x800) in light and dark, plus a short
1280x320 window and the screenshot harness's own settle over Discuss:

  pressing the lower-right button opens a vertical, checked list above
  it and changes nothing at all — no pane, no word, no request — until
  a row is chosen; every row is at least 44px tall; Shell stands
  disabled with no backend behind it, and a read-scope page doesn't
  see the row;
  a tap outside, a second press, Escape, Back and Tab each put the list
  away leaving the mode alone, Space on a row chooses it, and the list
  has no timer on it;
  a short window caps the panel and scrolls it instead of clipping the
  top rows, with Home, End and the wrapping arrows landing in sight;
  an open day is a level of its own, so Back, Escape and the place key find
  the index first, and Transcripts over the thread list is painted over the
  cards rather than merely unhidden behind them;
  `scripts/screenshots.py`'s settle puts the Fetch menu
  away in Documents and the popup away over Discuss, which stays up;
  Transcripts is entered and left through the popup, Ctrl+7 goes there
  too, the other view chords still land (a chord with the list open
  dismisses it first), and `?v=docs` still opens Documents.

The fixture is the Transcripts walk's own, so the day Transcripts opens
is a real one. Pass --screenshots DIR to keep a PNG of each stage, with
BUILD.txt naming the commit and page build they show.
"""

from __future__ import annotations

import argparse
import hashlib
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from collections.abc import Callable
from typing import TYPE_CHECKING, TypedDict, cast
from urllib.parse import parse_qs, unquote, urlsplit

import bookmark_browser as fixture
import browser_waits
import page_sources
import transcripts_browser as traces
from bookmark_browser import TOKEN, Json, check, handler_for
from transcripts_browser import LOADED, TranscriptApi

if TYPE_CHECKING:
    from playwright.sync_api import Page


class ModeApi(TranscriptApi):
    """The Transcripts walk's channel and day, at a scope the walk names."""

    scope = "write"

    def client_config(self) -> Json:
        return {**super().client_config(), "token_scope": self.scope}


def serve(api: ModeApi, web_root: Path) -> tuple[ThreadingHTTPServer, threading.Thread, str]:
    base = handler_for(api, web_root)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802
            parts = urlsplit(self.path)
            path = unquote(parts.path)
            if self.headers.get("Authorization") != f"Bearer {TOKEN}":
                super().do_GET()
                return
            if path == "/api/v1/transcripts":
                self.json(200, api.transcripts())
                return
            if path.startswith("/api/v1/transcripts/"):
                self.json(200, api.transcript_day(parse_qs(parts.query)))
                return
            if path == "/api/v1/documents":
                self.json(200, {"documents": [], "total": 0, "revision": 1})
                return
            super().do_GET()

    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread, f"http://127.0.0.1:{server.server_port}/"


class Box(TypedDict):
    left: float
    right: float
    top: float
    bottom: float
    width: float
    height: float


class Popup(Box):
    scrollTop: float
    scrollHeight: float
    clientHeight: float


class Row(Box):
    view: str | None
    checked: str | None
    disabled: str | None
    text: str


class Viewport(TypedDict):
    width: float
    height: float


class State(TypedDict):
    mode: str | None
    word: str
    expanded: str | None
    pane: str | None
    transcripts: bool
    viewport: Viewport
    popup: Popup | None
    channel: Box
    discuss: bool
    fetchMenu: bool
    layout: str | None
    picker: str
    day: bool
    shown: dict[str, bool]
    history: dict[str, object] | None
    button: Box
    rows: list[Row]
    focus: str | None


STATE_JS = """() => {
  const box = (el) => { const r = el.getBoundingClientRect();
    return {left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height}; };
  const button = document.getElementById('view-switch');
  const popup = document.getElementById('mode-popup');
  return {
    mode: button.getAttribute('data-mode'),
    word: document.getElementById('view-switch-label').textContent,
    expanded: button.getAttribute('aria-expanded'),
    pane: ['pane-voice', 'pane-discord', 'pane-docs'].find((id) => !document.getElementById(id).hidden) || null,
    transcripts: !document.getElementById('transcripts-view').hidden,
    viewport: {width: window.innerWidth, height: window.innerHeight},
    popup: popup.hidden ? null : {...box(popup),
      scrollTop: popup.scrollTop, scrollHeight: popup.scrollHeight, clientHeight: popup.clientHeight},
    channel: box(document.getElementById('discord-channel')),
    discuss: !document.getElementById('discuss-panel').hidden,
    layout: document.getElementById('screen-main').getAttribute('data-columns'),
    picker: document.getElementById('thread-select').value,
    day: !document.getElementById('transcripts-day').hidden,
    // Painted, not merely unhidden: the thread list keeps the left column
    // laid out behind it with `visibility: hidden`, so `hidden` alone would
    // call an invisible Transcripts open.
    shown: Object.fromEntries(['transcripts-view', 'side-column', 'scroll-area'].map((id) =>
      [id, document.getElementById(id).checkVisibility({checkVisibilityCSS: true})])),
    history: (history.state && history.state.vibeTalkBack) || null,
    fetchMenu: !document.getElementById('docs-fetch-menu').hidden,
    button: box(button),
    rows: [...popup.children].map((row) => ({
      view: row.getAttribute('data-view'), checked: row.getAttribute('aria-checked'),
      disabled: row.getAttribute('aria-disabled'), text: row.textContent, ...box(row),
    })),
    focus: document.activeElement ? (document.activeElement.id
      || document.activeElement.getAttribute('data-view') || document.activeElement.tagName) : null,
  };
}"""


class Walk:
    def __init__(self, page: Page, label: str, shots: Path | None, touch: bool) -> None:
        self.page, self.label, self.shots, self.touch = page, label, shots, touch
        self.requests: list[str] = []
        page.on("request", lambda request: self.requests.append(request.url))

    def check(self, condition: bool, why: str) -> None:
        check(condition, f"{self.label}: {why}")

    def state(self) -> State:
        found: State = self.page.evaluate(STATE_JS)
        return found

    def popup(self, state: State) -> Popup:
        popup = state["popup"]
        self.check(popup is not None, f"the popup isn't standing: {state}")
        assert popup is not None
        return popup

    def shot(self, name: str) -> None:
        if self.shots is not None:
            self.page.screenshot(path=str(self.shots / f"{self.label}-{name}.png"))

    def settled(self) -> None:
        self.page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")

    def until(self, script: str, why: str) -> None:
        # The hang backstop, never a budget (`browser_waits`, owner rule 346).
        try:
            browser_waits.wait_until(self.page, script, why)
        except AssertionError as error:
            self.check(False, str(error))

    def tap_box(self, box: Box) -> None:
        """A thumb or mouse at a box's centre: Playwright won't tap a disabled row."""
        x, y = (box["left"] + box["right"]) / 2, (box["top"] + box["bottom"]) / 2
        if self.touch:
            self.page.touchscreen.tap(x, y)
        else:
            self.page.mouse.click(x, y)
        self.settled()

    def press(self, selector: str) -> None:
        if self.touch:
            self.page.tap(selector)
        else:
            browser_waits.click_when_clear(self.page, selector)
        self.settled()

    def open_popup(self) -> State:
        self.press("#view-switch")
        self.until("() => !document.getElementById('mode-popup').hidden", "the button opened no popup")
        return self.state()

    def open_channel(self) -> None:
        browser_waits.sign_in(self.page, TOKEN, browser_waits.SetupWatch(self.page), ready="#search-toggle")
        self.until(f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {LOADED}",
                   "the channel did not open with its messages")
        self.settled()


def walk_through(walk: Walk, url: str) -> None:
    page = walk.page
    walk.open_channel()
    before = walk.state()
    walk.check(before["mode"] == "discord" and before["word"] == "Channel", f"the premise: {before}")
    widths = {"Channel": before["button"]["width"]}
    channel_width = before["channel"]["width"]

    # The press itself: a checked list above the button, and nothing else at all.
    requests = len(walk.requests)
    now = walk.open_popup()
    page.wait_for_timeout(400)
    now = walk.state()
    walk.check(now["pane"] == before["pane"] and now["mode"] == "discord" and now["word"] == "Channel",
               f"pressing the button changed the mode before a choice: {now}")
    walk.check(len(walk.requests) == requests,
               f"opening the popup asked the server for {walk.requests[requests:]}")
    walk.check(now["expanded"] == "true", f"the button does not say its list is up: {now}")
    rows = now["rows"]
    walk.check([row["view"] for row in rows] == ["voice", "discord", "docs", "transcripts", "shell"],
               f"the list is not the modes in order: {rows}")
    walk.check([row["view"] for row in rows if row["checked"] == "true"] == ["discord"],
               f"exactly the current mode should be checked: {rows}")
    walk.check(rows[1]["text"].startswith("✓"), f"the checked row carries no check: {rows[1]}")
    walk.check(all(row["height"] >= 44 for row in rows),
               f"a mode row is under 44px: {[row['height'] for row in rows]}")
    walk.check(all(rows[i]["top"] < rows[i + 1]["top"] and rows[i]["bottom"] <= rows[i + 1]["top"] + 1
                   for i in range(len(rows) - 1)),
               f"the modes are not one vertical list: {rows}")
    popup, button = walk.popup(now), now["button"]
    walk.check(popup["bottom"] <= button["top"] + 1, f"the popup does not stand above the button: {popup} over {button}")
    walk.check(abs(popup["right"] - button["right"]) <= 16, f"the popup is not at the button's edge: {popup} over {button}")
    walk.check(popup["left"] >= 0 and popup["top"] >= 0, f"the popup runs off the screen: {popup}")
    walk.check(now["focus"] == "discord", f"the popup did not open on the current mode: {now['focus']}")
    shell = rows[4]
    walk.check(shell["disabled"] == "true" and "Not available yet" in shell["text"],
               f"Shell does not stand disabled saying why: {shell}")
    walk.shot("1-popup-channel")
    # By coordinates: Playwright won't tap a disabled element, and a thumb can. The
    # tap focuses Shell, and the keys have to work from there: up to the last
    # choosable row, and Enter on Shell itself chooses nothing.
    walk.tap_box(shell)
    now = walk.state()
    walk.check(now["mode"] == "discord" and now["popup"] is not None and now["focus"] == "shell",
               f"the disabled Shell row went somewhere, dismissed the list, or took no focus: {now}")
    page.keyboard.press("Enter")
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is not None and now["mode"] == "discord",
               f"Enter on Shell chose or dismissed something: {now}")
    page.keyboard.press("ArrowUp")
    walk.check(walk.state()["focus"] == "transcripts", "an arrow on Shell died")
    page.keyboard.press("End")
    walk.check(walk.state()["focus"] == "transcripts", "End didn't hold the last choosable row")
    # No timer: the list stands while the reader decides.
    page.wait_for_timeout(1_200)
    walk.check(walk.state()["popup"] is not None, "the popup vanished on a timer")

    # Every dismissal leaves the mode alone: outside, a second press, Escape, Back.
    if walk.touch:
        page.touchscreen.tap(40, 180)
    else:
        page.mouse.click(40, 180)
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None and now["mode"] == "discord", f"a tap outside left {now}")
    walk.open_popup()
    walk.press("#view-switch")
    now = walk.state()
    walk.check(now["popup"] is None and now["expanded"] == "false", f"a second press left {now}")
    walk.open_popup()
    page.keyboard.press("Escape")
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None and now["mode"] == "discord" and now["focus"] == "view-switch",
               f"Escape left {now}, or didn't give the focus back to the button")
    walk.open_popup()
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('mode-popup').hidden", "Back did not close the popup")
    walk.check(walk.state()["mode"] == "discord", "Back changed the mode instead of closing the list")
    # Tab leaves the menu for real, from the disabled row a tap landed on as much as
    # from a choosable one: it closes choosing nothing, and the browser's own Tab
    # moves on from the button the menu stood on. Where an ordinary Tab from the
    # button lands is measured first, in this same browser at this same size —
    # the speaker on a phone, the read speed on a desk — because "neither a row
    # nor the button" would also pass the body, which is the focus dropped rather
    # than moved. Space on a row chooses it, as Enter does.
    page.evaluate("() => document.getElementById('view-switch').focus()")
    page.keyboard.press("Tab")
    walk.settled()
    onward = walk.state()["focus"]
    walk.check(onward not in (None, "BODY", "HTML", "view-switch",
                              "voice", "discord", "docs", "transcripts", "shell"),
               f"fixture: an ordinary Tab from the button landed on {onward}")
    now = walk.open_popup()
    walk.tap_box(now["rows"][4])
    walk.check(walk.state()["focus"] == "shell", "fixture: the tap didn't focus Shell for Tab")
    page.keyboard.press("Tab")
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None and now["mode"] == "discord",
               f"Tab left {now}, or changed the mode")
    walk.check(now["focus"] == onward,
               f"Tab from the menu landed on {now['focus']}, not where the browser's own Tab "
               f"from the button lands ({onward})")
    walk.open_popup()
    page.keyboard.press("ArrowUp")
    walk.check(walk.state()["focus"] == "voice", "the arrow didn't land on Voice for Space")
    page.keyboard.press("Space")
    walk.until("() => !document.getElementById('pane-voice').hidden",
               "Space on a row did not choose it")
    now = walk.state()
    walk.check(now["mode"] == "voice" and now["popup"] is None, f"Space left {now}")
    widths["Voice"] = now["button"]["width"]
    # A chord that chooses nowhere new, and one with no binding at all: both dismiss
    # the list in the capture phase, and neither may drop the focus on the body.
    walk.open_popup()
    page.keyboard.press("Control+0")
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None and now["mode"] == "voice" and now["focus"] == "view-switch",
               f"Ctrl+0 on Voice left {now}")
    walk.open_popup()
    page.keyboard.press("Control+6")
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None and now["mode"] == "voice" and now["focus"] == "view-switch",
               f"the unbound Ctrl+6 left {now}")
    browser_waits.choose_mode(page, "discord", touch=walk.touch)
    walk.until("() => !document.getElementById('pane-discord').hidden",
               "choosing the channel back didn't land")

    # Transcripts through the popup, and out again: Channel means the channel.
    browser_waits.choose_mode(page, "transcripts", touch=walk.touch)
    walk.until("() => !document.getElementById('transcripts-view').hidden "
               "&& document.querySelectorAll('#transcripts-log .transcript-chunk, #transcripts-list > *').length > 0",
               "the popup did not open a real Transcripts view")
    now = walk.state()
    walk.check(now["mode"] == "transcripts" and now["word"] == "Transcripts" and now["popup"] is None,
               f"entering Transcripts left {now}")
    widths["Transcripts"] = now["button"]["width"]
    walk.check(abs(now["channel"]["width"] - channel_width) <= 1,
               f"Transcripts squeezed the channel name: {channel_width} to {now['channel']['width']}")
    # An open day is one level more, as each open document is: Back, Escape and
    # the place key each find the index first, and only the next one leaves
    # Transcripts. The history entry itself says so, not just what's painted.
    def open_day() -> None:
        walk.press("#transcripts-list .transcript-row")
        walk.until("() => !document.getElementById('transcripts-day').hidden "
                   "&& document.querySelectorAll('#transcripts-log .transcript-chunk').length > 0 "
                   "&& history.state?.vibeTalkBack?.tag === 'transcript-day'",
                   "the day didn't open as a history level of its own")

    def at_index(why: str) -> None:
        walk.until("() => document.getElementById('transcripts-day').hidden "
                   "&& history.state?.vibeTalkBack?.tag === 'transcripts'", why)
        now = walk.state()
        walk.check(now["transcripts"] and not now["day"] and now["mode"] == "transcripts",
                   f"{why}: {now}")

    open_day()
    walk.shot("2-transcript-day")
    page.evaluate("() => history.back()")
    at_index("Back from a day skipped the index")
    open_day()
    page.keyboard.press("Escape")
    at_index("Escape from a day skipped the index")
    open_day()
    page.keyboard.press("Control+BracketLeft")
    at_index("the place key from a day skipped the index")
    # Back from Transcripts is its own level, before the channel under it.
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('transcripts-view').hidden",
               "Back didn't leave Transcripts")
    now = walk.state()
    walk.check(now["mode"] == "discord" and now["pane"] == "pane-discord",
               f"Back from Transcripts left {now}")
    browser_waits.choose_mode(page, "transcripts", touch=walk.touch)
    walk.until("() => !document.getElementById('transcripts-view').hidden",
               "Transcripts didn't reopen after its Back")
    walk.shot("3-transcripts")
    now = walk.open_popup()
    walk.check([row["view"] for row in now["rows"] if row["checked"] == "true"] == ["transcripts"],
               f"the list does not check Transcripts while it's up: {now['rows']}")
    walk.shot("4-popup-transcripts")
    walk.press("#mode-popup [data-view='discord']")
    walk.until("() => document.getElementById('transcripts-view').hidden", "choosing Channel kept Transcripts up")
    now = walk.state()
    walk.check(now["mode"] == "discord" and now["pane"] == "pane-discord", f"leaving Transcripts left {now}")

    # Over the thread list, painted rather than merely unhidden. The list keeps
    # the left column laid out behind it out of sight, so Transcripts has to
    # cover the cards the way the list covers the channel; before it did, the
    # button said Transcripts over a screen still showing the list. Escape
    # takes the view on screen, and Back finds the list where it was.
    page.keyboard.press("Control+3")
    walk.until("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list' "
               "&& document.getElementById('side-column').checkVisibility({checkVisibilityCSS: true})",
               "Ctrl+3 didn't show the thread list")
    browser_waits.choose_mode(page, "transcripts", touch=walk.touch)
    walk.until("() => history.state?.vibeTalkBack?.tag === 'transcripts'",
               "Transcripts over the list took no history level")
    now = walk.state()
    walk.check(now["layout"] == "list" and now["shown"]["transcripts-view"]
               and not now["shown"]["side-column"],
               f"Transcripts isn't painted over the thread list: {now}")
    walk.shot("5-transcripts-over-list")
    page.keyboard.press("Escape")
    walk.until("() => document.getElementById('transcripts-view').hidden "
               "&& history.state?.vibeTalkBack?.tag === 'list'",
               "Escape didn't leave Transcripts for the list")
    now = walk.state()
    walk.check(now["layout"] == "list" and now["shown"]["side-column"]
               and now["picker"] == "threads" and now["mode"] == "discord",
               f"Escape didn't find the thread list still there: {now}")
    browser_waits.choose_mode(page, "transcripts", touch=walk.touch)
    walk.until("() => history.state?.vibeTalkBack?.tag === 'transcripts'",
               "Transcripts didn't reopen over the list")
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('transcripts-view').hidden "
               "&& history.state?.vibeTalkBack?.tag === 'list'",
               "Back closed the thread list under Transcripts")
    walk.check(walk.state()["shown"]["side-column"], "Back didn't repaint the thread list")
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('screen-main').getAttribute('data-columns') === null",
               "the next Back didn't leave the thread list")

    # The chords, from the keys: Ctrl+7 there, Ctrl+2 out (with the list open, which the
    # chord dismisses first), then Documents and the call as they always were.
    page.keyboard.press("Control+7")
    walk.until("() => !document.getElementById('transcripts-view').hidden", "Ctrl+7 did not open Transcripts")
    walk.check(walk.state()["word"] == "Transcripts", "Ctrl+7 left the button naming another mode")
    walk.open_popup()
    page.keyboard.press("Control+2")
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None and not now["transcripts"],
               f"Ctrl+2 chose underneath an open popup, or kept Transcripts: {now}")
    page.keyboard.press("Control+5")
    walk.until("() => !document.getElementById('pane-docs').hidden", "Ctrl+5 did not open Documents")
    walk.check(walk.state()["word"] == "Documents", "Ctrl+5 left the button naming another mode")
    widths["Documents"] = walk.state()["button"]["width"]
    walk.check(max(widths.values()) - min(widths.values()) <= 1,
               f"the mode button isn't one box in every mode: {widths}")
    page.keyboard.press("Control+0")
    walk.until("() => !document.getElementById('pane-voice').hidden", "Ctrl+0 did not open the call")
    now = walk.open_popup()
    walk.check([row["view"] for row in now["rows"] if row["checked"] == "true"] == ["voice"],
               f"the list does not check Voice: {now['rows']}")
    walk.shot("6-popup-voice")
    page.keyboard.press("Escape")
    walk.settled()

    # The deep link, in a fresh tab of the same profile: ?v=docs still opens Documents,
    # with the button saying so and the list checking it.
    tab = page.context.new_page()
    browser_waits.hot_host_timeouts(tab)
    tab.goto(url + "?v=docs", wait_until="load")
    browser_waits.enter_main(tab, browser_waits.SetupWatch(tab))
    browser_waits.wait_until(tab, "() => !document.getElementById('pane-docs').hidden",
                             "?v=docs did not open Documents")
    walk.check(tab.text_content("#view-switch-label") == "Documents",
               f"?v=docs left the button saying {tab.text_content('#view-switch-label')!r}")
    tab.close()


def read_scope_walk(walk: Walk) -> None:
    walk.open_channel()
    now = walk.open_popup()
    walk.check([row["view"] for row in now["rows"]] == ["voice", "discord", "docs", "transcripts"],
               f"a read-scope page was offered Shell: {now['rows']}")
    walk.shot("1-popup-read-scope")


def _within(state: State, view: str) -> bool:
    """Whether a row stands whole inside the popup's box, in sight rather than clipped."""
    popup = state["popup"]
    row = next(one for one in state["rows"] if one["view"] == view)
    return bool(popup and row["top"] >= popup["top"] - 1 and row["bottom"] <= popup["bottom"] + 1)


def short_walk(walk: Walk) -> None:
    """A 320px window: the panel caps and scrolls, and every key lands in sight."""
    page = walk.page
    walk.open_channel()
    now = walk.open_popup()
    popup, button = walk.popup(now), now["button"]
    walk.check(popup["top"] >= 0 and popup["bottom"] <= button["top"] + 1,
               f"the short window clipped the popup off the screen: {popup} over {button}")
    walk.check(popup["height"] <= now["viewport"]["height"] * 0.6 + 1,
               f"the popup isn't capped at 60vh: {popup} in {now['viewport']}")
    walk.check(popup["scrollHeight"] > popup["clientHeight"],
               f"the rows don't scroll inside the capped panel: {popup}")
    walk.check(all(row["height"] >= 48 for row in now["rows"]),
               f"a row shrank to fit the short window: {now['rows']}")
    walk.check(_within(now, "discord"), f"the current row opened out of sight: {now}")
    walk.shot("1-popup-short")
    # The keys, each landing where the reader can see it: End scrolls the last
    # choosable row in, the wrapping arrow scrolls Voice back, and Home and the
    # other wrap agree. `preventScroll` alone left all of these clipped.
    for key, view in (("End", "transcripts"), ("ArrowDown", "voice"),
                      ("ArrowUp", "transcripts"), ("Home", "voice")):
        page.keyboard.press(key)
        walk.settled()
        now = walk.state()
        walk.check(now["focus"] == view and _within(now, view),
                   f"{key} didn't land on {view} in sight: {now}")
    page.keyboard.press("End")
    walk.settled()
    walk.shot("2-popup-short-end")
    # Shell, below the last choosable row, is reachable by scrolling the panel
    # itself, and it still stands disabled there.
    popup = walk.popup(walk.state())
    page.mouse.move((popup["left"] + popup["right"]) / 2, (popup["top"] + popup["bottom"]) / 2)
    page.mouse.wheel(0, 600)
    walk.until("() => { const p = document.getElementById('mode-popup');"
               " return p.scrollTop + p.clientHeight >= p.scrollHeight - 1; }",
               "the panel didn't scroll to its foot")
    now = walk.state()
    walk.check(_within(now, "shell") and now["rows"][4]["disabled"] == "true",
               f"Shell isn't reachable at the foot of the short panel: {now}")
    walk.shot("3-popup-short-shell")
    page.keyboard.press("Escape")
    walk.settled()
    walk.check(walk.state()["popup"] is None, "Escape left the short popup up")


# `scripts/screenshots.py`'s own visibility, so its settle runs here as it runs there.
_VISIBLE_JS = """() => {
  window.__visible = (id) => {
    const node = document.getElementById(id);
    if (!node) return false;
    const box = node.getBoundingClientRect();
    if (box.width <= 0 || box.height <= 0) return false;
    const style = getComputedStyle(node);
    if (style.clipPath === "inset(50%)") return false;
    return style.visibility !== "hidden" && style.display !== "none" && style.opacity !== "0";
  };
}"""


class _SettleDriver:
    """What `settle_ui` reads of a driver: the page, and a JavaScript expression."""

    def __init__(self, page: Page) -> None:
        self.page = page

    def js(self, expression: str) -> object:
        return self.page.evaluate(f"() => ({expression})")


def _settle_ui() -> Callable[[_SettleDriver], None]:
    """The screenshot harness's settle, loaded by path as it loads the shared waits."""
    path = Path(__file__).resolve().parent.parent / "scripts" / "screenshots.py"
    spec = importlib.util.spec_from_file_location("vibe_talk_screenshots", path)
    if spec is None or spec.loader is None:
        raise RuntimeError(f"cannot load the screenshot harness from {path}")
    module = importlib.util.module_from_spec(spec)
    sys.modules[spec.name] = module
    spec.loader.exec_module(module)
    return cast("Callable[[_SettleDriver], None]", module.settle_ui)


def settle_walk(walk: Walk) -> None:
    """The screenshot settle's two popups, each in the state a scene can reach.

    The Fetch menu opens in Documents, where Discuss isn't available, and no key
    closes it. The mode popup then opens over an open Discuss panel in the
    channel — through the button's own click, since the panel covers the button
    on a desk and a scene reaching this state is the latent case the review
    named. The settle has to put each popup away through its own dismissal and
    leave Discuss, the mode and Fetch alone.
    """
    page = walk.page
    walk.open_channel()
    page.evaluate(_VISIBLE_JS)
    browser_waits.choose_mode(page, "docs")
    walk.until("() => !document.getElementById('pane-docs').hidden", "Documents didn't open")
    browser_waits.click_when_clear(page, "#docs-fetch")
    walk.until("() => !document.getElementById('docs-fetch-menu').hidden",
               "the Fetch menu didn't open")
    walk.shot("1-fetch-menu")
    _settle_ui()(_SettleDriver(page))
    walk.settled()
    now = walk.state()
    walk.check(not now["fetchMenu"] and now["mode"] == "docs",
               f"the settle left the Fetch menu standing, or changed the mode: {now}")
    walk.check(page.evaluate("() => !document.getElementById('docs-fetch').disabled "
                             "&& document.getElementById('docs-fetch').textContent === 'Fetch'"),
               "the settle fetched something on its way out")
    browser_waits.choose_mode(page, "discord")
    walk.until("() => !document.getElementById('pane-discord').hidden", "the channel didn't return")
    if page.locator("#discuss-open").is_visible():
        page.click("#discuss-open")
    else:
        page.click("#action-menu-open")
        page.wait_for_selector("#discuss-menu-open", state="visible",
                               timeout=browser_waits.HANG_BACKSTOP_MS)
        page.click("#discuss-menu-open")
    page.wait_for_selector("#discuss-panel", state="visible",
                           timeout=browser_waits.HANG_BACKSTOP_MS)
    walk.settled()
    page.evaluate("() => document.getElementById('view-switch').click()")
    walk.until("() => !document.getElementById('mode-popup').hidden",
               "the popup didn't open over Discuss")
    now = walk.state()
    walk.check(now["discuss"] and now["focus"] == "discord",
               f"the premise — the popup over Discuss, focus on a row — isn't standing: {now}")
    walk.shot("2-popup-over-discuss")
    _settle_ui()(_SettleDriver(page))
    walk.settled()
    now = walk.state()
    walk.check(now["popup"] is None, f"the settle left the popup standing: {now}")
    walk.check(now["discuss"], "the settle closed the Discuss panel it was settling over")
    walk.check(now["mode"] == "discord" and now["pane"] == "pane-discord",
               f"the settle changed the mode: {now}")
    walk.shot("3-settled-discuss")

def write_build_stamp(folder: Path, web_root: Path) -> None:
    """BUILD.txt, in run.sh's format: the commit, and the page build the shots show."""
    def git(*argv: str) -> str:
        done = subprocess.run(["git", "-C", str(Path(__file__).resolve().parents[2]), *argv],
                              capture_output=True, text=True, check=False)
        # An empty answer from a git that failed isn't an empty status: the
        # stamp would call the screenshots clean on no evidence at all.
        return done.stdout.strip() if done.returncode == 0 else "unknown"

    manifest = web_root / "assets.json"
    assets = json.loads(manifest.read_text(encoding="utf-8")) if manifest.is_file() else {}
    dirty = git("status", "--porcelain")
    (folder / "BUILD.txt").write_text(
        f"commit {git('rev-parse', 'HEAD') or 'unknown'}\n"
        f"commit-date {git('log', '-1', '--format=%cI', 'HEAD') or 'unknown'}\n"
        f"page-build {assets.get('page_build', 'unknown') if isinstance(assets, dict) else 'unknown'}\n"
        f"assets.json sha256 {hashlib.sha256(manifest.read_bytes()).hexdigest() if manifest.is_file() else 'unknown'}\n"
        f"working-tree {'unknown' if dirty == 'unknown' else 'dirty' if dirty else 'clean'}\n",
        encoding="utf-8",
    )


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help="directory holding the page to serve")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per stage into")
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required") from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    web_root = page_sources.served(args.web_root)
    if args.screenshots is not None:
        write_build_stamp(args.screenshots, web_root)
    report: list[str] = []
    sizes = (("phone", 412, 915, True), ("desk", 1280, 800, False))
    with sync_playwright() as playwright:
        runs = [(scheme, label, width, height, touch, "write", "walk")
                for scheme in ("light", "dark") for label, width, height, touch in sizes]
        runs += [(scheme, "short", 1280, 320, False, "write", "short")
                 for scheme in ("light", "dark")]
        runs.append(("light", "settle", 1280, 800, False, "write", "settle"))
        runs.append(("light", "phone-read", 412, 915, True, "read", "read"))
        for scheme, label, width, height, touch, scope, kind in runs:
            api = ModeApi()
            api.scope = scope
            server, thread, url = serve(api, web_root)
            try:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-mode-popup-") as profile:
                    context = traces.launch(playwright, args, profile, width, height, touch, scheme)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.goto(url, wait_until="load")
                    name = f"{scheme}-{label}"
                    walk = Walk(page, name, args.screenshots, touch)
                    if kind == "read":
                        read_scope_walk(walk)
                        report.append(f"{name} {width}x{height}: no Shell row on a read scope")
                    elif kind == "short":
                        short_walk(walk)
                        report.append(f"{name} {width}x{height}: the panel caps at 60vh and scrolls, "
                                      "Home, End, the wraps and Shell all in sight")
                    elif kind == "settle":
                        settle_walk(walk)
                        report.append(f"{name} {width}x{height}: the screenshot settle put the popup over Discuss and "
                                      "the Fetch menu away in Documents, and Discuss stayed up")
                    else:
                        walk_through(walk, url)
                        report.append(f"{name} {width}x{height}: a press changed nothing, 44px checked rows "
                                      "above the button, five dismissals, Space, a day and the thread list under "
                                      "Transcripts, chords and ?v=docs")
                    check(not errors, f"{name}: the page threw: {errors}")
                    context.close()
            finally:
                api.stopping.set()
                server.shutdown()
                server.server_close()
                thread.join()
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
