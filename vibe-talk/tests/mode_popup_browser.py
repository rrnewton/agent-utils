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
  the index first with the keys on the view in sight, and Transcripts over
  the thread list is painted over the cards rather than merely unhidden
  behind them, with the scroll keys moving the day and the card, row and
  channel-global keys doing nothing behind it, whether Main channel is on
  or not;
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


class Keys(TypedDict):
    """Where the keys are, and what the covered cards still hold (`#3359`)."""

    focus: str | None
    focusSide: bool
    scroll: float
    scrollHeight: float
    scrollClient: float
    side: float
    main: str | None
    order: str | None
    unpack: str | None
    composerParent: str
    composerShown: bool
    selected: list[str]
    cards: int
    chunks: int
    searchHidden: bool
    readMode: str | None
    pinned: bool
    links: str | None
    author: str | None
    folded: int
    tag: str | None
    depth: int | None


KEYS_JS = """() => {
  const el = (id) => document.getElementById(id);
  const active = document.activeElement;
  const back = (history.state && history.state.vibeTalkBack) || {};
  return {
    focus: active ? (active.id || active.getAttribute('data-id') || active.tagName) : null,
    focusSide: Boolean(active && active.closest('#side-column')),
    scroll: el('scroll-area').scrollTop, scrollHeight: el('scroll-area').scrollHeight,
    scrollClient: el('scroll-area').clientHeight, side: el('side-scroll').scrollTop,
    main: el('side-main').getAttribute('aria-pressed'),
    order: el('side-order').getAttribute('aria-label'),
    unpack: el('side-unpack').getAttribute('aria-pressed'),
    composerParent: el('channel-composer').parentNode.id,
    composerShown: el('channel-composer').checkVisibility({checkVisibilityCSS: true}),
    selected: [...document.querySelectorAll('[data-selected]')].map((row) =>
      `${row.closest('#side-column') ? 'side' : 'main'}:${row.getAttribute('data-id')}`),
    cards: document.querySelectorAll('#side-cards > li').length,
    chunks: document.querySelectorAll('#transcripts-log .transcript-chunk').length,
    searchHidden: el('search-field').hidden,
    readMode: el('todo-filter').getAttribute('data-read-mode'),
    pinned: el('pane-discord').hasAttribute('data-pinned-only'),
    links: el('links-filter').getAttribute('aria-pressed'),
    author: el('author-filter').getAttribute('data-author'),
    folded: document.querySelectorAll('#discord-log > li[data-collapsed="true"]').length,
    tag: back.tag || null, depth: back.depth ?? null,
  };
}"""

# The scroll keys animate, so a reading taken two frames after a key is a
# reading of the journey, and fifteen frames saying the same thing about both
# scrollers settles one. That isn't proof an asynchronous load landed, though:
# on a hot host a day's fetch can outlast any frame count while nothing on
# screen moves, so wherever a check asserts chunks or the foot, the walk waits
# for that condition itself first and only then takes a stable reading.
SCROLL_STABLE_JS = """() => new Promise((done) => {
  let last = '', same = 0;
  const tick = () => {
    const left = document.getElementById('scroll-area');
    const side = document.getElementById('side-scroll');
    const now = [left.scrollTop, side.scrollTop, left.scrollHeight, side.scrollHeight,
      document.querySelectorAll('#transcripts-log .transcript-chunk').length].join('/');
    same = now === last ? same + 1 : 0;
    last = now;
    if (same >= 15) done(); else requestAnimationFrame(tick);
  };
  tick();
})"""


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

    def keys(self) -> Keys:
        """The keys' state, after the scroll a key started has finished."""
        self.page.evaluate(SCROLL_STABLE_JS)
        found: Keys = self.page.evaluate(KEYS_JS)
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
    # The freeze watch reports a slow machine's long task whenever it ends (`#2066`): not the popup's.
    asked = [url for url in walk.requests[requests:] if not url.endswith("/api/v1/freeze-report")]
    walk.check(not asked, f"opening the popup asked the server for {asked}")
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
    # The keys have drawn a channel row first, because that's the reader a
    # day's close used to hand back to the body (`#3359`).
    page.keyboard.press("j")
    drawn = walk.keys()
    walk.check(bool(drawn["selected"]) and drawn["focus"] == drawn["selected"][0].removeprefix("main:"),
               f"fixture: j drew no channel row for the day to stand over: {drawn}")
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
        # Transcripts is still up when a day closes, so settling the focus
        # picked the drawn row of a hidden log, focusing it did nothing, and
        # the keys were left on the body (`#3359`). Each of the three ways out
        # of a day leaves them on the view in sight instead, with the
        # channel's selection kept by id for the way back.
        keys = walk.keys()
        walk.check(keys["focus"] == "scroll-area" and keys["selected"] == drawn["selected"],
                   f"{why}, or the keys didn't land on Transcripts: {keys}")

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
    # From its own search field, which is in sight and keeps the keys.
    open_day()
    page.locator("#transcripts-search").focus()
    page.keyboard.press("Escape")
    walk.until("() => document.getElementById('transcripts-day').hidden "
               "&& history.state?.vibeTalkBack?.tag === 'transcripts'",
               "Escape from the transcripts search skipped the index")
    keys = walk.keys()
    walk.check(keys["focus"] == "transcripts-search",
               f"the visible transcripts search lost the focus when its day closed: {keys}")
    # Back from Transcripts is its own level, before the channel under it, and
    # the row the keys had drawn is where they land again.
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('transcripts-view').hidden",
               "Back didn't leave Transcripts")
    now = walk.state()
    walk.check(now["mode"] == "discord" and now["pane"] == "pane-discord",
               f"Back from Transcripts left {now}")
    keys = walk.keys()
    walk.check(keys["focus"] == drawn["focus"] and keys["selected"] == drawn["selected"],
               f"Back didn't give the keys back to the channel row they'd drawn: {keys}")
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
    # button said Transcripts over a screen still showing the list. The cover
    # isn't paint alone either (`#3359`): the keys used to go on reaching the
    # cards behind it, so PgUp, Home and End moved or selected unseen cards,
    # a changed a kept choice nobody could see, and Ctrl+S took the list down
    # underneath the view with Main channel off while it sent the focus to the
    # covered box at the cards' foot with Main on. Both settings are walked, and
    # Escape and Back each find the list, its place and its focus where they were.
    page.keyboard.press("Control+3")
    walk.until("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list' "
               "&& document.getElementById('side-column').checkVisibility({checkVisibilityCSS: true})",
               "Ctrl+3 didn't show the thread list")

    def covered(before: Keys, why: str) -> None:
        """A day over the covered cards: the scroll keys move it, and the channel's keys do nothing."""
        def held_of(keys: Keys) -> tuple[float, str | None, str | None, str | None, list[str], int]:
            return (keys["side"], keys["main"], keys["order"], keys["unpack"], keys["selected"], keys["cards"])

        held = held_of(before)
        browser_waits.choose_mode(page, "transcripts", touch=walk.touch)
        walk.until("() => history.state?.vibeTalkBack?.tag === 'transcripts'",
                   f"{why}: Transcripts over the list took no history level")
        now = walk.state()
        walk.check(now["layout"] == "list" and now["shown"]["transcripts-view"]
                   and not now["shown"]["side-column"],
                   f"{why}: Transcripts isn't painted over the thread list: {now}")
        keys = walk.keys()
        walk.check(keys["focus"] == "scroll-area" and keys["composerParent"] == "pane-discord"
                   and keys["composerShown"] and keys["depth"] == (before["depth"] or 0) + 1,
                   f"{why}: the index hasn't the keys and the channel's box in sight: {keys}")
        open_day()
        walk.until("() => { const a = document.getElementById('scroll-area');"
                   " return a.scrollHeight - a.clientHeight - a.scrollTop <= 2; }",
                   f"{why}: the day didn't open at its foot")
        day = walk.keys()
        walk.check(day["tag"] == "transcript-day" and day["depth"] == (before["depth"] or 0) + 2
                   and day["scroll"] > 100,
                   f"{why}: fixture: the day didn't open at its foot as its own level: {day}")
        # The scroll keys move the day. Home loads the window before the one
        # drawn, which only reaching that day's top can do, and End is its foot.
        page.keyboard.press("PageUp")
        walk.until(f"() => document.getElementById('scroll-area').scrollTop < {day['scroll'] - 100}",
                   f"{why}: PgUp didn't move the day")
        keys = walk.keys()
        walk.check(keys["focus"] == "scroll-area" and keys["scroll"] < day["scroll"] - 100,
                   f"{why}: PgUp didn't move Transcripts: {day} to {keys}")
        page.keyboard.press("End")
        walk.until("() => { const a = document.getElementById('scroll-area');"
                   " return a.scrollHeight - a.clientHeight - a.scrollTop <= 2; }",
                   f"{why}: End didn't find the day's foot")
        keys = walk.keys()
        walk.check(keys["scrollHeight"] - keys["scrollClient"] - keys["scroll"] <= 2,
                   f"{why}: End didn't find the day's foot: {keys}")
        page.keyboard.press("Home")
        # The asserted condition itself, since the window before the day arrives
        # by fetch and a stable scroll says nothing about whether it landed.
        walk.until(f"() => document.querySelectorAll('#transcripts-log .transcript-chunk').length > {day['chunks']}",
                   f"{why}: Home didn't load the window before the day")
        keys = walk.keys()
        walk.check(keys["focus"] == "scroll-area" and keys["chunks"] > day["chunks"],
                   f"{why}: Home didn't reach the day's top and load what came before: {day} to {keys}")
        page.keyboard.press("End")
        walk.until("() => { const a = document.getElementById('scroll-area');"
                   " return a.scrollHeight - a.clientHeight - a.scrollTop <= 2; }",
                   f"{why}: End after Home didn't find the day's foot")
        keys = walk.keys()
        walk.check(keys["scrollHeight"] - keys["scrollClient"] - keys["scroll"] <= 2,
                   f"{why}: End after Home didn't find the day's foot: {keys}")
        # The cards' own keys, a row key, and the keys no pane owns, which ask the
        # channel directly and went on folding, filtering, searching and leaving
        # threads nobody could see: nothing behind the view changes, their place,
        # selection, kept choices, search bar and history included.
        channel = (keys["searchHidden"], keys["readMode"], keys["pinned"], keys["links"],
                   keys["author"], keys["folded"], keys["scroll"])
        for key in ("a", "d", "u", "j", "^", "ArrowLeft", "b", ";", ":", "Control+;", "h",
                    "Shift+P", "Shift+L", "Shift+M", "/", "Control+/"):
            page.keyboard.press(key)
            keys = walk.keys()
            walk.check(held_of(keys) == held and keys["focus"] == "scroll-area"
                       and (keys["searchHidden"], keys["readMode"], keys["pinned"], keys["links"],
                            keys["author"], keys["folded"], keys["scroll"]) == channel
                       and keys["tag"] == "transcript-day" and keys["depth"] == day["depth"],
                       f"{why}: {key} acted behind Transcripts: {held} {channel} to {keys}")
        page.keyboard.press("Control+s")
        keys = walk.keys()
        walk.check(keys["focus"] == "channel-compose-text" and keys["composerShown"]
                   and keys["composerParent"] == "pane-discord" and not keys["focusSide"]
                   and keys["tag"] == "transcript-day" and keys["depth"] == day["depth"]
                   and held_of(keys) == held,
                   f"{why}: Ctrl+S didn't write in the box in sight with both levels standing: {keys}")
        # A day closed from that box: the box is in sight, so it keeps the keys
        # rather than losing them to a card behind the view.
        page.keyboard.press("Escape")
        walk.until("() => document.getElementById('transcripts-day').hidden "
                   "&& history.state?.vibeTalkBack?.tag === 'transcripts'",
                   f"{why}: Escape from a covered day skipped the index")
        keys = walk.keys()
        walk.check(keys["focus"] == "channel-compose-text" and keys["depth"] == (before["depth"] or 0) + 1,
                   f"{why}: closing the day lost the keys: {keys}")

    held_before = walk.keys()
    walk.check(held_before["main"] == "false" and held_before["tag"] == "list" and held_before["focusSide"],
               f"fixture: the list isn't up with Main channel off: {held_before}")
    covered(held_before, "Main off")
    walk.shot("5-transcripts-over-list")
    page.keyboard.press("Escape")
    walk.until("() => document.getElementById('transcripts-view').hidden "
               "&& history.state?.vibeTalkBack?.tag === 'list'",
               "Escape didn't leave Transcripts for the list")
    now = walk.state()
    keys = walk.keys()
    walk.check(now["layout"] == "list" and now["shown"]["side-column"]
               and now["picker"] == "threads" and now["mode"] == "discord"
               and keys["focus"] == held_before["focus"] and keys["side"] == held_before["side"]
               and keys["main"] == "false" and keys["depth"] == held_before["depth"],
               f"Escape didn't find the thread list still there: {now} {keys}")
    # Main channel on, through the same key the covered walk presses: its rows
    # stand among the cards with the box at their foot, and the reader is part
    # way down them with a row drawn, so a stray key has somewhere to show.
    page.keyboard.press("a")
    walk.until("() => document.getElementById('side-main').getAttribute('aria-pressed') === 'true' "
               "&& document.querySelectorAll('#side-cards > li').length > 0",
               "a in sight didn't put Main's messages among the cards")
    for key in ("j", "Home", "PageDown"):
        page.keyboard.press(key)
        walk.keys()
    held_before = walk.keys()
    walk.check(held_before["main"] == "true" and held_before["composerParent"] == "side-list"
               and held_before["side"] > 100 and len(held_before["selected"]) == 1 and held_before["focusSide"],
               f"fixture: Main's rows aren't among the cards with a row drawn part way down: {held_before}")
    covered(held_before, "Main on")
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('transcripts-view').hidden "
               "&& history.state?.vibeTalkBack?.tag === 'list'",
               "Back closed the thread list under Transcripts")
    keys = walk.keys()
    walk.check(walk.state()["shown"]["side-column"] and keys["focus"] == held_before["focus"]
               and keys["side"] == held_before["side"] and keys["selected"] == held_before["selected"]
               and keys["composerParent"] == "side-list" and keys["main"] == "true"
               and keys["cards"] == held_before["cards"] and keys["depth"] == held_before["depth"],
               f"Back didn't find the list, its place, its row and its box where they were: {held_before} to {keys}")
    # At the cards' foot, where the box going to the left column shortens the
    # covered list: the reader's place is kept through that move and back.
    page.keyboard.press("End")
    held_before = walk.keys()
    browser_waits.choose_mode(page, "transcripts", touch=walk.touch)
    walk.until("() => history.state?.vibeTalkBack?.tag === 'transcripts'",
               "Transcripts didn't reopen over the foot of the list")
    page.evaluate("() => history.back()")
    walk.until("() => document.getElementById('transcripts-view').hidden "
               "&& history.state?.vibeTalkBack?.tag === 'list'",
               "Back closed the list at its foot")
    keys = walk.keys()
    walk.check(keys["focus"] == held_before["focus"] and keys["side"] == held_before["side"]
               and keys["selected"] == held_before["selected"]
               and keys["composerParent"] == "side-list",
               f"the box's move left a reader at the cards' foot above it: {held_before} to {keys}")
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
                                      "above the button, five dismissals, Space, a day's focus, and the scroll, "
                                      "card, row and channel-global keys over the covered thread list in both "
                                      "Main settings, chords and ?v=docs")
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
