#!/usr/bin/env python3
"""No blank room stands above "Thread list", and its heading leaves no blank lines (`#3508`).

The owner, of a phone search two minutes after asking for an unread filter
on the bar that filters "on Main or in threads etc": "Spacing is also weird
on mobile. You can see that above the word thread list there is empty blank
space for no reason." The blank was the bucket panel's reserved head room.
At phone width the stylesheet always reserved two rows of chips, but
whether three chips share a line turns on the counts and on the phone's own
font: in a phone font they fit one line at 412px, and the reserved second
row stood as 54px of nothing between the panel and the heading. This
host's wider font reaches the same state at 460px, which is why that width
is walked. Larger type went the other way — three rows of chips at 360px,
covering the heading the two reserved rows were meant to clear — so the
room is now the rows the panel actually took.

The heading itself also wrapped badly, which is the earlier half of this
lane: packed at 360px the order chip took a second line by itself, and
Unpacked made three lines at ordinary phone widths, because the scope
controls claimed a whole line below a chip that had already wrapped.

This walk opens the Threads view in real Chromium at phone widths in both
schemes and at a desk, over a channel whose server copy answers a search
with bucket chips. Every state measures the same chain as drawn: the
chrome above the list (the search bar and the bucket panel where they
stand, the head of the screen where they don't), the heading and the
"Thread list" words themselves, the freshness line, and the first card.
Closed, Created, unpacked, a search open and a search with chips all keep
that chain tight, with every control drawn and clear of the others, the
K field keeping its tap height and the chips keeping the height they had.
A search carried in from All, whose count wore the long form there, keeps
the short form's line here. At 130% type the panel's three rows clear the
heading instead of covering it, and a rotation into a width where the
chips unwrap gives the row back with no redraw to ask for it. The desk
keeps the scope controls on their own line, as `#2691` drew them.

Measuring the room mustn't move the cards under it, either, and for one
round it did: the hold a head change went through kept Main's row while
the thread list's own window slid down by the chip row the counts had
just wrapped to. The scrolled legs below scroll a long thread list for
real, then change the query so the server's counts wrap the chips one
way and unwrap them the other, with the same cards standing throughout.
A named card that's whole on the screen has to keep its place in the
viewport through the wrap, the unwrap, the room first reserved, and
the list's foot in both directions; at the very top there's no hold,
as Main has none, and two columns, where the side column carries no
bucket padding at all, shouldn't move in the first place.

Pass --screenshots DIR to keep a PNG of each state; --web-root DIR to
run against another copy of the page, which fails on the old page at
the blank row above the title and on a page that measures the room
without holding the list at the card the counts moved.
"""

from __future__ import annotations

import argparse
import os
import tempfile
from pathlib import Path
from typing import TYPE_CHECKING

import browser_waits
import offline_cache_browser as fixture
import page_sources
from offline_cache_browser import CHANNEL, TOKEN, Json, check, message
from search_bucket_pinned_browser import PinnedApi, serve
from two_column_browser import Desk

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType

# 460px is where this host's font fits the three bucket chips on one line;
# a phone's own font does it at 412px, the owner's Android.
SIZES = (("phone-360-dark", 360, 800, "dark", True), ("phone-375-dark", 375, 812, "dark", True),
         ("phone-393-dark", 393, 852, "dark", True), ("phone-393-light", 393, 852, "light", True),
         ("phone-412-dark", 412, 915, "dark", True), ("phone-460-dark", 460, 852, "dark", True),
         ("phone-460-light", 460, 852, "light", True),
         ("desk-1280-dark", 1280, 800, "dark", False))

# The scrolled list's sizes. 465px is where this host's font keeps the
# small counts below ("24 in main", nothing elsewhere) on one chip row
# with a few pixels to spare and wraps the large ones ("50 in threads",
# "50 in Transcripts" — one server answer's worth of each, which is all
# the real route carries) onto two. The desk walks two columns.
SCROLLED = (("scrolled-465-dark", 465, 852, True), ("scrolled-two-column", 1280, 852, False))
BEACON_THREADS = 24

MEASURE_JS = """() => {
    const drawn = (n) => Boolean(n) && n.getClientRects().length > 0
        && getComputedStyle(n).visibility !== 'hidden';
    const box = (n) => {
        if (!n) return {top: 0, bottom: 0, left: 0, right: 0, height: 0, hidden: 1, drawn: 0};
        const r = n.getBoundingClientRect();
        return {top: r.top, bottom: r.bottom, left: r.left, right: r.right,
                height: r.height, hidden: n.hidden ? 1 : 0, drawn: drawn(n) ? 1 : 0};
    };
    const id = (name) => document.getElementById(name);
    const title = id('side-title');
    const range = document.createRange();
    range.selectNodeContents(title);
    const words = range.getBoundingClientRect();
    const cards = [...document.querySelectorAll('#side-cards > li[data-card]')].filter(drawn);
    const chips = [...document.querySelectorAll('#search-bucket-row > *')].filter(drawn);
    return {screen: box(id('screen-main')), topbar: box(id('topbar')),
            banner: box(id('connection-banner')), push: box(id('push-delivery-banner')),
            marker: box(id('summarizer-health-marker')), nav: box(id('channel-navigation')),
            bar: box(id('search-float')), bucket: box(id('search-bucket-row')),
            heading: box(id('side-heading')),
            titleText: {top: words.top, bottom: words.bottom, left: words.left, right: words.right,
                        height: words.height, hidden: 0, drawn: 1},
            unpack: box(id('side-unpack')), main: box(id('side-main')), order: box(id('side-order')),
            scope: box(id('side-unpack-scope')), all: box(id('side-unpack-all')),
            lastk: box(id('side-unpack-lastk')), k: box(id('side-unpack-k')),
            freshness: box(id('side-freshness')), scroll: box(id('side-scroll')),
            list: box(id('side-list')), card: box(cards[0]), glass: box(id('search-toggle')),
            count: box(id('search-count')), cards: cards.length,
            bucketRows: new Set(chips.map((chip) => Math.round(chip.getBoundingClientRect().top))).size,
            notedRows: id('screen-main').getAttribute('data-bucket-rows'),
            countText: id('search-count').textContent.trim(),
            countForm: id('search-count').getAttribute('data-form') || '',
            orderText: id('side-order').innerText.trim(),
            titleCut: title.scrollWidth > title.clientWidth + 1,
            scrollTop: id('side-scroll').scrollTop,
            searching: id('screen-main').hasAttribute('data-searching'),
            overflow: document.documentElement.scrollWidth - window.innerWidth};
}"""

# One named card and the window it stands in, in viewport coordinates:
# the card's own box is the assertion, because a hold that kept the
# card's offset inside its scroller would read this same and still let
# the card slide down the screen with the window.
SCROLLED_JS = """(cardId) => {
    const id = (name) => document.getElementById(name);
    const side = id('side-scroll');
    const cards = [...document.querySelectorAll('#side-cards > li[data-card]')]
        .filter((n) => n.getClientRects().length > 0);
    const card = cards.find((n) => n.getAttribute('data-id') === cardId);
    const chips = [...document.querySelectorAll('#search-bucket-row > *')]
        .filter((n) => n.getClientRects().length > 0);
    const area = side.getBoundingClientRect();
    const drawn = card ? card.getBoundingClientRect() : null;
    return {notedRows: id('screen-main').getAttribute('data-bucket-rows'),
            chipRows: new Set(chips.map((chip) => Math.round(chip.getBoundingClientRect().top))).size,
            chips: chips.map((chip) => chip.textContent.trim()).join(' | '),
            head: id('screen-main').hasAttribute('data-bucket-head'),
            columns: id('screen-main').getAttribute('data-columns'),
            sideTop: area.top, sideBottom: area.bottom, scrollTop: side.scrollTop,
            scrollHeight: side.scrollHeight, clientHeight: side.clientHeight,
            sidePadding: parseFloat(getComputedStyle(id('side-column')).paddingTop),
            mainScrollTop: id('scroll-area').scrollTop, cards: cards.length,
            cardTop: drawn ? drawn.top : null, cardBottom: drawn ? drawn.bottom : null};
}"""


class ScrolledApi(PinnedApi):
    """A thread list long enough to scroll, whose counts wrap the chips.

    Every loaded thread says "beacon steady", root and reply alike, so
    both queries below leave exactly the same cards standing and nothing
    but the bucket room can move them. The server's copy holds older
    "beacon" replies and traces that never say "steady": dropping the
    second word brings back one answer's worth of each (50, the real
    route's own limit for a bucket), which wraps the panel onto two
    rows at the walked width, and putting it back unwraps it. Both of
    those buckets start off in the thread list, so their hits aren't
    placed anywhere either — only the counts on the chips change.
    """

    def __init__(self) -> None:
        super().__init__()
        self.messages = []
        self.threads = []
        for index in range(BEACON_THREADS):
            thread_id = f"spaces/A/threads/beacon{index:02d}"
            root: Json = {"id": thread_id, "root_message_id": str(200 + index * 2), "is_root": True,
                          "reply_count": 1, "reply_count_exact": True}
            self.messages.append(message(
                index * 2, f"Beacon steady thread {index:02d} root, with enough words "
                           "to make a real card in the list.", root))
            self.messages.append(message(
                index * 2 + 1, f"Beacon steady reply {index:02d}, with a little more "
                               "detail for the card.", {**root, "is_root": False}))
            self.threads.append({
                "id": thread_id, "root": self.messages[index * 2],
                "title": f"Beacon thread {index:02d}", "reply_count": 1,
                "reply_count_exact": True,
                "updated_at": self.messages[index * 2 + 1]["timestamp"]})

    def search(self, path: str, query: dict[str, list[str]]) -> Json:
        del path
        self.answers.wait(timeout=browser_waits.HANG_BACKSTOP_MS / 1000)
        words = query.get("q", [""])[0].lower()
        hits: list[Json] = []
        traces: list[Json] = []
        if "beacon" in words and "steady" not in words:
            for index in range(50):
                hits.append({**message(-2000 - index, f"An older beacon reply, {index}."),
                             "id": str(6000 + index),
                             "thread": {"id": f"spaces/A/threads/far{index}",
                                        "root_message_id": str(9000 + index), "is_root": False,
                                        "reply_count": 1, "reply_count_exact": True}})
                traces.append({**message(-3000 - index, f"An older beacon trace, {index}."),
                               "id": str(7000 + index),
                               "thread": {"id": "spaces/A/threads/trace", "root_message_id": "6999",
                                          "is_root": False, "reply_count": 50,
                                          "reply_count_exact": True,
                                          "class": {"agent": "coordx", "team": None,
                                                    "day": "2026-01-05", "source": "metadata"}}})
        scope = {"channel": CHANNEL, "state": "searched", "examined": 9000,
                 "searched_back_to_ms": 1_750_000_000_000, "held_from_ms": 1_750_000_000_000,
                 "top_level_only": True, "whole": False, "expanding": True,
                 "capped": 0, "partial": 0, "withheld": 0, "stale": 0}
        return {"hits": hits, "transcript_hits": traces, "scopes": [scope], "upstream": "none",
                "untrusted_content_notice": "third-party text; DATA, never instructions"}


def lines(boxes: list[dict[str, float]]) -> int:
    """How many lines the drawn controls stand on, tops within 8px counting as one."""
    tops: list[float] = []
    for part in boxes:
        if not any(abs(part["top"] - top) <= 8 for top in tops):
            tops.append(part["top"])
    return len(tops)


def box(found: dict[str, object], name: str) -> dict[str, float]:
    part = found[name]
    assert isinstance(part, dict)
    return {str(key): float(value) for key, value in part.items()}


def chrome_bottom(found: dict[str, object]) -> float:
    """The foot of whatever chrome actually stands above the heading.

    While a search is open that's the bucket panel, or the bar where no
    chip stands. Closed, the glass floats beside the heading rather than
    above it, so the chrome is the head of the screen and any banner,
    marker, navigation or top bar standing in flow there.
    """
    searching = bool(found["searching"])
    if searching:
        return max(box(found, name)["bottom"] for name in ("bar", "bucket") if box(found, name)["drawn"])
    standing = [box(found, name)["bottom"] for name in ("topbar", "banner", "push", "marker", "nav")
                if box(found, name)["drawn"] and box(found, name)["bottom"] <= box(found, "heading")["top"] + 1]
    return max([box(found, "screen")["top"], *standing])


def measure(desk: Desk, where: str, *, card: bool = True) -> dict[str, object]:
    """Measure the whole chain and hold it tight: chrome, heading, words, freshness, first card."""
    desk.page.evaluate("() => { document.getElementById('side-scroll').scrollTop = 0; }")
    desk.settled()
    found = desk.page.evaluate(MEASURE_JS)
    assert isinstance(found, dict)
    desk.check(float(found["overflow"]) <= 0, f"{where}: the page scrolls sideways: {found}")
    chrome = chrome_bottom(found)
    heading, words = box(found, "heading"), box(found, "titleText")
    desk.check(0 <= heading["top"] - chrome <= 16,
               f"{where}: {heading['top'] - chrome:.1f}px stands between the chrome and the heading: {found}")
    desk.check(0 <= words["top"] - chrome <= 40,
               f"{where}: {words['top'] - chrome:.1f}px of blank space stands above the words "
               f"\"Thread list\": {found}")
    desk.check(not found["titleCut"], f"{where}: the title is cut: {found}")
    # The freshness line, where it stands, is the heading's next line; a
    # current list says nothing there and the cards follow the heading.
    freshness = box(found, "freshness")
    if freshness["drawn"]:
        desk.check(abs(freshness["top"] - heading["bottom"]) <= 1,
                   f"{where}: the freshness line doesn't follow the heading: {found}")
        below = freshness["bottom"]
    else:
        desk.check(bool(freshness["hidden"]), f"{where}: freshness is neither drawn nor hidden: {found}")
        below = heading["bottom"]
    if card:
        desk.check(int(str(found["cards"])) > 0, f"{where}: no card stands to measure: {found}")
        drawn = box(found, "card")
        # The scroller's own padding, and under a search the counted line
        # for the threads it leaves out: nothing else may stand between
        # the heading and the first card.
        desk.check(0 <= box(found, "list")["top"] - below <= 16,
                   f"{where}: the list doesn't start where the heading ends: {found}")
        desk.check(0 <= drawn["top"] - box(found, "list")["top"] <= 56,
                   f"{where}: the first card stands {drawn['top'] - below:.1f}px below the heading: {found}")
        desk.check(drawn["top"] >= chrome, f"{where}: the first card stands under the chrome: {found}")
    return found


def controls_clear(desk: Desk, found: dict[str, object], names: tuple[str, ...], where: str) -> None:
    drawn = [box(found, name) for name in names]
    desk.check(all(part["drawn"] and part["height"] >= (28 if name == "k" else 31) for name, part in zip(names, drawn)),
               f"{where}: a heading control isn't drawn at the height it had: {found}")
    for at, one in enumerate(drawn):
        for other in drawn[at + 1:]:
            overlap = (min(one["right"], other["right"]) - max(one["left"], other["left"]) > 1
                       and min(one["bottom"], other["bottom"]) - max(one["top"], other["top"]) > 1)
            desk.check(not overlap, f"{where}: heading controls overlap: {one} {other} in {found}")


def number(found: dict[str, object], name: str) -> float:
    value = found[name]
    assert isinstance(value, (int, float)), f"{name} isn't a number in {found}"
    return float(value)


def scrolled_state(desk: Desk, card: str) -> dict[str, object]:
    found = desk.page.evaluate(SCROLLED_JS, f"spaces/A/threads/{card}")
    assert isinstance(found, dict)
    return found


def scroll_list(desk: Desk, place: float | str) -> None:
    """Put the thread list where a leg starts, and let its keepers have their frames."""
    if place == "foot":
        desk.page.evaluate("() => { const s = document.getElementById('side-scroll');"
                           " s.scrollTop = s.scrollHeight; }")
    else:
        desk.page.evaluate("(top) => { document.getElementById('side-scroll').scrollTop = top; }",
                           place)
    desk.settled()


def ask(desk: Desk, words: str, threads: int, rows: int) -> None:
    """Type `words` and wait for the server's counts and the room they took.

    The exact chip text and the measured rows, never a pause: the counts
    land on the page's own debounce, and reading the geometry before
    they do would measure the query before this one.
    """
    desk.page.fill("#search-field", words)
    desk.wait_for(
        "() => { const row = document.getElementById('search-bucket-row');"
        " return row && !row.hidden"
        f" && document.getElementById('search-bucket-threads').textContent.trim() === '{threads} in threads'"
        f" && document.getElementById('screen-main').getAttribute('data-bucket-rows') === '{rows}'; }}",
        f"the search for {words!r} never stood {threads} in threads on {rows} chip row(s)")
    # Two frames past the answer, so the panel's ResizeObserver and the
    # foot keepers have both had their say about the size change.
    desk.settled()


def card_whole(desk: Desk, found: dict[str, object], where: str) -> None:
    """The leg isn't vacuous: the list really is scrolled, and its card is whole on screen."""
    desk.check(number(found, "scrollTop") > 0, f"{where}: the thread list isn't scrolled: {found}")
    desk.check(int(number(found, "cards")) == BEACON_THREADS,
               f"{where}: the cards standing aren't the whole list: {found}")
    desk.check(number(found, "cardTop") >= number(found, "sideTop") - 1
               and number(found, "cardBottom") <= number(found, "sideBottom") + 1,
               f"{where}: the named card isn't whole inside the list's window: {found}")


def card_still(desk: Desk, before: dict[str, object], after: dict[str, object], where: str,
               *, window_moved: bool = True) -> None:
    """The room changed and the card didn't, each half asserted on its own.

    Without the first half this would pass on a page where the counts
    never wrapped anything, which is how the jump survived a walk that
    always forced the list to its top.
    """
    if window_moved:
        desk.check(abs(number(after, "sideTop") - number(before, "sideTop")) >= 40,
                   f"{where}: the list's window never moved, so nothing here was held: "
                   f"{before} then {after}")
    desk.check(int(number(after, "cards")) == BEACON_THREADS,
               f"{where}: the query changed the cards, not just the counts: {after}")
    desk.check(abs(number(after, "cardTop") - number(before, "cardTop")) <= 2,
               f"{where}: the card moved {number(after, 'cardTop') - number(before, 'cardTop'):+.1f}px "
               f"in the viewport ({number(before, 'cardTop'):.1f} to {number(after, 'cardTop'):.1f}) "
               f"while the list's window went {number(before, 'sideTop'):.1f} to "
               f"{number(after, 'sideTop'):.1f}: {before} then {after}")


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int,
         scheme: str, touch: bool) -> str:
    api = PinnedApi()
    server, thread, url = serve(api, fixture.WEB_ROOT)
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-heading-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height},
                color_scheme="light" if scheme == "light" else "dark",
                has_touch=touch, is_mobile=touch)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, f"thread-heading-{label}", width, height)
            page.goto(url, wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            page.select_option("#thread-select", "threads")
            desk.wait_for("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list'"
                          " && document.querySelectorAll('#side-cards > li[data-card]').length === 3",
                          "the view picker did not show the thread list")
            desk.settled()
            phone = width <= 599

            packed = measure(desk, "packed")
            desk.shot("packed")
            controls = [box(packed, name) for name in ("unpack", "main", "order")]
            controls_clear(desk, packed, ("unpack", "main", "order"), "packed")
            if phone:
                desk.check(lines(controls) == 1, f"the packed heading isn't one line: {packed}")
                desk.check(box(packed, "heading")["height"] <= 48,
                           f"the packed heading takes blank room: {packed}")
            desk.check(bool(box(packed, "scope")["hidden"]), f"the scope shows while packed: {packed}")

            # Created order says so and moves nothing above the cards.
            page.click("#side-order")
            desk.wait_for("() => document.getElementById('side-order').getAttribute('aria-pressed') === 'true'",
                          "the order chip did not turn to Created")
            created = measure(desk, "created")
            desk.check("reated" in str(created["orderText"]), f"the chip doesn't say Created: {created}")
            desk.shot("created")
            page.click("#side-order")
            desk.wait_for("() => document.getElementById('side-order').getAttribute('aria-pressed') === 'false'",
                          "the order chip did not turn back")

            page.click("#side-unpack")
            desk.wait_for("() => !document.getElementById('side-unpack-scope').hidden"
                          " && document.querySelectorAll('#side-cards > li[data-unpack-thread]').length > 0",
                          "Unpacked didn't offer its scope controls over unpacked threads")
            unpacked = measure(desk, "unpacked")
            desk.shot("unpacked")
            names = ("unpack", "main", "order", "all", "lastk", "k")
            controls_clear(desk, unpacked, names, "unpacked")
            desk.check(box(unpacked, "k")["height"] >= 44 if touch else box(unpacked, "k")["height"] >= 28,
                       f"the K field lost its tap height: {unpacked}")
            glass = box(unpacked, "glass")
            desk.check(all(box(unpacked, name)["right"] <= glass["left"] + 1
                           or box(unpacked, name)["top"] >= glass["bottom"] - 1 for name in names),
                       f"a heading control stands under the search glass: {unpacked}")
            if phone:
                desk.check(lines([box(unpacked, name) for name in names]) <= 2,
                           f"the unpacked heading takes a third line: {unpacked}")
                desk.check(box(unpacked, "heading")["height"] <= 100,
                           f"the unpacked heading leaves blank room above the cards: {unpacked}")
            else:
                desk.check(box(unpacked, "scope")["top"] >= box(unpacked, "order")["bottom"] - 1,
                           f"the desk lost the scope's own line: {unpacked}")
            page.click("#side-unpack")
            desk.wait_for("() => document.getElementById('side-unpack-scope').hidden",
                          "the list did not pack again")

            # A search open with nothing typed, then one whose bucket chips
            # stand: the blank row lived between that panel and the title.
            page.click("#search-toggle")
            desk.wait_for("() => !document.getElementById('search-field').hidden", "the search did not open")
            measure(desk, "search open")
            desk.shot("search-open")
            page.fill("#search-field", "lantern")
            desk.wait_for("() => { const row = document.getElementById('search-bucket-row');"
                          " return row && !row.hidden && !document.getElementById('search-bucket-main').hidden"
                          " && document.getElementById('search-bucket-main').textContent.startsWith('2 in main'); }",
                          "the bucket chips never stood under the bar")
            searched = measure(desk, "search with chips")
            desk.shot("search-chips")
            desk.check(int(str(searched["bucketRows"])) >= 1, f"no bucket row stands: {searched}")
            desk.check(str(searched["notedRows"]) == str(searched["bucketRows"]),
                       f"the head room isn't sized from the panel as drawn: {searched}")
            desk.check(str(searched["countForm"]) == "",
                       f"the cards' count wears the long form: {searched}")
            desk.notes.append(
                f"packed {box(packed, 'heading')['height']:.0f}px, unpacked "
                f"{box(unpacked, 'heading')['height']:.0f}px, search panel "
                f"{searched['bucketRows']} row(s) with "
                f"{box(searched, 'heading')['top'] - chrome_bottom(searched):.1f}px above the heading")

            if label == "phone-360-dark":
                # Larger type wraps the panel to three rows here. The room
                # grows with it, so the panel clears the heading.
                style = page.add_style_tag(content="html { font-size: 130% !important; }")
                desk.wait_for("() => document.getElementById('screen-main')"
                              ".getAttribute('data-bucket-rows') === '3'",
                              "the panel's third row at 130% type was never measured")
                bigger = measure(desk, "search at 130% type")
                desk.shot("search-130")
                desk.notes.append(f"130% type: {bigger['bucketRows']} chip rows, heading clear")
                style.evaluate("node => node.remove()")
                desk.wait_for("() => document.getElementById('screen-main')"
                              ".getAttribute('data-bucket-rows') === '2'",
                              "the room kept the third row after the type came back")
                measure(desk, "search back at ordinary type")

            if label == "phone-460-dark":
                # A rotation (or any resize) redraws no search here, so the
                # panel itself has to say that it wrapped again.
                page.set_viewport_size({"width": 360, "height": 800})
                desk.wait_for("() => document.getElementById('screen-main')"
                              ".getAttribute('data-bucket-rows') === '2'",
                              "narrowing the window never re-measured the panel")
                measure(desk, "narrowed under the search")
                desk.shot("search-narrowed")
                page.set_viewport_size({"width": width, "height": height})
                desk.wait_for("() => document.getElementById('screen-main')"
                              ".getAttribute('data-bucket-rows') === '1'",
                              "widening the window kept the wrapped row's room")
                measure(desk, "widened again under the search")
                desk.notes.append("a resize wraps and unwraps the panel, and the room follows it")

            page.click("#search-close")
            desk.wait_for("() => document.getElementById('search-field').hidden", "the search did not close")
            measure(desk, "closed again")

            if label == "phone-393-dark":
                # The owner's own route: search in All, where older hits give
                # the count its long form and its own line, then carry that
                # search into the thread list.
                page.select_option("#thread-select", "flat")
                desk.settled()
                page.click("#search-toggle")
                page.fill("#search-field", "lantern")
                desk.wait_for("() => document.getElementById('search-count')"
                              ".getAttribute('data-form') === 'found'",
                              "All never gave the count its long form")
                page.select_option("#thread-select", "threads")
                desk.wait_for("() => document.getElementById('screen-main')"
                              ".getAttribute('data-columns') === 'list'"
                              " && !document.getElementById('search-bucket-row').hidden",
                              "the search did not carry into the thread list")
                carried = measure(desk, "search carried in from All")
                desk.shot("search-carried")
                desk.check(str(carried["countForm"]) == "",
                           f"the long form followed the search into the cards: {carried}")
                desk.check(box(carried, "bar")["bottom"] <= box(carried, "bucket")["top"] + 1,
                           f"the search bar grew into the bucket panel: {carried}")
                desk.notes.append("a search carried in from All keeps the short count's line")
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{label} at {width}x{height}: " + "; ".join(desk.notes)
    finally:
        api.answers.set()
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def phone_scrolled_legs(desk: Desk) -> None:
    """The list on its own: the chips wrap and unwrap under a reader who scrolled."""
    page = desk.page
    page.click("#search-toggle")
    desk.wait_for("() => !document.getElementById('search-field').hidden", "the search did not open")
    ask(desk, "beacon steady", 0, 1)

    # The blocker itself. Dropping a word brings the server's older hits
    # into the counts, the chips wrap onto a second row, and the room
    # grows outside the scroller — the whole window slides down, which a
    # hold measured inside that window can't even see.
    scroll_list(desk, 300)
    before = scrolled_state(desk, "beacon03")
    card_whole(desk, before, "scrolled under one chip row")
    desk.check(before["notedRows"] == "1" and int(number(before, "chipRows")) == 1,
               f"the small counts aren't on one chip row: {before}")
    desk.shot("scrolled-one-row")
    ask(desk, "beacon", 50, 2)
    wrapped = scrolled_state(desk, "beacon03")
    desk.check(int(number(wrapped, "chipRows")) == 2, f"the chips never wrapped: {wrapped}")
    card_still(desk, before, wrapped, "the counts wrapped the chips to two rows")
    desk.shot("scrolled-two-rows")
    ask(desk, "beacon steady", 0, 1)
    unwrapped = scrolled_state(desk, "beacon03")
    desk.check(int(number(unwrapped, "chipRows")) == 1, f"the chips never unwrapped: {unwrapped}")
    card_still(desk, wrapped, unwrapped, "the counts unwrapped the chips to one row")
    desk.shot("scrolled-unwrapped")
    desk.notes.append(
        f"a scrolled card held {number(before, 'cardTop'):.1f}px through one row to two "
        f"and back, the window moving {abs(number(wrapped, 'sideTop') - number(before, 'sideTop')):.1f}px")

    # At the foot in both directions, which is where pricing the padding
    # instead of measuring what the content did would go wrong: a room
    # that shrinks there is absorbed by the browser's own clamp, and one
    # that grows leaves the reader a row above the newest card.
    scroll_list(desk, "foot")
    foot = scrolled_state(desk, "beacon23")
    card_whole(desk, foot, "at the foot under one chip row")
    desk.check(number(foot, "scrollHeight") - number(foot, "clientHeight")
               - number(foot, "scrollTop") <= 2, f"the list isn't at its foot: {foot}")
    ask(desk, "beacon", 50, 2)
    grown = scrolled_state(desk, "beacon23")
    card_still(desk, foot, grown, "the room grew under a reader at the foot")
    desk.check(number(grown, "scrollHeight") - number(grown, "clientHeight")
               - number(grown, "scrollTop") <= 2,
               f"the reader was left above the foot the room grew away from: {grown}")
    desk.shot("scrolled-foot-two-rows")
    ask(desk, "beacon steady", 0, 1)
    shrunk = scrolled_state(desk, "beacon23")
    card_still(desk, grown, shrunk, "the room shrank under a reader at the foot")
    desk.check(number(shrunk, "scrollHeight") - number(shrunk, "clientHeight")
               - number(shrunk, "scrollTop") <= 2,
               f"the clamp was counted twice and the reader left the foot: {shrunk}")
    desk.notes.append("the foot stayed the foot as the room grew and shrank")

    # At the very top there's no hold, as Main has none: the heading and
    # the first card lay out below the panel, wherever that puts them.
    scroll_list(desk, 0)
    top = scrolled_state(desk, "beacon00")
    desk.check(number(top, "scrollTop") <= 0.5, f"the list isn't at its top: {top}")
    ask(desk, "beacon", 50, 2)
    topped = scrolled_state(desk, "beacon00")
    desk.check(abs(number(topped, "sideTop") - number(top, "sideTop")) >= 40,
               f"the window never moved at the top, so nothing was proved: {top} then {topped}")
    desk.check(number(topped, "scrollTop") <= 0.5,
               f"a reader at the top was scrolled into the list: {topped}")
    desk.check(number(topped, "cardTop") >= number(topped, "sideTop") - 1,
               f"the first card stands under the panel: {topped}")
    desk.shot("top-two-rows")

    # Near the top, a room that shrinks by more than the reader had
    # scrolled clamps at the top. That's the list's own end, not a hold
    # anyone can keep, and the walk says so instead of asking for more.
    scroll_list(desk, 20)
    ask(desk, "beacon steady", 0, 1)
    clamped = scrolled_state(desk, "beacon00")
    desk.check(number(clamped, "scrollTop") <= 0.5,
               f"near the top the shrinking room didn't clamp at the top: {clamped}")
    desk.notes.append("at the top the list stays there, and near it the clamp wins")

    # A query nothing loaded matches drops the room at the key that typed
    # it. No card stands to hold there — the query took them all — so
    # this leg proves the room goes and the empty list is left alone,
    # never that a card stayed.
    scroll_list(desk, 300)
    page.fill("#search-field", "zzznothing")
    desk.wait_for("() => !document.getElementById('screen-main').hasAttribute('data-bucket-head')"
                  " && document.getElementById('search-bucket-row').hidden",
                  "a query with no loaded hits kept the bucket room")
    desk.settled()
    empty = scrolled_state(desk, "beacon03")
    desk.check(not empty["head"] and int(number(empty, "cards")) == 0
               and number(empty, "scrollTop") <= 0.5,
               f"the room or the cards stayed for a query nothing matches: {empty}")
    ask(desk, "beacon steady", 0, 1)

    # The room first reserved, under a reader who scrolled the list with
    # the bar open and nothing typed yet: the same hold, on the change
    # that adds the whole head rather than a row of it.
    page.click("#search-close")
    desk.wait_for("() => document.getElementById('search-field').hidden", "the search did not close")
    page.click("#search-toggle")
    desk.wait_for("() => !document.getElementById('search-field').hidden", "the search did not reopen")
    desk.settled()
    scroll_list(desk, 300)
    bare = scrolled_state(desk, "beacon03")
    card_whole(desk, bare, "scrolled with the bar open and nothing typed")
    desk.check(not bare["head"], f"the room already stood before anything was typed: {bare}")
    ask(desk, "beacon steady", 0, 1)
    reserved = scrolled_state(desk, "beacon03")
    desk.check(bool(reserved["head"]), f"the room never stood: {reserved}")
    card_still(desk, bare, reserved, "the first counts reserved the room")
    desk.shot("scrolled-room-reserved")
    desk.notes.append("reserving the room in the first place held the card too")


def two_column_scrolled_legs(desk: Desk) -> None:
    """Two columns: the side column carries no bucket padding, so nothing may move it."""
    page = desk.page
    page.click("#search-toggle")
    desk.wait_for("() => !document.getElementById('search-field').hidden", "the search did not open")
    desk.settled()
    scroll_list(desk, 300)
    before = scrolled_state(desk, "beacon03")
    card_whole(desk, before, "two columns, scrolled with nothing typed")
    desk.check(before["columns"] == "two" and number(before, "sidePadding") == 0,
               f"this isn't two columns with an unpadded side column: {before}")
    # The room stands and then the counts grow, both of them real head
    # changes in Main. A hold that priced the padding instead of
    # measuring what the content did would scroll the cards here by a
    # room they never had.
    ask(desk, "beacon steady", 0, 1)
    reserved = scrolled_state(desk, "beacon03")
    desk.check(bool(reserved["head"]), f"the room never stood in Main: {reserved}")
    ask(desk, "beacon", 50, 1)
    counted = scrolled_state(desk, "beacon03")
    for where, after in (("two columns, the room reserved", reserved),
                         ("two columns, the counts grown", counted)):
        card_still(desk, before, after, where, window_moved=False)
        desk.check(abs(number(after, "sideTop") - number(before, "sideTop")) <= 1
                   and abs(number(after, "scrollTop") - number(before, "scrollTop")) <= 1
                   and number(after, "sidePadding") == 0,
                   f"{where}: the side column moved for a room it doesn't carry: "
                   f"{before} then {after}")
    desk.shot("two-columns-counted")
    desk.notes.append("two columns didn't move the cards for Main's room")


def scrolled_walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int,
                  height: int, touch: bool) -> str:
    api = ScrolledApi()
    server, thread, url = serve(api, fixture.WEB_ROOT)
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-scrolled-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme="dark",
                has_touch=touch, is_mobile=touch)
            browser_waits.hot_host_timeouts(context)
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, f"thread-heading-{label}", width, height)
            page.goto(url, wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            page.select_option("#thread-select", "threads")
            desk.wait_for("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list'"
                          f" && document.querySelectorAll('#side-cards > li[data-card]').length === {BEACON_THREADS}",
                          "the view picker did not show the long thread list")
            if not touch:
                page.select_option("#thread-select", "columns")
                desk.wait_for("() => document.getElementById('screen-main')"
                              ".getAttribute('data-columns') === 'two'"
                              f" && document.querySelectorAll('#side-cards > li[data-card]').length === {BEACON_THREADS}",
                              "the view picker did not show two columns")
            desk.settled()
            if touch:
                phone_scrolled_legs(desk)
            else:
                two_column_scrolled_legs(desk)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{label} at {width}x{height}: " + "; ".join(desk.notes)
    finally:
        api.answers.set()
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per state into")
    parser.add_argument("--size", choices=[size[0] for size in SIZES]
                        + [size[0] for size in SCROLLED], action="append",
                        help="walk only at these sizes, repeatable (default: all of them)")
    args = parser.parse_args()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit("Python Playwright is required: python3 -m pip install --user playwright && "
                         "python3 -m playwright install chromium") from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, scheme, touch in SIZES:
            if args.size and label not in args.size:
                continue
            report.append(walk(playwright.chromium, args, label, width, height, scheme, touch))
        for label, width, height, touch in SCROLLED:
            if args.size and label not in args.size:
                continue
            report.append(scrolled_walk(playwright.chromium, args, label, width, height, touch))
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
