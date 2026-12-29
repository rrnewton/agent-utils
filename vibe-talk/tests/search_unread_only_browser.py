#!/usr/bin/env python3
"""Search keeps only what's unread, laid out for real in every column the bar gets.

`#3506 mobile-search-unread-only` (owner UI P0 179). The fake-DOM
suite decides which rows the toggle keeps; this is about the bar it has to
live in, which was already full, and about everything that hangs under
that bar once words are typed. Two cold reviews found what a walk at a
few phone widths, measuring only the untyped bar, couldn't see: a
dragged 300px Main column wrapped the X onto a third row because the
count still hid by window width, typed searches left a 54px blank under
a one-row bucket panel from 481 to 719px while the long count grew the
bar into that panel, the panel stood over the hung discs on every typed
phone, the Links menu was priced as the one row of pills it replaced,
and the call view paid for a second row it never takes. So this walks
typed and untyped legs, and it measures the whole stack — bar, menu,
discs, panel, then the list or the heading — with the gap under the
chrome bounded, whichever pieces are standing.

The matrix isn't a cross-product. The untyped week still covers the
regime boundaries and both themes where the owner reads, because that's
where the discs and the X change places. The typed legs then take each
interaction once, at the widths where it can break: the lantern search
(real older hits, so the long count really stands) resized through a
260px column, phones, 481, 600, 719 and 720 in Main and over the thread
list, since resizing is itself how a reader reaches those columns;
Links with its menu and then its kind chips where discs hang and where
they don't; 150% type at a phone, 600 and the 719/720 boundary; a
scrolled Main list and a scrolled thread list whose delayed server
answer grows the count's line and wraps the chips, with the row and the
card held where they stood; two columns at the permitted 30% split; the
call view untyped, typed and with Links; and a label with Whole threads
under the toggle, in both states.

  Main untyped: a week where all but three agent messages are dealt with
  -> the search glass -> every control inside the column, overlapping
  nothing, 44px targets -> a real press at the foot of the list, where a
  waiting row still stands in the frame -> the list at its top, the room
  above the first row the chrome's own and no more -> "engine" narrows
  those, measured again -> the toggle off gives them back;
  the thread list and two columns as before, cards and all;
  typed, call and composition legs as above, each guarding its own
  premise — the words in the field, the chips standing on the rows
  claimed, Links really on, the list really scrolled — because a
  geometry check over a state that never happened proves nothing.

The report prints the column, the field and the head gap at each size, so a
regime that drifts says by how much. Pass --web-root DIR to run it against
another copy of the page, and --screenshots DIR to keep a PNG of the toggle
on in each leg. Run against the page before this delta, the typed legs
fail at the dragged column and the 600px blank, which is the point.
"""

from __future__ import annotations

import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal, TypedDict, cast

import search_dates_browser as week
from bookmark_browser import TOKEN, check, serve
import page_sources
import browser_waits
import offline_cache_browser as offline
import whole_threads_browser as whole
import search_bucket_pinned_browser as pinned

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, Page, Playwright

# (label, width, height, touch, theme). Every width where the bar changes
# shape stands on both sides of its change: the tight discs at 380, Whose
# hung through 410 (401 is where the head room was counted twice), the tablet and
# narrowed-desk band that ran off the screen, and 719 against 720, where
# the one line returns. Both themes where the owner reads. The cramped
# and narrowest columns are the typed legs', where the count matters.
SIZES = (
    ("phone360", 360, 780, True, "dark"),
    ("phone380", 380, 820, True, "dark"),
    ("phone", 393, 852, True, "dark"),
    ("phone-light", 393, 852, True, "light"),
    ("phone401", 401, 870, True, "dark"),
    ("phone405", 405, 880, True, "dark"),
    ("phone412", 412, 915, True, "dark"),
    ("tablet481", 481, 900, True, "dark"),
    ("tablet567", 567, 900, True, "dark"),
    ("tablet600", 600, 900, True, "dark"),
    ("narrow719", 719, 900, False, "dark"),
    ("narrow720", 720, 900, False, "dark"),
    ("desk", 1280, 800, False, "dark"),
    ("desk-light", 1280, 800, False, "light"),
)

# The thread list where its heading and the bar share a column, and two
# columns where they don't.
LIST_SIZES = ((360, 780, True), (405, 880, True), (481, 900, True), (600, 900, True))
TWO_SIZES = ((1000, 800), (1280, 800))

# The agent messages still waiting, by index into week.SCRIPT: the engine
# logs (16), the resumed canary (20) and the flaky test (26). Everything
# else is dismissed on the server, and the owner's own messages start read
# on the page, so three rows are the whole unread listing.
WAITING = (16, 20, 26)

CONTROLS = (
    "search-dates", "search-unread-only", "search-entire-threads", "author-filter",
    "links-filter", "labels-button", "search-toggle", "goto-message-open", "search-close",
)

Box = dict[str, float]


class Card(TypedDict):
    id: str
    read: bool
    box: Box


class Chip(TypedDict):
    hidden: bool
    text: str
    box: Box | None


class Measured(TypedDict):
    controls: dict[str, Box | None]
    bar: Box
    field: Box
    pressed: str
    label: str
    title: str
    anchor: Box
    column: int
    regime: list[str]
    columns: str | None
    scroll: Box
    scrollTop: float
    paddingTop: float
    heading: Box | None
    headingTitle: Box | None
    headingText: str
    cards: list[Card]
    firstRow: Box | None
    pressable: bool
    chip: Chip
    count: str
    rows: list[str]
    width: int
    bucket: Box | None
    bucketChips: list[Chip]
    kinds: Box | None
    kindsChips: Box | None
    countBox: Box | None
    form: str
    countLine: bool
    bucketRows: str | None
    sideTop: float
    scrollPaddingTop: float
    paneVoice: Box | None
    query: str
    chipPointer: str


BAR_JS = """(controls) => {
  const box = (node) => {
    if (!node || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height};
  };
  const button = document.getElementById('search-unread-only');
  const chip = document.getElementById('search-unread-chip');
  const at = box(button);
  const hit = at && document.elementFromPoint((at.left + at.right) / 2, (at.top + at.bottom) / 2);
  return {
    controls: Object.fromEntries(controls.map((id) => [id, box(document.getElementById(id))])),
    bar: box(document.getElementById('search-float')),
    field: box(document.getElementById('search-field')),
    pressed: button.getAttribute('aria-pressed'),
    label: button.getAttribute('aria-label'),
    title: button.getAttribute('title'),
    anchor: box(document.getElementById('channel-freshness-anchor')),
    column: document.getElementById('channel-freshness-anchor').clientWidth,
    regime: ['data-search-rows', 'data-search-hung', 'data-search-tight',
               'data-search-cramped', 'data-search-narrowest']
      .filter((name) => document.getElementById('screen-main').hasAttribute(name)),
    columns: document.getElementById('screen-main').getAttribute('data-columns'),
    scroll: box(document.getElementById('scroll-area')),
    scrollTop: document.getElementById('scroll-area').scrollTop,
    paddingTop: parseFloat(getComputedStyle(document.getElementById('scroll-area')).paddingTop),
    heading: box(document.getElementById('side-heading')),
    headingTitle: box(document.getElementById('side-title')),
    headingText: document.getElementById('side-title').textContent.trim(),
    cards: [...document.querySelectorAll('#side-cards > li')]
      .filter((li) => li.getClientRects().length)
      .map((li) => ({id: li.getAttribute('data-id'), read: li.hasAttribute('data-thread-read'),
                     box: box(li)})),
    firstRow: box([...document.querySelectorAll('#discord-log > li[data-id]')]
      .find((li) => li.getClientRects().length)),
    pressable: Boolean(hit && button.contains(hit)),
    chip: {hidden: chip.hidden, text: chip.textContent, box: box(chip)},
    count: document.getElementById('search-count').textContent,
    rows: [...document.querySelectorAll('#discord-log > li[data-id]')]
      .filter((li) => li.getClientRects().length).map((li) => li.dataset.id),
    width: window.innerWidth,
    bucket: box(document.getElementById('search-bucket-row')),
    bucketChips: [...document.querySelectorAll('#search-bucket-row > *')]
      .filter((n) => n.getClientRects().length)
      .map((n) => ({hidden: n.hidden, text: n.textContent.trim(), box: box(n)})),
    kinds: box(document.getElementById('link-kinds')),
    kindsChips: box(document.getElementById('link-kind-chips')),
    countBox: box(document.getElementById('search-count')),
    form: document.getElementById('search-count').getAttribute('data-form') || '',
    countLine: document.getElementById('screen-main').hasAttribute('data-search-count-line'),
    bucketRows: document.getElementById('screen-main').getAttribute('data-bucket-rows'),
    sideTop: document.getElementById('side-scroll').scrollTop,
    scrollPaddingTop: parseFloat(getComputedStyle(document.getElementById('scroll-area')).scrollPaddingTop),
    paneVoice: box(document.getElementById('pane-voice')),
    query: document.getElementById('search-field').value,
    chipPointer: getComputedStyle(chip).pointerEvents,
  };
}"""


class UnreadApi(week.WeekApi):
    """The week, with all but `WAITING` dismissed on the server."""

    def __post_init__(self) -> None:
        super().__post_init__()
        self.dismissed = {
            str(m["id"]) for i, m in enumerate(self.messages) if i not in WAITING
        }


def settled(page: Page) -> None:
    page.evaluate(
        "() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))"
    )


def measured(page: Page) -> Measured:
    return cast(Measured, page.evaluate(BAR_JS, list(CONTROLS)))


def until(page: Page, script: str, why: str, seconds: float = 10) -> None:
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline and not page.evaluate(script):
        page.wait_for_timeout(25)
    check(bool(page.evaluate(script)), why)


def press(page: Page, selector: str, touch: bool) -> None:
    box = page.locator(selector).bounding_box()
    check(box is not None, f"{selector} is not on the screen")
    if box is None:
        return
    x, y = box["x"] + box["width"] / 2, box["y"] + box["height"] / 2
    if touch:
        page.touchscreen.tap(x, y)
    else:
        page.mouse.click(x, y)
    settled(page)


def overlaps(a: dict[str, float], b: dict[str, float]) -> bool:
    return (min(a["right"], b["right"]) - max(a["left"], b["left"]) > 1
            and min(a["bottom"], b["bottom"]) - max(a["top"], b["top"]) > 1)


def check_bar(label: str, now: Measured, expected: set[str], when: str,
              field_floor: float = 150) -> dict[str, Box]:
    """Every control the bar owes stands inside its column, overlapping nothing.

    The column is the bound, never the window: in two columns a control can
    be well inside the window and still be standing on the thread list.
    """
    controls: dict[str, Box] = {name: box for name, box in now["controls"].items() if box is not None}
    check(set(controls) == expected,
          f"{label}: {when} the bar holds {sorted(controls)}, not {sorted(expected)}")
    anchor = now["anchor"]
    for name, box in controls.items():
        check(anchor["left"] - 1 <= box["left"] and box["right"] <= anchor["right"] + 1,
              f"{label}: {when} {name} leaves its column: {box} vs {anchor}")
        for other, theirs in controls.items():
            if other > name:
                check(not overlaps(box, theirs),
                      f"{label}: {when} {name} overlaps {other}: {box} vs {theirs}")
    field = now["field"]
    check(field is not None and anchor["left"] - 1 <= field["left"]
          and field["right"] <= anchor["right"] + 1,
          f"{label}: {when} the field leaves its column: {field} vs {anchor}")
    # A field a reader can type a word into. The one line returns at 720px
    # of column beside the count, larger type included; below that the bar
    # takes rows. The call's one line is the exception its leg names.
    check(field["width"] >= field_floor,
          f"{label}: {when} the field is {field['width']:.0f}px in a {now['column']}px column")
    bar, close = now["bar"], controls["search-close"]
    check(bar["top"] - 1 <= close["top"] and close["bottom"] <= bar["bottom"] + 1,
          f"{label}: {when} the X left the bar: {close} vs {bar}")
    check(abs(close["top"] - controls["goto-message-open"]["top"]) <= 8,
          f"{label}: {when} the X wrapped onto a row of its own: {close}")
    # The regime is the column's, said in the stylesheet's own terms.
    column = now["column"]
    wanted = (["data-search-rows"] if column < 720 else []) \
        + (["data-search-hung"] if column <= 410 else []) \
        + (["data-search-tight"] if column <= 380 else []) \
        + (["data-search-cramped"] if column <= 340 else []) \
        + (["data-search-narrowest"] if column <= 290 else [])
    check(now["regime"] == wanted,
          f"{label}: a {column}px column is in {now['regime']}, not {wanted}")
    # Every toggle keeps the bar's 44px target. The glass's disc is smaller
    # by design, with its 48px hit drawn as nothing around it, and Go to
    # message keeps the size it had before it stopped growing in rem,
    # because those pixels are what let the row fit at 412px.
    for name, box in controls.items():
        floor = 35.5 if name == "search-toggle" else 37.5 if name == "goto-message-open" else 43.5
        check(box["width"] >= floor and box["height"] >= floor,
              f"{label}: {when} {name} isn't a thumb's target: {box}")
    return controls


def at_the_top(page: Page, label: str) -> tuple[Measured, float]:
    """The list scrolled to its top, and the blank room above its head.

    Head room can't be seen from the foot, which is where a press leaves the
    reader: 401-410px carried about 100px of it and no walk said so. The
    room the list owes is the bar's foot, or the hung discs' where they
    hang, plus the small gap the sheet asks for — measured 5.6px in every
    regime, so anything past a dozen is room counted twice.
    """
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    settled(page)
    now = measured(page)
    check(now["scrollTop"] == 0, f"{label}: the list wouldn't go to its top")
    controls: dict[str, Box] = {name: box for name, box in now["controls"].items() if box is not None}
    foot = max([now["bar"]["bottom"]] + [box["bottom"] for box in controls.values()])
    gap = now["scroll"]["top"] + now["paddingTop"] - foot
    check(-1 <= gap <= 12,
          f"{label}: {gap:.1f}px of blank head room under a bar ending at {foot:.1f} "
          f"(scroll {now['scroll']}, padding {now['paddingTop']})")
    first = now["firstRow"]
    check(first is not None and first["top"] >= foot - 1 and first["top"] < 400,
          f"{label}: the first waiting row stands at {first}, under a bar ending at {foot:.1f}")
    return now, gap


def check_chrome(label: str, now: Measured, when: str, content: float) -> tuple[float, float]:
    """The stack under the bar, and the gap under whichever pieces stand.

    Nothing may stand on anything else, and the content has to start
    within a small gap of the chrome's foot. That second bound is the one
    with teeth: a panel over the discs and a blank row under a panel are
    the same mistake seen from two sides, and neither is visible to a
    check that only asks whether the first result clears the bar. The
    bucket room carries a few pixels of slack past the panel at 150%
    type, so the bound is a little past a dozen; a blank chip row is 46px
    and a counted-twice disc is 44.
    """
    controls: dict[str, Box] = {n: b for n, b in now["controls"].items() if b is not None}
    pieces: dict[str, Box] = {"bar": now["bar"]}
    if now["kinds"] is not None:
        pieces["Links menu"] = now["kinds"]
    if now["bucket"] is not None:
        pieces["bucket panel"] = now["bucket"]
    for name, box in pieces.items():
        if name == "bar":
            continue
        for other, theirs in {**pieces, **controls}.items():
            if other != name:
                check(not overlaps(box, theirs),
                      f"{label}: {when} the {name} stands on {other}: {box} vs {theirs}")
        anchor = now["anchor"]
        check(anchor["left"] - 1 <= box["left"] and box["right"] <= anchor["right"] + 1,
              f"{label}: {when} the {name} leaves its column: {box} vs {anchor}")
    if now["bucket"] is not None:
        chips = [c["box"] for c in now["bucketChips"] if c["box"] is not None]
        check(bool(chips), f"{label}: {when} the bucket panel stands with no chips in it")
        tops: list[float] = []
        for chip in chips:
            if not any(abs(chip["top"] - top) <= 2 for top in tops):
                tops.append(chip["top"])
        check(now["bucketRows"] == str(len(tops)),
              f"{label}: {when} the chips take {len(tops)} rows and the room says {now['bucketRows']}")
    foot = max([b["bottom"] for b in pieces.values()] + [b["bottom"] for b in controls.values()])
    gap = content - foot
    check(-1 <= gap <= 16,
          f"{label}: {when} {gap:.1f}px between the chrome ending at {foot:.1f} and the content "
          f"at {content:.1f} (bar {now['bar']}, kinds {now['kinds']}, bucket {now['bucket']})")
    return foot, gap


def main_at_the_top(page: Page, label: str, when: str, expected: set[str],
                    field_floor: float = 150) -> tuple[Measured, float, float]:
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    settled(page)
    now = measured(page)
    check(now["scrollTop"] == 0, f"{label}: {when} the list wouldn't go to its top")
    # The stack first, so a failure names the geometry rather than a
    # target that happened to be measured before it.
    foot, gap = check_chrome(label, now, when, now["scroll"]["top"] + now["paddingTop"])
    check_bar(label, now, expected, when, field_floor)
    check(abs(now["scrollPaddingTop"] - now["paddingTop"]) <= 1,
          f"{label}: {when} a result scrolled into view parks at {now['scrollPaddingTop']} "
          f"where the head room is {now['paddingTop']}")
    first = now["firstRow"]
    if first is not None:
        check(first["top"] >= foot - 1,
              f"{label}: {when} the first result stands at {first['top']:.1f}, under chrome to {foot:.1f}")
    return now, foot, gap


def walk(page: Page, label: str, touch: bool, shots: Path | None, width: int) -> str:
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    until(page, f"() => document.querySelectorAll('#discord-log > li[data-id]').length === {len(week.SCRIPT)}",
          f"{label}: the channel did not open with the week in it")
    settled(page)
    press(page, "#search-toggle", touch)
    page.wait_for_selector("#search-unread-only", state="visible", timeout=10_000)
    settled(page)

    now = measured(page)
    controls = check_bar(label, now, set(CONTROLS), "open,")
    button = controls["search-unread-only"]
    check(button["width"] >= 43.5 and button["height"] >= 43.5,
          f"{label}: Unread only isn't a thumb's target: {button}")
    check(now["pressable"], f"{label}: something stands over Unread only")
    check(now["pressed"] == "false" and now["label"] == "Unread only"
          and now["title"] == "Unread only: show only what you haven't dealt with.",
          f"{label}: the button off says {now['pressed']!r} {now['label']!r} {now['title']!r}")

    waiting = [week.message_id(i) for i in WAITING]
    press(page, "#search-unread-only", touch)
    until(page, "() => document.getElementById('search-unread-only').getAttribute('aria-pressed') === 'true'",
          f"{label}: the press didn't turn Unread only on")
    settled(page)
    now = measured(page)
    check(now["rows"] == waiting, f"{label}: the unread listing is {now['rows']}, not {waiting}")
    check(now["count"] == f"3 of {len(week.SCRIPT)} loaded",
          f"{label}: the count says {now['count']!r}")
    check(now["chip"]["text"] == "Unread only" and not now["chip"]["hidden"],
          f"{label}: the press left no chip naming the state: {now['chip']}")
    chip = now["chip"]["box"]
    check(chip is not None and 0 <= chip["left"] and chip["right"] <= width + 1,
          f"{label}: the chip runs off the screen: {chip}")
    # The transient chip can lie over a seam or a heading for its second
    # and a half, as Whose's does; it takes no press, so what it covers is
    # still the reader's to tap, and the stills wait it out.
    check(now["chipPointer"] == "none", f"{label}: the transient chip takes presses")
    # The press landed at the foot of the week, which is where opening the
    # channel left the reader and where the scene's own stills don't look:
    # a waiting row has to stand in the frame, not merely exist somewhere
    # above a list the hold kept tall.
    in_frame = page.evaluate("""() => {
      const a = document.getElementById('scroll-area').getBoundingClientRect();
      return [...document.querySelectorAll('#discord-log > li[data-id]')]
        .filter((n) => n.getClientRects().length)
        .map((n) => { const r = n.getBoundingClientRect();
          return Math.max(0, Math.min(r.bottom, a.bottom) - Math.max(r.top, a.top)); });
    }""")
    check(max(in_frame, default=0) >= 40,
          f"{label}: the press at the foot left {in_frame} of the waiting rows in the frame")
    # Exact, because "on" is inside "Unread only" itself: a looser check
    # here passed with the state never said at all.
    check(now["pressed"] == "true"
          and now["label"] == "Unread only: on. Press to show everything"
          and now["title"] == ("Unread only: showing only what you haven't dealt with. "
                               "Press to show everything."),
          f"{label}: the button on says {now['pressed']!r} {now['label']!r} {now['title']!r}")
    # The count standing is what pushes the calendar onto the toggles' row,
    # so this is the moment the X used to wrap.
    check_bar(label, now, set(CONTROLS), "under the count,")
    # ...and the head of the list, where the room for all of it is paid.
    now, gap = at_the_top(page, label)
    first = now["firstRow"]
    assert first is not None
    report = (f"column {now['column']}px, bar {now['bar']['height']:.0f}px, "
                f"field {now['field']['width']:.0f}px, head gap {gap:.1f}px, "
                f"first row {first['top']:.0f}px")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-search-unread-only.png"))

    # Words narrow the waiting rows; the read engine messages stay away.
    page.fill("#search-field", "engine")
    until(page, "() => document.getElementById('search-count').textContent.startsWith('1 of ')",
          f"{label}: typing under Unread only never settled to the waiting engine message")
    settled(page)
    now = measured(page)
    check(now["rows"] == [week.message_id(16)],
          f"{label}: a typed search brought a read engine message back: {now['rows']}")
    check(now["query"] == "engine", f"{label}: the words aren't in the field: {now['query']!r}")
    # The bar after typing, which this walk used to walk past: the count
    # the words brought is exactly what can wrap the X or move the head.
    main_at_the_top(page, label, "typed engine,", set(CONTROLS))
    # NEGATIVE CONTROL: off again, the same words find every engine message.
    press(page, "#search-unread-only", touch)
    settled(page)
    now = measured(page)
    check(len(now["rows"]) > 1 and week.message_id(16) in now["rows"],
          f"{label}: turning it off didn't give the read hits back: {now['rows']}")
    check(now["pressed"] == "false" and now["label"] == "Unread only",
          f"{label}: the button kept saying it was on: {now['pressed']!r} {now['label']!r}")
    return f"3 unread of {len(week.SCRIPT)}, 1 engine, {len(now['rows'])} engine off; {report}"

class CardsApi(whole.WholeApi):
    """Two threads: alpha's root dealt with and its replies waiting, beta dealt with whole.

    Alpha is the card that has to stand — a thread isn't read while a reply
    is waiting, however its root stands — and beta is the one the press
    takes away. The plain channel note is dealt with too, so Main counts
    two waiting of its four.
    """

    def timeline(self, query: dict[str, list[str]]) -> offline.Json:
        answer = super().timeline(query)
        held = answer.get("dismissed")
        answer["dismissed"] = list(dict.fromkeys(
            [*(held if isinstance(held, list) else []), "210", "213", "214", "216"]))
        return answer


LIST_CONTROLS = {"search-unread-only", "search-entire-threads", "search-toggle",
                 "goto-message-open", "search-close"}


def heading_clear(label: str, now: Measured, when: str) -> None:
    """Nothing of the bar stands on the thread list's heading or its title.

    The title is what the hung disc covered at 360px, and the heading's own
    chips are what a taller bar would take next, so both are asked about by
    name rather than by a spacing number: how tall that heading stands is
    being fixed beside this (`#3508 mobile-thread-list-blank`), and this
    check has to hold whichever way that lands.
    """
    heading, title = now["heading"], now["headingTitle"]
    check(heading is not None and title is not None,
          f"{label}: {when} the thread list has no heading: {heading} {title}")
    if heading is None or title is None:
        return
    check(now["headingText"] == "Thread list",
          f"{label}: {when} the heading says {now['headingText']!r}")
    standing = {"bar": now["bar"], **{n: b for n, b in now["controls"].items() if b is not None}}
    if now["bucket"] is not None:
        standing["bucket panel"] = now["bucket"]
    if now["kinds"] is not None:
        standing["Links menu"] = now["kinds"]
    for name, box in standing.items():
        check(not overlaps(box, title),
              f"{label}: {when} {name} covers the Thread list title: {box} vs {title}")
        check(not overlaps(box, heading),
              f"{label}: {when} {name} stands on the heading: {box} vs {heading}")


def cards_open(page: Page, label: str) -> None:
    browser_waits.sign_in(page, offline.TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 5",
          f"{label}: the channel did not open")


def list_walk(page: Page, label: str, touch: bool, shots: Path | None) -> str:
    """The thread list itself, opened through the picker, cards and all."""
    cards_open(page, label)
    page.select_option("#thread-select", "threads")
    until(page, "() => document.querySelectorAll('#side-cards > li').length === 2",
          f"{label}: the thread list didn't open with its two cards")
    settled(page)
    press(page, "#search-toggle", touch)
    page.wait_for_selector("#search-unread-only", state="visible", timeout=10_000)
    settled(page)
    now = measured(page)
    check(now["columns"] == "list", f"{label}: the picker left {now['columns']!r} standing")
    controls = check_bar(label, now, LIST_CONTROLS, "over the list,")
    heading_clear(label, now, "with the bar open,")
    check([card["id"].rsplit("/", 1)[-1] for card in now["cards"]] == ["alpha", "beta"],
          f"{label}: the list holds {now['cards']}")
    # In the bar, never hung under it: this row has room, and nothing
    # reserves a hung line above the heading.
    disc, bar = controls["search-unread-only"], now["bar"]
    check(bar["top"] - 1 <= disc["top"] and disc["bottom"] <= bar["bottom"] + 1,
          f"{label}: Unread only hangs over the thread list: {disc} vs {bar}")

    press(page, "#search-unread-only", touch)
    until(page, "() => document.getElementById('search-count').textContent === '1 of 2 threads'",
          f"{label}: the press didn't leave one thread of two")
    settled(page)
    now = measured(page)
    check_bar(label, now, LIST_CONTROLS, "under the count,")
    heading_clear(label, now, "with the toggle on,")
    check([(card["id"].rsplit("/", 1)[-1], card["read"]) for card in now["cards"]]
          == [("alpha", False)],
          f"{label}: the cards left are {now['cards']}")
    card = now["cards"][0]["box"]
    heading = now["heading"]
    disc_box = now["controls"]["search-unread-only"]
    assert heading is not None and disc_box is not None
    check(card["top"] >= heading["bottom"] - 1,
          f"{label}: the waiting card stands under its heading: {card} vs {now['heading']}")
    report = (f"column {now['column']}px, bar {now['bar']['height']:.0f}px, "
                f"disc {disc_box['top']:.0f}-{disc_box['bottom']:.0f}px, "
                f"heading {heading['top']:.0f}-{heading['bottom']:.0f}px, "
                f"card {card['top']:.0f}px")
    # The press's chip floats under the button for a moment, as Whose's
    # does, and here that's over the heading: the still is the settled list,
    # so it waits the chip out and asks about the heading again.
    until(page, "() => document.getElementById('search-unread-chip').hidden",
          f"{label}: the press's chip never went")
    settled(page)
    heading_clear(label, measured(page), "settled,")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-search-unread-only.png"))
    # Words for the dealt-with thread find nothing while the toggle stands,
    # and NEGATIVE CONTROL: off again, they find it.
    page.fill("#search-field", "storage")
    settled(page)
    page.wait_for_timeout(600)
    settled(page)
    now = measured(page)
    check(now["cards"] == [],
          f"{label}: a typed search brought the dealt-with thread back: {now['cards']}")
    press(page, "#search-unread-only", touch)
    until(page, "() => document.querySelectorAll('#side-cards > li').length >= 1 "
                "&& [...document.querySelectorAll('#side-cards > li')]"
                ".some((li) => li.getClientRects().length)",
          f"{label}: turning it off didn't give the thread back")
    return f"1 of 2 threads, storage found only with it off; {report}"


def two_walk(page: Page, label: str, shots: Path | None) -> str:
    """Two columns: Main gets half a desk, and the bar has to know it."""
    cards_open(page, label)
    press(page, "#column-toggle", False)
    until(page, "() => document.getElementById('screen-main').getAttribute('data-columns') === 'two'",
          f"{label}: two columns didn't stand")
    settled(page)
    press(page, "#search-toggle", False)
    page.wait_for_selector("#search-unread-only", state="visible", timeout=10_000)
    settled(page)
    now = measured(page)
    check_bar(label, now, set(CONTROLS), "in two columns,")
    heading_clear(label, now, "in two columns,")
    press(page, "#search-unread-only", False)
    settled(page)
    now, gap = at_the_top(page, label)
    check_bar(label, now, set(CONTROLS), "under the count,")
    heading_clear(label, now, "with the toggle on,")
    check(now["count"] == "2 of 4 loaded", f"{label}: Main's count says {now['count']!r}")
    check([card["id"].rsplit("/", 1)[-1] for card in now["cards"]] == ["alpha"],
          f"{label}: the right column holds {now['cards']}")
    heading = now["heading"]
    assert heading is not None
    report = (f"column {now['column']}px, bar {now['bar']['height']:.0f}px, "
                f"field {now['field']['width']:.0f}px, head gap {gap:.1f}px, "
                f"heading left {heading['left']:.0f}px")
    if shots is not None:
        page.screenshot(path=str(shots / f"{label}-search-unread-only.png"))
    return f"2 of 4 in Main, alpha alone on the right; {report}"


class TypedApi(pinned.PinnedApi):
    """The lantern search, with links, beacon threads and a delayed answer.

    "lantern" is the bucket fixture's own search: loaded hits in main and
    in threads, older hits only the server holds, so the long count and
    the chip panel both really stand. Its scope says what was dismissed,
    as a current server does, and two of its hits carry links so Links
    has something to keep. "beacon" matches fourteen loaded threads and
    ninety older hits a side, which is what makes a list scroll and then
    makes its counts wrap the chips when the answer is released.
    """

    def __init__(self) -> None:
        super().__init__()
        self.messages[1]["content"] = str(self.messages[1]["content"]) + " https://example.com/lantern"
        self.older["content"] = str(self.older["content"]) + " https://example.com/old-lantern"
        base = len(self.messages)
        for n in range(14):
            thread_id = f"spaces/A/threads/beacon{n}"
            root_id = str(200 + base + 2 * n)

            def thread(is_root: bool, tid: str = thread_id, rid: str = root_id) -> offline.Json:
                return {"id": tid, "root_message_id": rid, "is_root": is_root,
                        "reply_count": 1, "reply_count_exact": True}

            self.messages.append(offline.message(
                base + 2 * n, f"Beacon thread {n} root about the beacon.", thread(True)))
            self.messages.append(offline.message(
                base + 2 * n + 1, f"Beacon reply {n} about the beacon.", thread(False)))
            self.threads.append({
                "id": thread_id, "root": self.messages[-2], "title": f"The beacon{n} thread",
                "reply_count": 1, "reply_count_exact": True,
                "updated_at": self.messages[-1]["timestamp"]})
        self.beacon_far: list[offline.Json] = []
        for n in range(90):
            self.beacon_far.append({**offline.message(-500 + n, f"An old beacon note {n}."),
                                    "id": str(1000 + n)})
            self.beacon_far.append({
                **offline.message(-400 + n, f"An old beacon reply {n}."), "id": str(2000 + n),
                "thread": {"id": "spaces/A/threads/beacon0", "root_message_id": str(200 + base),
                           "is_root": False, "reply_count": 1, "reply_count_exact": True}})

    def search(self, path: str, query: dict[str, list[str]]) -> offline.Json:
        if "beacon" in query.get("q", [""])[0].lower():
            self.answers.wait(timeout=browser_waits.HANG_BACKSTOP_MS / 1000)
            scope: offline.Json = {
                "channel": offline.CHANNEL, "state": "searched", "examined": 900,
                "searched_back_to_ms": 1750000000000, "held_from_ms": 1750000000000,
                "top_level_only": True, "whole": False, "expanding": True, "capped": 0,
                "partial": 0, "withheld": 0, "stale": 0, "dismissed": []}
            return {"hits": self.beacon_far, "scopes": [scope], "upstream": "none",
                    "untrusted_content_notice": "x"}
        answer = super().search(path, query)
        scopes = answer.get("scopes")
        for scope in scopes if isinstance(scopes, list) else []:
            if isinstance(scope, dict):
                scope["dismissed"] = []
        return answer


def typed_open(page: Page, label: str) -> None:
    browser_waits.sign_in(page, offline.TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length > 20",
          f"{label}: the channel did not open")
    settled(page)


def type_lantern(page: Page, label: str) -> None:
    page.fill("#search-field", "lantern")
    until(page, "() => !document.getElementById('search-bucket-row').hidden"
                " && document.getElementById('search-count').textContent.includes('older')",
          f"{label}: lantern's older hits never landed")
    settled(page)


def check_long_count(label: str, now: Measured, when: str) -> None:
    """The premise the typed legs rest on, asked rather than assumed."""
    check(now["query"] == "lantern", f"{label}: {when} the field holds {now['query']!r}")
    check(now["form"] == "found" and "older" in now["count"],
          f"{label}: {when} the long count doesn't stand: {now['count']!r} {now['form']!r}")
    check(now["bucket"] is not None and bool(now["bucketChips"]),
          f"{label}: {when} no bucket chips stand")
    if now["column"] <= 340:
        # Cramped: the count is the bar's status line in the DOM, not a
        # line of the visual bar, so no room may stand for it.
        check(now["countBox"] is None,
              f"{label}: {when} the count kept a visual line in a cramped column")
    elif now["column"] < 720:
        count = now["countBox"]
        check(now["countLine"] and count is not None
              and now["bar"]["top"] - 1 <= count["top"] and count["bottom"] <= now["bar"]["bottom"] + 1
              and count["width"] >= now["bar"]["width"] - 4,
              f"{label}: {when} the long count has no line of its own in the bar: {count}")


def chip_gone(page: Page, label: str) -> None:
    until(page, "() => document.getElementById('search-unread-chip').hidden",
          f"{label}: the press's chip never went")


def typed_main(page: Page, api: TypedApi, label: str, shots: Path | None) -> str:
    """Lantern typed in Main, resized through every column it can break in."""
    typed_open(page, label)
    press(page, "#search-toggle", True)
    press(page, "#search-unread-only", True)
    notes = []
    # Untyped first at the narrowest, where the count standing is what
    # used to wrap the X, then the typed search through the same columns.
    for width in (260, 300, 360):
        page.set_viewport_size({"width": width, "height": 800})
        now, _foot, gap = main_at_the_top(page, label, f"untyped {width},", set(CONTROLS))
        notes.append(f"{width} untyped field {now['field']['width']:.0f} gap {gap:.1f}")
    page.set_viewport_size({"width": 600, "height": 900})
    type_lantern(page, label)
    for width in (260, 300, 360, 412, 481, 600, 719, 720):
        page.set_viewport_size({"width": width, "height": 900})
        settled(page)
        now, _foot, gap = main_at_the_top(page, label, f"typed {width},", set(CONTROLS))
        check_long_count(label, now, f"typed {width},")
        notes.append(f"{width} bar {now['bar']['height']:.0f} field {now['field']['width']:.0f} "
                     f"rows {now['bucketRows']} gap {gap:.1f}")
        if shots is not None and width in (300, 360, 600, 719):
            chip_gone(page, label)
            page.screenshot(path=str(shots / f"typed{width}-search-unread-only.png"))
    # Links, where discs hang and where they don't: the menu, then the
    # kind chips under URLs only, with the panel below both.
    for width in (360, 600):
        page.set_viewport_size({"width": width, "height": 900})
        press(page, "#links-filter", True)
        until(page, "() => !document.getElementById('link-kinds').hidden"
                    " && !document.getElementById('search-bucket-row').hidden",
              f"{label}: Links at {width} brought no menu over the chips")
        settled(page)
        now, _foot, gap = main_at_the_top(page, label, f"links {width},", set(CONTROLS))
        check(now["kinds"] is not None and now["bucket"] is not None,
              f"{label}: links {width} isn't the state claimed")
        page.click("#links-urls-only")
        settled(page)
        now, _foot, gap = main_at_the_top(page, label, f"urls only {width},", set(CONTROLS))
        check(now["kindsChips"] is not None,
              f"{label}: URLs only at {width} brought no kind chips")
        notes.append(f"{width} links+chips gap {gap:.1f}")
        if shots is not None and width == 360:
            chip_gone(page, label)
            page.screenshot(path=str(shots / "typed360-links-search-unread-only.png"))
        press(page, "#links-filter", True)
        settled(page)
    # Larger type: the reader asked for larger words, so the bar's squares
    # stay put, the chips wrap further, and the room follows both.
    style = page.add_style_tag(content="html { font-size: 150% !important; }")
    for width in (360, 600, 719, 720):
        page.set_viewport_size({"width": width, "height": 900})
        settled(page)
        now, _foot, gap = main_at_the_top(page, label, f"150% {width},", set(CONTROLS))
        check_long_count(label, now, f"150% {width},")
        notes.append(f"150% {width} field {now['field']['width']:.0f} rows {now['bucketRows']} gap {gap:.1f}")
        if shots is not None and width == 720:
            chip_gone(page, label)
            page.screenshot(path=str(shots / "typed720-large-search-unread-only.png"))
    style.evaluate("(node) => node.remove()")
    # A scrolled reader, and an answer that grows the line above them.
    page.set_viewport_size({"width": 460, "height": 700})
    api.answers.clear()
    page.fill("#search-field", "beacon")
    until(page, "() => document.getElementById('search-bucket-main').textContent.startsWith('14 in main')",
          f"{label}: beacon's loaded hits never stood")
    settled(page)
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 120; }")
    settled(page)
    before = measured(page)
    check(before["scrollTop"] > 0 and before["form"] == "",
          f"{label}: the scrolled leg starts scrolled with the short count, not {before['scrollTop']} {before['count']!r}")
    row_before = page.evaluate(
        "() => document.querySelector('#discord-log > li[data-id=\"260\"]').getBoundingClientRect().top")
    api.answers.set()
    until(page, "() => document.getElementById('search-count').textContent.includes('180 older')",
          f"{label}: beacon's older hits never landed")
    settled(page)
    now = measured(page)
    row_after = page.evaluate(
        "() => document.querySelector('#discord-log > li[data-id=\"260\"]').getBoundingClientRect().top")
    check(now["form"] == "found" and now["countLine"],
          f"{label}: the answer didn't bring the long count: {now['count']!r}")
    check(abs(row_after - row_before) <= 2,
          f"{label}: the row being read moved {row_before:.1f} to {row_after:.1f} when the counts landed")
    notes.append(f"scrolled Main row {row_before:.1f} to {row_after:.1f}")
    return "; ".join(notes)


def typed_list(page: Page, api: TypedApi, label: str, shots: Path | None) -> str:
    """The same search over the thread list, heading and scrolled cards."""
    typed_open(page, label)
    page.select_option("#thread-select", "threads")
    settled(page)
    press(page, "#search-toggle", True)
    press(page, "#search-unread-only", True)
    page.set_viewport_size({"width": 600, "height": 900})
    page.fill("#search-field", "lantern")
    until(page, "() => !document.getElementById('search-bucket-row').hidden"
                " && document.getElementById('search-count').textContent.includes('thread')",
          f"{label}: lantern's cards never landed")
    settled(page)
    notes = []
    for width in (360, 460, 481, 600, 719, 720):
        page.set_viewport_size({"width": width, "height": 900})
        page.evaluate("() => { document.getElementById('side-scroll').scrollTop = 0; }")
        settled(page)
        now = measured(page)
        check(now["query"] == "lantern" and now["form"] == "" and not now["countLine"],
              f"{label}: list {width} kept the long form: {now['count']!r}")
        check(bool(now["cards"]), f"{label}: list {width} holds no card")
        heading = now["heading"]
        assert heading is not None
        foot, gap = check_chrome(label, now, f"list {width},", heading["top"])
        check_bar(label, now, LIST_CONTROLS, f"list {width},")
        heading_clear(label, now, f"list {width},")
        check(now["cards"][0]["box"]["top"] >= heading["bottom"] - 1,
              f"{label}: list {width} the first card stands under its heading")
        notes.append(f"{width} rows {now['bucketRows']} heading {heading['top']:.0f} gap {gap:.1f}")
        if shots is not None and width in (360, 600):
            chip_gone(page, label)
            page.screenshot(path=str(shots / f"typed-list{width}-search-unread-only.png"))
    # Scrolled cards, and counts that wrap the chips from one row to two.
    # The room stands as padding outside the cards' scroller, so this is
    # the hold a card's own offset can't see.
    page.set_viewport_size({"width": 460, "height": 700})
    api.answers.clear()
    page.fill("#search-field", "beacon")
    until(page, "() => document.getElementById('search-bucket-main').textContent.startsWith('14 in main')",
          f"{label}: beacon's loaded cards never stood")
    settled(page)
    page.evaluate("() => { document.getElementById('side-scroll').scrollTop = 250; }")
    settled(page)
    before = measured(page)
    check(before["sideTop"] > 0 and before["bucketRows"] == "1" and len(before["cards"]) >= 10,
          f"{label}: the scrolled list starts at {before['sideTop']} with {before['bucketRows']} chip rows")
    card_before = before["cards"][0]["box"]["top"]
    api.answers.set()
    until(page, "() => document.getElementById('search-bucket-main').textContent.startsWith('104 in main')",
          f"{label}: beacon's older hits never reached the list")
    settled(page)
    now = measured(page)
    check(now["bucketRows"] == "2", f"{label}: the counts didn't wrap the chips: {now['bucketRows']}")
    check(now["cards"][0]["id"] == before["cards"][0]["id"]
          and abs(now["cards"][0]["box"]["top"] - card_before) <= 2,
          f"{label}: the card being read moved {card_before:.1f} to {now['cards'][0]['box']['top']:.1f}")
    notes.append(f"scrolled card {card_before:.1f} to {now['cards'][0]['box']['top']:.1f}")
    return "; ".join(notes)


def split_walk(page: Page, label: str, shots: Path | None) -> str:
    """The permitted 30% split at 1000px: a 300px Main the window can't see."""
    typed_open(page, label)
    press(page, "#column-toggle", False)
    until(page, "() => document.getElementById('screen-main').getAttribute('data-columns') === 'two'",
          f"{label}: two columns didn't stand")
    settled(page)
    press(page, "#search-toggle", False)
    press(page, "#search-unread-only", False)
    notes = []
    now, _foot, gap = main_at_the_top(page, label, "split untyped,", set(CONTROLS))
    check(now["width"] == 1000 and now["column"] == 300,
          f"{label}: the split gives Main {now['column']}px of {now['width']}px, not 300 of 1000")
    notes.append(f"300 untyped field {now['field']['width']:.0f} gap {gap:.1f}")
    press(page, "#links-filter", False)
    settled(page)
    now, _foot, gap = main_at_the_top(page, label, "split links,", set(CONTROLS))
    check(now["kinds"] is not None, f"{label}: Links brought no menu into the split")
    notes.append(f"300 links gap {gap:.1f}")
    if shots is not None:
        chip_gone(page, label)
        page.screenshot(path=str(shots / "split300-links-search-unread-only.png"))
    press(page, "#links-filter", False)
    type_lantern(page, label)
    now, _foot, gap = main_at_the_top(page, label, "split typed,", set(CONTROLS))
    check_long_count(label, now, "split typed,")
    notes.append(f"300 typed rows {now['bucketRows']} gap {gap:.1f}")
    if shots is not None:
        chip_gone(page, label)
        page.screenshot(path=str(shots / "split300-typed-search-unread-only.png"))
    page.set_viewport_size({"width": 1280, "height": 800})
    settled(page)
    now, _foot, gap = main_at_the_top(page, label, "split widened,", set(CONTROLS))
    check(now["column"] == 384, f"{label}: widening left Main {now['column']}px")
    notes.append(f"384 typed gap {gap:.1f}")
    return "; ".join(notes)


CALL_CONTROLS = {"author-filter", "links-filter", "search-toggle", "goto-message-open", "search-close"}


def call_walk(page: Page, label: str, shots: Path | None) -> str:
    """The call's bar is one line at every column, and pays for one line."""
    typed_open(page, label)
    browser_waits.choose_mode(page, "voice", touch=True)
    settled(page)
    press(page, "#search-toggle", True)
    notes = []
    for width in (360, 412, 481, 600, 719, 720):
        page.set_viewport_size({"width": width, "height": 900})
        settled(page)
        # The call keeps its count and its squares on one line, so a phone
        # field is narrower here by design; 90px is a word, and 600px is
        # asked for the room the band actually gives it below.
        now, _foot, gap = main_at_the_top(page, label, f"call {width},", CALL_CONTROLS, 90)
        check(now["paneVoice"] is not None, f"{label}: call {width} isn't the call view")
        check(now["bar"]["height"] <= 50,
              f"{label}: call {width} the bar took rows: {now['bar']}")
        if width == 600:
            check(now["field"]["width"] >= 250,
                  f"{label}: call 600 the field is {now['field']['width']:.0f}px")
        notes.append(f"{width} field {now['field']['width']:.0f} gap {gap:.1f}")
    page.set_viewport_size({"width": 600, "height": 900})
    page.fill("#search-field", "the")
    settled(page)
    page.wait_for_timeout(600)
    for width in (600, 360):
        page.set_viewport_size({"width": width, "height": 900})
        settled(page)
        now, _foot, gap = main_at_the_top(page, label, f"call typed {width},", CALL_CONTROLS, 90)
        check(now["query"] == "the" and bool(now["count"]),
              f"{label}: call typed {width} holds {now['query']!r} {now['count']!r}")
        notes.append(f"typed {width} gap {gap:.1f}")
    for width in (360, 600):
        page.set_viewport_size({"width": width, "height": 900})
        press(page, "#links-filter", True)
        settled(page)
        now, _foot, gap = main_at_the_top(page, label, f"call links {width},", CALL_CONTROLS, 90)
        check(now["kinds"] is not None, f"{label}: call links {width} brought no menu")
        notes.append(f"links {width} gap {gap:.1f}")
        if shots is not None and width == 360:
            chip_gone(page, label)
            page.screenshot(path=str(shots / "call360-links-search-unread-only.png"))
        press(page, "#links-filter", True)
        settled(page)
    return "; ".join(notes)


def labels_walk(page: Page, label: str, shots: Path | None) -> str:
    """A label and Whole threads under the toggle, and each of them off again."""
    cards_open(page, label)
    press(page, "#search-toggle", True)
    press(page, "#search-unread-only", True)
    settled(page)
    check(measured(page)["rows"] == ["211", "212", "215"],
          f"{label}: unread alone holds {measured(page)['rows']}")
    press(page, "#labels-button", True)
    page.wait_for_selector("#labels-option-kvm", state="visible", timeout=10_000)
    page.click("#labels-option-kvm")
    until(page, "() => document.getElementById('search-field').value === 'label:#kvm'",
          f"{label}: the label never reached the field")
    settled(page)
    now = measured(page)
    check(now["rows"] == ["211"] and now["pressed"] == "true",
          f"{label}: the label under unread holds {now['rows']}")
    main_at_the_top(page, label, "label typed,", set(CONTROLS))
    press(page, "#search-entire-threads", True)
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length >= 2",
          f"{label}: Whole threads brought no thread")
    settled(page)
    # The whole waiting thread, and not its dealt-with root: unread still
    # decides the rows, Whole threads only decides which hits ask.
    check(measured(page)["rows"] == ["211", "212"],
          f"{label}: label+whole+unread holds {measured(page)['rows']}")
    press(page, "#search-unread-only", True)
    settled(page)
    check(measured(page)["rows"] == ["210", "211", "212"],
          f"{label}: label+whole alone holds {measured(page)['rows']}")
    if shots is not None:
        chip_gone(page, label)
        page.screenshot(path=str(shots / "labels-whole-search-unread-only.png"))
    return "label 211, whole+unread 211/212, whole alone 210/211/212"


def launch(playwright: Playwright, browser: str | None, profile: str, width: int, height: int,
           touch: bool, theme: str) -> BrowserContext:
    scheme: Literal["light", "dark"] = "light" if theme == "light" else "dark"
    if touch:
        context = playwright.chromium.launch_persistent_context(
            profile, headless=True, executable_path=browser, timezone_id=week.ZONE,
            viewport={"width": width, "height": height}, color_scheme=scheme,
            device_scale_factor=2.625, is_mobile=True, has_touch=True,
        )
    else:
        context = playwright.chromium.launch_persistent_context(
            profile, headless=True, executable_path=browser, timezone_id=week.ZONE,
            viewport={"width": width, "height": height}, color_scheme=scheme,
        )
    browser_waits.hot_host_timeouts(context)
    return context

def main() -> int:
    args = week.arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    web_root = page_sources.served(args.web_root)
    report: list[str] = []
    for label, width, height, touch, theme in SIZES:
        api = UnreadApi()
        server, thread, url = serve(api, web_root)
        try:
            with sync_playwright() as playwright, tempfile.TemporaryDirectory(
                    prefix="vibe-talk-chrome-search-unread-") as profile:
                context = launch(playwright, args.browser_executable, profile, width, height, touch, theme)
                page = context.pages[0]
                errors: list[str] = []
                page.on("pageerror", lambda error: errors.append(str(error)))
                page.goto(url, wait_until="load")
                note = walk(page, label, touch, args.screenshots, width)
                check(not errors, f"{label}: the page threw: {errors}")
                version = context.browser.version if context.browser else "Chromium"
                context.close()
                report.append(f"{version} {label} {width}x{height} {theme}: {note}")
        finally:
            api.stopping.set()
            server.shutdown()
            server.server_close()
            thread.join()
    # The cards' legs serve the labels fixture's handler, which reads its
    # page from the offline fixture's own root: point it at this run's copy,
    # so --web-root means the same page in every leg.
    offline.WEB_ROOT = web_root
    card_legs = [(f"list{width}", width, height, touch, list_walk)
                 for width, height, touch in LIST_SIZES] \
        + [(f"two{width}", width, height, False, None) for width, height in TWO_SIZES]
    for label, width, height, touch, leg in card_legs:
        server = ThreadingHTTPServer(("127.0.0.1", 0), whole.whole_handler(CardsApi()))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with sync_playwright() as playwright, tempfile.TemporaryDirectory(
                    prefix="vibe-talk-chrome-search-unread-") as profile:
                context = launch(playwright, args.browser_executable, profile, width, height, touch, "dark")
                page = context.pages[0]
                errors = []
                page.on("pageerror", lambda error: errors.append(str(error)))
                page.goto(f"http://127.0.0.1:{server.server_port}", wait_until="load")
                note = (leg(page, label, touch, args.screenshots) if leg is not None
                        else two_walk(page, label, args.screenshots))
                check(not errors, f"{label}: the page threw: {errors}")
                version = context.browser.version if context.browser else "Chromium"
                context.close()
                report.append(f"{version} {label} {width}x{height} dark: {note}")
        finally:
            server.shutdown()
            server.server_close()
    # The typed, call and composition legs. Each page resizes through its
    # columns, because resizing is how a reader reaches them and because
    # the regimes and the measured rows both have to answer it.
    typed_legs = [
        ("typed-main", 600, 900, True, None, "typed"),
        ("typed-list", 600, 900, True, None, "typed"),
        ("split300", 1000, 800, False,
         "localStorage.setItem('vibe-talk.voice.two-column-split','30')", "typed"),
        ("call", 600, 900, True, None, "typed"),
        ("labels-whole", 600, 900, True, None, "cards"),
    ]
    for label, width, height, touch, init, kind in typed_legs:
        typed_api = TypedApi()
        if kind == "typed":
            server, joined, url = pinned.serve(typed_api, web_root)
        else:
            server = ThreadingHTTPServer(("127.0.0.1", 0), whole.whole_handler(CardsApi()))
            threading.Thread(target=server.serve_forever, daemon=True).start()
            joined, url = None, f"http://127.0.0.1:{server.server_port}"
        try:
            with sync_playwright() as playwright, tempfile.TemporaryDirectory(
                    prefix="vibe-talk-chrome-search-unread-") as profile:
                context = launch(playwright, args.browser_executable, profile, width, height, touch, "dark")
                page = context.pages[0]
                errors = []
                page.on("pageerror", lambda error: errors.append(str(error)))
                if init is not None:
                    page.add_init_script(init)
                page.goto(url, wait_until="load")
                if label == "typed-main":
                    note = typed_main(page, typed_api, label, args.screenshots)
                elif label == "typed-list":
                    note = typed_list(page, typed_api, label, args.screenshots)
                elif label == "split300":
                    note = split_walk(page, label, args.screenshots)
                elif label == "call":
                    note = call_walk(page, label, args.screenshots)
                else:
                    note = labels_walk(page, label, args.screenshots)
                check(not errors, f"{label}: the page threw: {errors}")
                version = context.browser.version if context.browser else "Chromium"
                context.close()
                report.append(f"{version} {label} {width}x{height} dark: {note}")
        finally:
            server.shutdown()
            server.server_close()
            if joined is not None:
                joined.join()
    for line in report:
        print(line)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
