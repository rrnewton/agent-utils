"""The document bookmark, against the REAL server (`#3400 document-bookmarks`).

The reader keeps one blue bookmark line a document, in a synced
key of the bookmarks' own, apart from the star's. With no read standing the
bottom bar's icon, beside the hamburger, puts it before the first chunk
that STARTS on the screen, or before the one huge chunk covering the
screen where nothing starts there. While a read stands, the read strip
offers the same press in Auto's slot — autoplay sweeps unread message
rows and a document read never asks it — and the line goes just before
the highlighted chunk, playing or held. This walk presses those real
controls, by coordinates, and measures what Chromium drew.

The full walk runs at 412x915 touch in the dark and again at 1280x800 by
mouse in the light, each over its own documents, because the bookmark
syncs and a second walk over the same document would honestly find the
first walk's line waiting. Geometry comes from construction, never from
an oracle borrowed from the product: the walk scrolls a named paragraph
to a named place in the band the reader sees (the scroller's box less its
`scrollPaddingBottom`, the way the reader's `viewBand` reads it), proves
the premise from the drawn rects, and only then presses. The no-read leg
stands one paragraph cut in half by the fold, so a rule that accepted a
chunk well under way would line that straddler instead of the paragraph
after it, and the strip leg steps the read until the lit chunk isn't the
first start on the screen, so a press that read the screen would miss.

A per-frame recorder, in `islands_browser`'s shape, holds the target's
top across the line's arrival, its X taking the room away, and a press
mid-read: the block being read doesn't move for room that arrives around
it, in any frame. Colour comes from `bookmark_browser`'s accent probe,
so the line counts as the channel's blue one in either scheme without
the walk naming a colour of its own.

The ends get legs of their own, because a measured nudge holds a
block only where the scroller has somewhere to go, and at either end
the browser's clamp would quietly take the difference out of the
block instead. A document short enough to fit the screen, a clear
standing at a scroll of nothing, and a clear and a press parked at
the foot all hold the same half pixel through the scroll owner's
room: room may stand below the document, above it, or below it again
afterwards, and the block either way doesn't move. The foot leg needs
a read standing to mean anything, since a line arriving at a plain
foot grows the maximum scroll by exactly its own room. Clearing a
line below the lit paragraph lets the foot rise under it, and
pressing that paragraph again, with the reader still parked where
the room stands, is the press a plain nudge would clamp whole.
Those legs, and a nested list whose outer, inner and deepest items
all cover the band, run once, on the desk. Width doesn't decide any
of them — the clamp is about how far the document scrolls, the
premises are proved from the drawn rects, and both windows already
prove the controls themselves — so a second window would only
lengthen the walk.

The between case runs where the bookmark's room and the lit
paragraph's hold (`#3398 highlighted-paragraph-hold`) meet, which no
lane could test before the two stood in one tree. The lit paragraph
wins while a read stands, and the legs prove it rather than arguing
it: a line well below the light moves onto it in one act, a later
reflow shows the hold the press left standing, a short document
clamps against the floor's raised maximum without breaking that hold,
and a real wheel still breaks it. A list item cleared at the head
stands beside them, since the room that holds it goes inside the list
and only a picture can say how that reads, and two rooms in a row on
different parents close the geometry: the second clear owes the room
it drops, the room stays while it shows and goes unseen, and a hidden
room spends neither the list's scroll nor the next open.

The strip legs run on the device voice, at 400ms a character, because
nothing ends a block by itself there and every move is one the walk
asked for. The cloud sidecar answers a block a second, so a cloud arm
could only press a read held first, and on a hot host a timed pause can
land several blocks late; the report both transports make is the same
`onReadingBlock`, and the scrubber walk already holds that report to
both voices. On a phone the control bar is away while the strip stands
(`scrubber-full-width`, in every view), which is why the press needs its
strip home there; the walk says so from the drawn boxes rather than
assuming it. A narrow desk at 900x800 gets one geometry leg of its own,
with a read standing: 900px is the tightest width in the 900-1199px
regime, and Stop widens the Reader box centred in the band the bar
leaves it, while the bookmark takes the star's slot at the bar's right
end.

Persistence closes and reopens the document in the same context, reloads
the page, leaves lines in two other documents, and polls
`GET /api/v1/client-settings` until the synced `doc-bookmarks` carries
each bookmark as a bare `{b, w}`, with the main document's star still in
`doc-states` and no bookmark riding that value. Only then does
a fresh context open the document, so its line can only have come from
the server. Waits are on page, server or frame conditions throughout;
the clocks left are hang backstops (owner rule 346).
"""

import argparse
import json
import subprocess
import sys
import tempfile
import threading
import time
from collections.abc import Callable
from dataclasses import dataclass
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import Literal, TypedDict, cast

from playwright.sync_api import Browser, BrowserContext, ElementHandle, Locator, Page, sync_playwright

from browser_audio import CHROMIUM_AUDIO_ARGS
import browser_waits
import documents_read_browser as harness

ROOT = harness.ROOT
CHANNEL = harness.CHANNEL
READ_TOKEN = harness.READ_TOKEN
WRITE_TOKEN = harness.WRITE_TOKEN
check = harness.check
call = harness.call
free_port = harness.free_port

# Paragraphs alone, so a direct `p` under the body is exactly one block of
# the one block model and the walk can name a block by its place among
# them. Around 560 characters each: the read walk's blocks are too short
# for a paragraph to stand cut by the fold with a later start still in
# the band, and a device read of one takes minutes, so nothing ends by
# itself while the strip leg steps it.
PARAGRAPHS = 14
STRADDLER = 4
NO_READ_TARGET = 5
LIT_PLAYING = 2
LIT_HELD = 3


def paragraph(label: str, number: int) -> str:
    return (
        f"Paragraph {label} {number:02d} opens with its own plain words about the harbour "
        "and the morning cart, so the walk can name this chunk and no other. "
        "The second sentence keeps adding ordinary detail about stores and ledgers and "
        "the careful counting of every crate that arrived before the evening light. "
        f"A third sentence names {label} {number:02d} again while it talks about the "
        "boats coming home and the gulls settling on the wet piles below the quay. "
        "The last sentence closes with a few quiet words, and the paragraph stands "
        "tall enough to be cut by a fold in either window it is read in."
    )


def paragraphs(label: str, count: int) -> list[str]:
    return [paragraph(label, number) for number in range(count)]


def huge_document(label: str) -> str:
    """One paragraph far taller than either window, between two ordinary
    ones. The neighbours matter: with only the huge paragraph standing, a
    press couldn't tell the covering chunk from a document with nowhere
    else to put the line."""
    opening = f"Huge {label} opening carries a few plain words before the long one."
    body = " ".join(
        f"The huge {label} paragraph is still going at sentence {number}, past the "
        "harbour wall and the ledger office and every crate the morning cart brought in."
        for number in range(60))
    huge = f"Huge {label} middle begins here. {body}"
    closing = f"Huge {label} closing carries the words after the long one."
    return "\n\n".join([opening, huge, closing]) + "\n"


# The ends and nesting documents, which the desk walk alone opens. The
# long one's paragraphs are shorter than the main walk's, so several
# stand in the band at the foot at once and the leg can pick a lit one
# with a line below it from the rects, whatever clearance the strip
# and the chips are keeping there.
ENDS_PARAGRAPHS = 18


def ends_paragraph(number: int) -> str:
    return (
        f"Ends paragraph {number:02d} carries its own plain words about the harbour "
        "wall and the morning cart, so the walk can name it and no other. "
        "A second sentence adds a little ordinary detail about the ledgers and "
        "the counting of crates, and then the paragraph is done."
    )


def ends_paragraphs() -> list[str]:
    return [ends_paragraph(number) for number in range(ENDS_PARAGRAPHS)]


def short_document() -> str:
    """Three short paragraphs, well inside one screen even with the
    toolbar and the foot's clearance counted, so the line's room can't
    make the document scrollable by itself."""
    return "\n\n".join(
        f"Short paragraph {number} says a few plain words and stops, "
        "since this document fits the screen whole."
        for number in range(3)) + "\n"


def between_short_paragraphs() -> list[str]:
    """Three short paragraphs of their own, for a read standing in one.

    The short leg's document already carries its line by the time this
    leg runs, and a read standing brings the strip's clearance with it,
    so these stay shorter than that leg's: the document has to fit the
    screen with the strip up, or the press wouldn't need a floor.
    """
    return [f"Between short paragraph {number} says a few plain words about the quay "
            "and stops there." for number in range(3)]


def list_head_document() -> str:
    """A list at the very head, with enough after it to scroll away."""
    items = "\n".join(
        f"- List head item {number} carries its own plain words about the harbour "
        "wall and the morning cart, so the walk can name it."
        for number in range(8))
    after = "\n\n".join(
        f"List head paragraph {number} stands after the list with enough ordinary "
        "detail about the ledgers and the counting of crates that the document "
        "scrolls well past the room a clear leaves inside the list."
        for number in range(8))
    return f"{items}\n\n{after}\n"


def rooms_document() -> str:
    """One paragraph, then a list, with enough after both to scroll away.

    The paragraph is what lets two head rooms stand on different parents
    in a row: a clear at the head pads the body, and the list stands
    close enough below it that its first item can take the line without
    the reader scrolling the body's room off the top first.
    """
    items = "\n".join(
        f"- Rooms item {number} carries its own plain words about the harbour "
        "wall and the morning cart, so the walk can name it."
        for number in range(8))
    after = "\n\n".join(
        f"Rooms paragraph {number} stands after the list with enough ordinary "
        "detail about the ledgers and the counting of crates that the document "
        "scrolls well past any room a clear leaves standing in it."
        for number in range(8))
    opening = (
        "Rooms opening stands before the list with a few plain sentences of "
        "its own about the quay and the morning cart, tall enough that its "
        "start leaves the band while the list's first item is still near "
        "the head of the screen and the room over it still shows.")
    return f"{opening}\n\n{items}\n\n{after}\n"


def nested_document() -> str:
    """A list of three items between two paragraphs, the last item far
    taller than the window. The source indents the inner and deepest
    items, though the renderer draws every item flat for now; the leg
    says what it does about that."""
    body = " ".join(
        f"The deepest item is still going at sentence {number}, past the harbour "
        "wall and the ledger office and every crate the morning cart brought in."
        for number in range(60))
    return (
        "Nested opening carries a few plain words before the list.\n\n"
        "- Nested outer item opens the list with its own words about the quay.\n"
        "  - Nested inner item stands under the outer one, with words of its own.\n"
        f"    - Nested deepest item begins here. {body}\n\n"
        "Nested closing carries the words after the list.\n")


@dataclass(frozen=True)
class Shape:
    """One window the walk runs in, and the documents that are its alone."""

    label: str
    width: int
    height: int
    touch: bool
    scheme: Literal["dark", "light"]
    main: str
    huge: str
    other: str


def set_voice(page: Page, touch: bool, voice: str) -> None:
    """The bar's voice toggle: checked is the cloud (agent) voice."""
    want = "true" if voice == "cloud" else "false"
    if page.locator("#audio-source").get_attribute("aria-checked") == want:
        return
    page.tap("#audio-source") if touch else page.click("#audio-source")
    page.wait_for_function(
        "(want) => document.getElementById('audio-source').getAttribute('aria-checked') === want",
        arg=want, timeout=20_000)


def click_centre(page: Page, locator: Locator, touch: bool, what: str) -> None:
    """Tap `locator` by coordinates, after proving the point hits it."""
    box = locator.bounding_box(timeout=20_000)
    check(box is not None, f"{what} has no box to tap")
    assert box is not None
    x = box["x"] + box["width"] / 2
    y = box["y"] + box["height"] / 2
    handle = locator.element_handle(timeout=20_000)
    check(handle is not None, f"{what} is not on the page")
    hit = handle.evaluate(
        "(el, [x, y]) => document.elementFromPoint(x, y) === el || el.contains(document.elementFromPoint(x, y))",
        [x, y])
    if hit is not True:
        # Name what covers the point, so a red reads as state, not luck
        # (browser_waits.click_when_clear's idiom).
        stack = page.evaluate(
            """([x, y]) => document.elementsFromPoint(x, y).slice(0, 5)
              .map((n) => n.id || n.className || n.tagName)""", arg=[x, y])
        check(False, f"the centre of {what} is covered by {stack!r} at ({x:.0f}, {y:.0f}), box {box}")
    if touch:
        page.touchscreen.tap(x, y)
    else:
        page.mouse.click(x, y)


def act(page: Page, shape: Shape, selector: str) -> None:
    """An ordinary press, where Playwright's own scrolling is wanted."""
    if shape.touch:
        page.tap(selector)
    else:
        page.click(selector)


def press(page: Page, shape: Shape, selector: str, what: str) -> None:
    """A press by coordinates. Every bookmark, X and strip press takes
    this path: Playwright's click scrolls its target into view first,
    which would move the very place the press is about to read."""
    click_centre(page, page.locator(selector).first, shape.touch, what)


class Box(TypedDict):
    top: float
    bottom: float
    left: float
    right: float
    width: float
    height: float


class Band(TypedDict):
    top: float
    foot: float
    bottom: float
    scroll_top: float
    scroll_height: float
    client_height: float


class Block(Box):
    text: str
    lit: bool


class Rule(TypedDict):
    colour: str
    width: str
    style: str


class Clear(TypedDict):
    box: Box
    colour: str
    label: str | None
    title: str | None
    hit: bool
    stack: list[str]


class Line(TypedDict):
    box: Box
    before: int
    before_text: str
    word: str
    role: str | None
    aria: str | None
    colour: str
    before_rule: Rule
    after_rule: Rule
    clear: Clear


class Control(TypedDict):
    box: Box | None
    hidden: bool
    bookmarked: bool
    display: str
    hit: bool


class Measured(TypedDict):
    band: Band
    blocks: list[Block]
    lines: list[Line]
    accent: str
    controls: dict[str, Control]
    strip_hidden: bool


# The band as the reader's `viewBand` reads it, shared by the placements
# and the measure so a premise and a press can't disagree about the screen.
BAND_JS = """
  const root = document.getElementById('scroll-area');
  const view = root.getBoundingClientRect();
  const room = Number.parseFloat(getComputedStyle(root).scrollPaddingBottom);
  const band = { top: view.top,
                 foot: view.bottom - (Number.isFinite(room) && room > 0 ? room : 0) };
  const blocks = [...document.querySelectorAll('#doc-body > p')];
"""

MEASURE_JS = "() => {" + BAND_JS + """
  const box = (node) => {
    if (!node || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, left: r.left, right: r.right,
             width: r.width, height: r.height };
  };
  const hit = (node) => {
    const r = node ? node.getBoundingClientRect() : null;
    if (!r || !r.width || !r.height) return false;
    const at = document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2);
    return Boolean(at) && (at === node || node.contains(at));
  };
  // `bookmark_browser`'s accent probe: what the accent resolves to in
  // this scheme, asked of the engine rather than named here.
  const probe = document.createElement('span');
  probe.style.color = 'var(--accent)';
  document.body.append(probe);
  const accent = getComputedStyle(probe).color;
  probe.remove();
  const rule = (line, which) => {
    const style = getComputedStyle(line, which);
    return { colour: style.borderTopColor, width: style.borderTopWidth,
             style: style.borderTopStyle };
  };
  const control = (id) => {
    const node = document.getElementById(id);
    return { box: box(node), hidden: Boolean(node && node.hidden),
             bookmarked: Boolean(node && node.hasAttribute('data-bookmarked')),
             display: node ? getComputedStyle(node).display : 'missing',
             hit: hit(node) };
  };
  return {
    band: { ...band, bottom: view.bottom, scroll_top: root.scrollTop,
            scroll_height: root.scrollHeight, client_height: root.clientHeight },
    blocks: blocks.map((el) => ({ ...box(el),
      text: (el.textContent || '').trim().slice(0, 48),
      lit: el.getAttribute('data-reading-block') === 'current' })),
    lines: [...document.querySelectorAll('#doc-body .doc-bookmark-line')].map((line) => {
      const word = line.querySelector(':scope > .doc-bookmark-word');
      const clear = line.querySelector(':scope > .doc-bookmark-clear');
      const next = line.nextElementSibling;
      const at = clear ? clear.getBoundingClientRect() : null;
      return {
        box: box(line),
        before: blocks.indexOf(next),
        before_text: next ? (next.textContent || '').trim().slice(0, 48) : '',
        word: word ? (word.textContent || '').trim() : '',
        role: word ? word.getAttribute('role') : null,
        aria: word ? word.getAttribute('aria-label') : null,
        colour: getComputedStyle(line).color,
        before_rule: rule(line, '::before'),
        after_rule: rule(line, '::after'),
        clear: { box: box(clear), colour: clear ? getComputedStyle(clear).color : '',
                 label: clear ? clear.getAttribute('aria-label') : null,
                 title: clear ? clear.getAttribute('title') : null,
                 hit: hit(clear),
                 stack: at ? document.elementsFromPoint(at.left + at.width / 2, at.top + at.height / 2)
                   .slice(0, 5).map((n) => n.id || n.className || n.tagName) : [] },
      };
    }),
    accent,
    controls: Object.fromEntries(
      ['doc-bookmark', 'read-bookmark', 'read-autoplay', 'action-menu-open',
       'control-bar', 'control-pane', 'read-steer', 'read-steer-balance',
       'read-aloud-stop']
        .map((id) => [id, control(id)])),
    strip_hidden: document.getElementById('read-steer').hidden,
  };
}"""


def measure(page: Page) -> Measured:
    return cast(Measured, page.evaluate(MEASURE_JS))


def brief(found: Measured) -> str:
    """The measure, small enough for a red to carry."""
    blocks = [(one["text"][:24], round(one["top"]), round(one["bottom"]), one["lit"])
              for one in found["blocks"]]
    controls = {name: (one["box"] is not None, one["hidden"], one["bookmarked"])
                for name, one in found["controls"].items()}
    return (f"band {found['band']}, blocks {blocks}, "
            f"lines {[(one['before'], one['before_text'][:24]) for one in found['lines']]}, "
            f"controls {controls}")


def wait_line(page: Page, index: int | None, what: str) -> None:
    """Exactly one line, before block `index`; none at all where `index`
    is None. The condition names the sibling, so a line standing anywhere
    else never passes for the one wanted."""
    if index is None:
        browser_waits.wait_until(
            page, "() => document.querySelectorAll('#doc-body .doc-bookmark-line').length === 0",
            f"{what}: the line to go")
        return
    try:
        browser_waits.wait_until(
            page,
            f"""() => {{
              const blocks = [...document.querySelectorAll('#doc-body > p')];
              const lines = [...document.querySelectorAll('#doc-body .doc-bookmark-line')];
              return lines.length === 1 && blocks.indexOf(lines[0].nextElementSibling) === {index};
            }}""",
            f"{what}: one line before block {index}")
    except AssertionError as error:
        raise AssertionError(f"{error}; drawn instead: {brief(measure(page))}") from error


def place(page: Page, index: int, wanted: str, selector: str = "#doc-body > p") -> Measured:
    """Scroll block `index` to `wanted`, a JS expression over `band` and
    the block's rect `r`, then settle and measure. Construction only
    aims; every caller proves the premise it needs from the rects this
    returns, because a clamp, a chip's clearance or a follow-scroll could
    honestly leave the reader somewhere else. The nested leg names its
    list items by `selector`; every other document is paragraphs."""
    page.evaluate(
        "([index, selector]) => {" + BAND_JS
        + " const targets = [...document.querySelectorAll(selector)];"
        + f" const r = targets[index].getBoundingClientRect(); root.scrollTop += r.top - ({wanted}); }}",
        arg=[index, selector])
    harness.settle_reader(page)
    return measure(page)


def scroll_to(page: Page, wanted: str) -> Measured:
    """Put the reader at `wanted`, a JS expression over the scroller
    `root`, then settle and measure. The browser clamps the write, and
    a chip coming or going can change the foot's clearance while it
    settles, so callers prove where they actually parked from the
    measure this returns."""
    page.evaluate(
        "() => { const root = document.getElementById('scroll-area');"
        + f" root.scrollTop = {wanted}; }}")
    harness.settle_reader(page)
    return measure(page)


def foot_gap(found: Measured) -> float:
    """How much scroll stands below the reader, from the rects alone."""
    band = found["band"]
    return band["scroll_height"] - band["client_height"] - band["scroll_top"]


def starts_on_screen(found: Measured) -> list[int]:
    """Blocks whose START stands in the band, from the rects alone. A
    premise check, not the expected answer: the press has to line the
    block the placement named, and this only says whether the screen
    could tell that block from its neighbours."""
    band = found["band"]
    return [at for at, one in enumerate(found["blocks"])
            if band["top"] - 0.5 <= one["top"] < band["foot"]]


# Every frame's top of one block while armed, `islands_browser`'s recorder
# over a document block instead of a row. The first sample is taken on
# arming, so a busy host can't spend the baseline before a frame runs.
ARM_JS = """([index, selector]) => {
  window.__docBookmarkProbe = { index, selector, tops: [], on: true };
  const p = window.__docBookmarkProbe;
  const sample = () => { const el = [...document.querySelectorAll(p.selector)][p.index];
    p.tops.push(el ? el.getBoundingClientRect().top : null); };
  sample();
  const tick = () => { if (!p.on) return; sample(); requestAnimationFrame(tick); };
  requestAnimationFrame(tick);
  return p.tops[0]; }"""
DISARM_JS = "() => { const p = window.__docBookmarkProbe; p.on = false; return p.tops; }"


def held_through(page: Page, index: int, action: Callable[[], None],
                 landed: Callable[[], None], what: str,
                 selector: str = "#doc-body > p") -> float:
    """Block `index` keeps its pixel through `action`, in every frame.

    The press and the room it makes or takes away share one task, so a
    frame can only catch a move the reader failed to hold, a glide it
    chose instead, or something that resized the frame around the line.
    Half a pixel is the whole allowance: a scroll write lands on a whole
    pixel, and the design promises no more than that (R11, R12). Room
    standing below or above the document afterwards is the hold doing
    its job, not a move, so nothing here asks where the room went."""
    baseline = cast(float, page.evaluate(ARM_JS, [index, selector]))
    try:
        action()
        landed()
        harness.settle_reader(page)
    finally:
        tops = cast(list[float | None], page.evaluate(DISARM_JS))
    check(len(tops) >= 4, f"{what}: the recorder saw {len(tops)} frame(s), too few to judge a hold")
    check(all(top is not None for top in tops), f"{what}: block {index} left the body mid-press: {tops}")
    worst = max(abs(cast(float, top) - baseline) for top in tops)
    check(worst <= 0.5,
          f"{what}: block {index} moved {worst:.2f}px from {baseline:.2f} across {len(tops)} frames; "
          f"worst tops {sorted(cast(list[float], tops), key=lambda top: -abs(top - baseline))[:4]}")
    return worst


def check_bar_icon(found: Measured, shape: Shape, what: str) -> None:
    """The bookmark beside the hamburger, in the star's slot left of it."""
    icon = found["controls"]["doc-bookmark"]
    menu = found["controls"]["action-menu-open"]
    check(icon["box"] is not None and not icon["hidden"] and icon["display"] != "none",
          f"{what}: the bar's bookmark doesn't stand over an open document: {icon}")
    check(menu["box"] is not None, f"{what}: the hamburger has no box: {menu}")
    assert icon["box"] is not None and menu["box"] is not None
    box, hamburger = icon["box"], menu["box"]
    check(box["right"] <= hamburger["left"] + 1 and hamburger["left"] - box["right"] <= 20,
          f"{what}: the bookmark ({box}) isn't immediately left of the hamburger ({hamburger})")
    check(box["top"] < hamburger["bottom"] and hamburger["top"] < box["bottom"],
          f"{what}: the bookmark and the hamburger aren't on one line: {box} {hamburger}")
    check(box["width"] >= 40 and abs(box["height"] - hamburger["height"]) <= 2,
          f"{what}: the bookmark is {box['width']:.0f}x{box['height']:.0f}px beside a "
          f"{hamburger['width']:.0f}x{hamburger['height']:.0f}px hamburger at {shape.width}px")
    check(icon["hit"], f"{what}: the centre of the bar's bookmark isn't hittable: {icon}")


def check_blue_line(found: Measured, index: int, what: str) -> Line:
    """The channel's blue line in the document: the accent, solid, the
    word between two rules, and a real X at its end."""
    check(len(found["lines"]) == 1, f"{what}: {len(found['lines'])} lines stand: {brief(found)}")
    line = found["lines"][0]
    target = found["blocks"][index]
    check(line["before"] == index,
          f"{what}: the line stands before block {line['before']} ({line['before_text']!r}), not {index}")
    check(line["box"]["bottom"] <= target["top"] + 1 and line["box"]["height"] >= 24,
          f"{what}: the line {line['box']} hasn't its own room above {target}")
    if index:
        above = found["blocks"][index - 1]
        check(line["box"]["top"] >= above["bottom"] - 1,
              f"{what}: the line {line['box']} sits on the words above it {above}")
    check(line["word"] == "Bookmark" and line["role"] == "separator" and line["aria"] == "Bookmark",
          f"{what}: the line's word is {line['word']!r} as {line['role']!r}/{line['aria']!r}, "
          "not a Bookmark separator")
    solid: Rule = {"colour": found["accent"], "width": "2px", "style": "solid"}
    check(line["colour"] == found["accent"]
          and line["before_rule"] == solid and line["after_rule"] == solid,
          f"{what}: the line isn't a solid two-pixel rule in the accent {found['accent']}: {line}")
    clear = line["clear"]
    check(clear["box"]["width"] >= 48 and clear["box"]["height"] >= 48,
          f"{what}: the X is a {clear['box']['width']:.0f}x{clear['box']['height']:.0f}px target, under 48px")
    check(abs(clear["box"]["right"] - line["box"]["right"]) <= 2,
          f"{what}: the X {clear['box']} isn't at the line's end {line['box']}")
    check(clear["colour"] == found["accent"] and clear["label"] == "Remove bookmark",
          f"{what}: the X is {clear['colour']} named {clear['label']!r}")
    check(clear["hit"], f"{what}: the X's centre is covered by {clear['stack']!r}: {clear['box']}")
    return line


def shot(page: Page, shots: Path | None, name: str) -> None:
    if shots is not None:
        page.screenshot(path=str(shots / f"{name}.png"))


def open_document(page: Page, shape: Shape, name: str, marker: str) -> None:
    """Open `name` from the list, and wait for a settled copy of it.

    The fetch behind a first paint stands a notice at the body's head,
    and its removal moves every paragraph under it (`#2852`). Waiting it
    out is what keeps a late refresh from landing inside a placement or
    a frame recording, where it would read as the bookmark moving the
    reader."""
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    # The title, not the card's centre: which of the detail line's links falls
    # under the centre depends on the installed fonts.
    card = page.locator("#documents-list .doc-card", has_text=name).first.locator(".doc-title")
    if shape.touch:
        card.tap()
    else:
        card.click()
    browser_waits.wait_until(
        page,
        f"""() => (document.getElementById('doc-body')?.textContent || '')
          .includes({json.dumps(marker)})
          && document.querySelectorAll('#doc-body .doc-fetching').length === 0
          && !document.getElementById('docs-reader').hidden""",
        f"{name} to stand settled in the reader")
    harness.settle_reader(page)


def back_to_list(page: Page, shape: Shape) -> None:
    act(page, shape, "#doc-back")
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    browser_waits.wait_until(
        page,
        "() => !document.getElementById('doc-bookmark').getClientRects().length",
        "the bar's bookmark to leave with the reader")


def check_list_has_no_bookmark(page: Page, what: str) -> None:
    found = measure(page)
    icon = found["controls"]["doc-bookmark"]
    check(icon["box"] is None,
          f"{what}: the bookmark icon stands in the list, with no document open: {icon}")


def no_read_leg(page: Page, shape: Shape, label: str, shots: Path | None,
                notes: list[str], *, removal: bool = True) -> None:
    """A press with no read standing lines the first start on the screen.

    Paragraph 4 stands cut in half by the fold. The Read button's rule
    would happily start there, because a read should start on what's in
    front of the reader; a bookmark naming a chunk the reader is already
    halfway through is what the owner didn't ask for."""
    what = f"{label} no read"
    check_bar_icon(measure(page), shape, what)
    found = place(page, STRADDLER, "band.top - r.height / 2")
    band, straddler, target = found["band"], found["blocks"][STRADDLER], found["blocks"][NO_READ_TARGET]
    check(len(found["blocks"]) == PARAGRAPHS, f"{what}: the premise, {len(found['blocks'])} blocks drawn")
    check(not found["lines"], f"{what}: the premise, a line already stands: {brief(found)}")
    check(straddler["top"] < band["top"] - 10 and straddler["bottom"] > band["top"] + 10,
          f"{what}: the premise, paragraph {STRADDLER} doesn't straddle the fold, so this "
          f"placement can't tell the two rules apart: {brief(found)}")
    check(band["top"] <= target["top"] < band["foot"],
          f"{what}: the premise, paragraph {NO_READ_TARGET} doesn't start in the band: {brief(found)}")
    check(starts_on_screen(found)[:1] == [NO_READ_TARGET],
          f"{what}: the premise, starts on screen are {starts_on_screen(found)}: {brief(found)}")
    worst = held_through(
        page, NO_READ_TARGET,
        lambda: press(page, shape, "#doc-bookmark", "the bar's bookmark"),
        lambda: wait_line(page, NO_READ_TARGET, what), f"{what}, the line arriving")
    found = measure(page)
    line = check_blue_line(found, NO_READ_TARGET, what)
    check(found["controls"]["doc-bookmark"]["bookmarked"],
          f"{what}: the bar's icon doesn't say the document carries a bookmark")
    notes.append(f"{label}: no-read press lined paragraph {NO_READ_TARGET} past a straddler, "
                 f"held to {worst:.2f}px a frame, line {line['box']['height']:.0f}px in the accent "
                 f"with a {line['clear']['box']['width']:.0f}px X")
    shot(page, shots, f"{label}-1-no-read-line")
    if not removal:
        return
    # The X is the one part of the line that takes a tap, and the room
    # going away holds the same pixel the arrival held.
    worst = held_through(
        page, NO_READ_TARGET,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what), f"{what}, the X taking the line away")
    found = measure(page)
    check(not found["controls"]["doc-bookmark"]["bookmarked"],
          f"{what}: the icon still says bookmarked after the X")
    notes.append(f"{label}: the X took the one line away, held to {worst:.2f}px a frame")


def check_strip_bookmark(found: Measured, what: str) -> None:
    """Auto's slot, holding the bookmark instead: the same balance box at
    the row's left, and Auto with no box at all rather than a quiet one."""
    auto = found["controls"]["read-autoplay"]
    button = found["controls"]["read-bookmark"]
    balance = found["controls"]["read-steer-balance"]
    check(not found["strip_hidden"], f"{what}: the premise, the read strip isn't up")
    check(auto["hidden"] and auto["box"] is None and auto["display"] == "none",
          f"{what}: Auto still stands in a document read's strip: {auto}")
    check(button["box"] is not None and not button["hidden"],
          f"{what}: the strip offers no bookmark while a document reads: {button}")
    check(balance["box"] is not None, f"{what}: the balance box is gone: {balance}")
    assert button["box"] is not None and balance["box"] is not None
    box, slot = button["box"], balance["box"]
    check(box["left"] >= slot["left"] - 1 and box["right"] <= slot["right"] + 1
          and box["top"] >= slot["top"] - 1 and box["bottom"] <= slot["bottom"] + 1,
          f"{what}: the bookmark {box} isn't in Auto's slot {slot}")
    check(box["height"] >= 43.5, f"{what}: the strip bookmark is {box['height']:.0f}px tall")
    check(button["hit"], f"{what}: the strip bookmark's centre isn't hittable: {button}")


def strip_leg(page: Page, shape: Shape, label: str, blocks: list[str],
              shots: Path | None, notes: list[str]) -> None:
    """A read standing: the strip's press lines the highlighted chunk.

    Next twice, then the paragraph above the lit one placed just inside
    the band, so an earlier chunk starts on the screen as well whatever
    height the window leaves the reader. That's the whole point of the
    leg — a press that read the screen would line that earlier start, and
    only the reader's own position report can name the lit one. The held
    half leaves the read first and judges Next where the reader went,
    because following paused by that move mustn't drag them back
    (`#3398`); the walk, not the product, returns the lit chunk to the
    band before the held press, since the strip covering its X under the
    fold is an old premise rather than a fault to weaken the hold for."""
    what = f"{label} strip"
    # The picked source is decided asynchronously, so wait for the
    # shipped default to land on the toggle before flipping it, as the
    # read walk does (`#1549`).
    browser_waits.wait_until(
        page,
        """() => { const toggle = document.getElementById('audio-source');
                    return !!toggle && !toggle.hidden
                      && toggle.getAttribute('aria-checked') === 'true'; }""",
        f"{what}: the server voice to be the picked source")
    set_voice(page, shape.touch, "device")
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    harness.settle_reader(page)
    act(page, shape, "#read-aloud")
    harness.wait_count(page, f"1 of {PARAGRAPHS}")
    harness.wait_lit(page, blocks[0])
    state = harness.owner_state(page)
    check(state["kind"] == "document", f"{what}: the premise, the read isn't a document's: {state}")
    for index in (1, LIT_PLAYING):
        press(page, shape, "#read-next", "the strip's Next")
        harness.wait_count(page, f"{index + 1} of {PARAGRAPHS}")
        harness.wait_lit(page, blocks[index])
    browser_waits.wait_until(
        page,
        "() => readAloudOwner().nowPlaying && readAloudOwner().nowPlaying.paused === false",
        f"{what}: the device read to be playing")
    found = place(page, LIT_PLAYING - 1, "band.top + 40")
    lit = [at for at, one in enumerate(found["blocks"]) if one["lit"]]
    check(lit == [LIT_PLAYING], f"{what}: the premise, the light stands on {lit}: {brief(found)}")
    starts = starts_on_screen(found)
    check(bool(starts) and starts[0] < LIT_PLAYING,
          f"{what}: the premise, starts on screen are {starts}, so the lit chunk is the first "
          f"one and this press can't tell the two rules apart: {brief(found)}")
    check(found["band"]["top"] <= found["blocks"][LIT_PLAYING]["top"] < found["band"]["foot"],
          f"{what}: the premise, the lit chunk isn't in the band: {brief(found)}")
    check_strip_bookmark(found, what)
    bar = found["controls"]["control-bar"]
    if shape.touch:
        # `scrubber-full-width`: a phone puts the bar away in every view
        # while the strip stands, so the bar's icon is honestly
        # unreachable here and the strip's slot is the press's one home.
        check(bar["box"] is None and bar["display"] == "none",
              f"{what}: the phone's control bar still stands under a read: {bar}")
        check(found["controls"]["doc-bookmark"]["box"] is None,
              f"{what}: the bar's bookmark is reachable on a phone mid-read, bar away or not")
        notes.append(f"{label}: the bar is away while the strip stands, as in every view")
    else:
        check(bar["box"] is not None, f"{what}: a desk put its bar away for a read: {bar}")
    worst = held_through(
        page, LIT_PLAYING,
        lambda: press(page, shape, "#read-bookmark", "the strip's bookmark"),
        lambda: wait_line(page, LIT_PLAYING, what), f"{what}, the line arriving mid-read")
    found = measure(page)
    check_blue_line(found, LIT_PLAYING, what)
    check(found["controls"]["read-bookmark"]["bookmarked"]
          and found["controls"]["doc-bookmark"]["bookmarked"],
          f"{what}: the buttons don't both say bookmarked: {brief(found)}")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused") is False,
          f"{what}: bookmarking paused the read it was pressed under")
    notes.append(f"{label}: playing, the strip press lined the lit paragraph {LIT_PLAYING} with "
                 f"paragraph {starts[0]} starting above it, Auto away, held to {worst:.2f}px")
    shot(page, shots, f"{label}-2-strip-playing")

    # Held, the press moves the one line rather than adding another. A
    # pause keeps the read's report, so the lit chunk still names the
    # place; nothing here reads the screen back to decide.
    #
    # Next isn't entitled to bring that chunk to the reader, though. The
    # playing placement was itself a cancelling move the hold reads as
    # the reader leaving (`#3398`), so following stands paused, and on
    # the phone the next chunk happened to stand under the strip while a
    # desk could still see it — where following would legitimately
    # resume and lift it clear. The reader therefore leaves properly in
    # both windows, next chunk included, so the no-drag judgement below
    # doesn't depend on which window the walk is in. The paragraph-hold
    # walk covers the real wheel and touch drag; a scripted move has the
    # same cancelling shape, as the playing placement just proved.
    found = place(page, LIT_HELD + 3, "band.top + 40")
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [LIT_PLAYING],
          f"{what}: the premise, the reader left a light that isn't on {LIT_PLAYING}: "
          f"{brief(found)}")
    check(found["blocks"][LIT_HELD]["bottom"] <= found["band"]["top"] + 0.5,
          f"{what}: the premise, the reader hasn't left paragraph {LIT_HELD} wholly "
          f"above the band, so Next can't tell a drag from a resume: {brief(found)}")
    before_next = found["band"]["scroll_top"]
    press(page, shape, "#read-next", "the strip's Next")
    harness.wait_count(page, f"{LIT_HELD + 1} of {PARAGRAPHS}")
    harness.wait_lit(page, blocks[LIT_HELD])
    harness.settle_reader(page)
    found = measure(page)
    moved = found["band"]["scroll_top"] - before_next
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [LIT_HELD],
          f"{what}: Next didn't light {LIT_HELD} where it stood: {brief(found)}")
    check(abs(moved) <= 1.0,
          f"{what}: Next dragged the reader {moved:+.1f}px back to a read they'd left: "
          f"{brief(found)}")
    check(found["blocks"][LIT_HELD]["bottom"] <= found["band"]["top"] + 0.5,
          f"{what}: Next brought paragraph {LIT_HELD} into the band of a reader who'd "
          f"left it: {brief(found)}")
    notes.append(f"{label}: Next lit paragraph {LIT_HELD} where it stood, "
                 f"the scroller moved {moved:+.2f}px")
    act(page, shape, "#read-aloud")
    browser_waits.wait_until(
        page,
        "() => readAloudOwner().nowPlaying && readAloudOwner().nowPlaying.paused === true",
        f"{what}: the read to be held")
    harness.settle_reader(page)
    # The walk returns the lit chunk, since the product rightly won't.
    # The paragraph above it goes just inside the band, in the playing
    # half's own placement, so an earlier chunk still starts on the
    # screen: returning the lit chunk alone would make it the first
    # start, and a press that had lost the held report and fallen back
    # to reading the screen would line it anyway. The line's X gets the
    # same honesty — the premise below wants its 48px inside the band,
    # and `check_blue_line` still wants its centre hittable after the
    # press, React and all.
    found = place(page, LIT_HELD - 1, "band.top + 40")
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [LIT_HELD],
          f"{what}: the premise, the held light isn't on {LIT_HELD}: {brief(found)}")
    check([one["before"] for one in found["lines"]] == [LIT_PLAYING],
          f"{what}: the premise, the line isn't where the playing press left it: {brief(found)}")
    starts = starts_on_screen(found)
    check(bool(starts) and starts[0] < LIT_HELD,
          f"{what}: the premise, starts on screen are {starts}, so the held chunk is the "
          f"first one and this press can't tell the two rules apart: {brief(found)}")
    check(found["band"]["top"] + 48 <= found["blocks"][LIT_HELD]["top"] < found["band"]["foot"],
          f"{what}: the premise, the held chunk and the room its line's X needs aren't "
          f"in the band: {brief(found)}")
    check_strip_bookmark(found, what)
    if shape.touch:
        check(found["controls"]["control-bar"]["box"] is None,
              f"{what}: holding the read brought the phone's bar back: {found['controls']['control-bar']}")
    worst = held_through(
        page, LIT_HELD,
        lambda: press(page, shape, "#read-bookmark", "the strip's bookmark"),
        lambda: wait_line(page, LIT_HELD, what), f"{what}, the line moving under a held read")
    found = measure(page)
    check_blue_line(found, LIT_HELD, what)
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused") is True,
          f"{what}: bookmarking resumed a held read")
    notes.append(f"{label}: held, the press moved the one line to paragraph {LIT_HELD}, "
                 f"held to {worst:.2f}px")
    shot(page, shots, f"{label}-3-strip-held")

    # Stopping gives the slot back, so the next message read finds its
    # Auto standing and no bookmark beside it.
    act(page, shape, "#read-aloud-stop")
    harness.wait_stopped(page)
    browser_waits.wait_until(
        page,
        """() => document.getElementById('read-bookmark').hidden
          && !document.getElementById('read-autoplay').hidden""",
        f"{what}: Auto to take its slot back once the document read stops")
    found = measure(page)
    check([one["before"] for one in found["lines"]] == [LIT_HELD],
          f"{what}: stopping the read took the bookmark with it: {brief(found)}")


def huge_leg(page: Page, shape: Shape, label: str, notes: list[str]) -> None:
    """One chunk covering the screen whole takes the bookmark itself.

    Refusing here would leave the press doing nothing in exactly the
    documents that need bookmarks most, so the covering paragraph is
    the answer where no chunk starts in the band."""
    what = f"{label} huge"
    found = place(page, 1, "band.top - (r.height - (band.foot - band.top)) / 2")
    band, huge = found["band"], found["blocks"][1]
    check(len(found["blocks"]) == 3, f"{what}: the premise, {len(found['blocks'])} blocks drawn")
    check(huge["top"] < band["top"] - 10 and huge["bottom"] > band["foot"] + 10,
          f"{what}: the premise, the middle paragraph doesn't cover the band: {brief(found)}")
    check(starts_on_screen(found) == [],
          f"{what}: the premise, starts on screen are {starts_on_screen(found)}: {brief(found)}")
    worst = held_through(
        page, 1,
        lambda: press(page, shape, "#doc-bookmark", "the bar's bookmark"),
        lambda: wait_line(page, 1, what), f"{what}, the line arriving")
    found = measure(page)
    check([one["before"] for one in found["lines"]] == [1],
          f"{what}: the line isn't before the covering paragraph: {brief(found)}")
    check(found["lines"][0]["colour"] == found["accent"],
          f"{what}: the huge document's line isn't in the accent")
    notes.append(f"{label}: a chunk covering the screen took the line before itself, "
                 f"held to {worst:.2f}px")


def short_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """A document that fits the screen whole still holds its paragraph.

    There's nothing to scroll before the press, and the line's room
    by itself isn't enough to change that, so a measured nudge would
    clamp to nothing and leave the paragraph a line's height down the
    screen. The scroll owner adds the room it lacks below instead,
    which is why the reader can stand scrolled in a document that
    fits; the paragraph's pixel is the claim, not where the room is."""
    what = "ends short"
    found = scroll_to(page, "0")
    band = found["band"]
    check(len(found["blocks"]) == 3, f"{what}: the premise, {len(found['blocks'])} blocks drawn")
    check(not found["lines"], f"{what}: the premise, a line already stands: {brief(found)}")
    check(band["scroll_top"] == 0 and foot_gap(found) <= 0,
          f"{what}: the premise, the document scrolls by {foot_gap(found):.0f}px, "
          f"so a plain nudge would have somewhere to go: {brief(found)}")
    check(found["blocks"][-1]["bottom"] <= band["bottom"] - 80,
          f"{what}: the premise, the last paragraph ends at "
          f"{found['blocks'][-1]['bottom']:.0f} in a scroller ending at {band['bottom']:.0f}, "
          "so the line's own room could make this document scrollable")
    check(starts_on_screen(found)[:1] == [0],
          f"{what}: the premise, starts on screen are {starts_on_screen(found)}: {brief(found)}")
    worst = held_through(
        page, 0,
        lambda: press(page, shape, "#doc-bookmark", "the bar's bookmark"),
        lambda: wait_line(page, 0, what), f"{what}, the line arriving")
    found = measure(page)
    check_blue_line(found, 0, what)
    check(found["band"]["scroll_top"] > 10,
          f"{what}: the reader stands at {found['band']['scroll_top']:.1f} after the press, "
          "so no room arrived below to hold the paragraph with")
    notes.append(f"ends: a document that fits the screen held its first paragraph to "
                 f"{worst:.2f}px a frame, the room standing below it")
    # Back to the head, where the owner takes that room away again, so
    # the next document doesn't open standing in this one's floor.
    scroll_to(page, "0")


def top_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """A clear standing at a scroll of nothing holds the paragraph.

    The mirror of the short document: the line goes away, and the
    scroller can't go negative to give back room it never had above,
    so a plain nudge would leave every paragraph a line's height up
    the screen. Room above the document holds it instead, and the
    scroll honestly stays at nothing."""
    what = "ends top"
    found = scroll_to(page, "0")
    check(len(found["blocks"]) == ENDS_PARAGRAPHS,
          f"{what}: the premise, {len(found['blocks'])} blocks drawn")
    check(not found["lines"], f"{what}: the premise, a line already stands: {brief(found)}")
    check(foot_gap(found) > 200,
          f"{what}: the premise, this document barely scrolls ({foot_gap(found):.0f}px), "
          "so the top here isn't a long document's top")
    check(starts_on_screen(found)[:1] == [0],
          f"{what}: the premise, starts on screen are {starts_on_screen(found)}: {brief(found)}")
    press(page, shape, "#doc-bookmark", "the bar's bookmark")
    wait_line(page, 0, what)
    found = scroll_to(page, "0")
    check(found["band"]["scroll_top"] == 0,
          f"{what}: the premise, the reader parked at {found['band']['scroll_top']:.1f}, not the top")
    check_blue_line(found, 0, what)
    worst = held_through(
        page, 0,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what), f"{what}, the X taking the line away")
    found = measure(page)
    check(found["band"]["scroll_top"] == 0,
          f"{what}: the reader stands at {found['band']['scroll_top']:.1f} after the clear, "
          "so the hold came from a scroll nobody had room for")
    notes.append(f"ends: a clear at a scroll of nothing held the first paragraph to "
                 f"{worst:.2f}px a frame, the room standing above it")
    # Down past that room, where the owner reclaims it unseen, and back
    # to the head for the foot leg's read.
    scroll_to(page, "600")
    scroll_to(page, "0")


def jump_read(page: Page, shape: Shape, blocks: list[str], index: int) -> None:
    """Take the standing read to block `index` by its navigator tick,
    waiting on the strip's count and the light, as the read walk does.
    One chunk is exactly one block, and its tick carries that block."""
    act(page, shape, f'#doc-nav .doc-nav-chunks .doc-nav-chunk[data-start="{index}"]')
    harness.wait_count(page, f"{index + 1} of {len(blocks)}")
    harness.wait_lit(page, blocks[index])
    harness.settle_reader(page)


def foot_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """A clear and a press parked at the foot hold the lit paragraph.

    A plain foot isn't a clamped case by itself: a line arriving
    there grows the maximum scroll by exactly its own room, and a
    line going away shrinks it by the same, so the target rides the
    clamp to the right pixel either way. A read standing is what
    makes the foot honest. The line stands below the lit paragraph,
    since the clear holds the paragraph being read rather than the
    line's own; taking the line away lets the foot rise under the
    light, and the room that holds it then stands below the document.
    The press after it, with the reader still parked in that room,
    asks for a line's height past every maximum the document has,
    which is the write a plain nudge would clamp whole.

    Which paragraphs those are comes from the rects at the foot,
    because the strip's and the chips' clearance decide how much of
    the document the band holds there. The margins leave the line's
    X clear of the status pill over the strip."""
    what = "ends foot"
    blocks = ends_paragraphs()
    stand_device_voice(page, shape, what)
    scroll_to(page, "0")
    act(page, shape, "#read-aloud")
    harness.wait_count(page, f"1 of {len(blocks)}")
    harness.wait_lit(page, blocks[0])
    # The last block first, so the strip and whatever chips stand at
    # the foot are the ones this leg will park under when it measures.
    jump_read(page, shape, blocks, len(blocks) - 1)
    found = scroll_to(page, "root.scrollHeight")
    check(foot_gap(found) <= 1.5,
          f"{what}: the premise, {foot_gap(found):.1f}px of scroll stands below the reader, "
          f"so this isn't the foot: {brief(found)}")
    band = found["band"]
    pairs = [at for at in range(len(blocks) - 1)
             if found["blocks"][at]["top"] >= band["top"] + 70
             and found["blocks"][at + 1]["top"] <= band["foot"] - 60]
    check(bool(pairs),
          f"{what}: the premise, no lit paragraph with a line's room below it stands "
          f"in the band at the foot: {brief(found)}")
    lit, lined = pairs[0], pairs[0] + 1
    # Line the paragraph below the lit one, then bring the light back
    # and park at the foot again. Both jumps are real ticks; the press
    # is the strip's own.
    jump_read(page, shape, blocks, lined)
    press(page, shape, "#read-bookmark", "the strip's bookmark")
    wait_line(page, lined, what)
    jump_read(page, shape, blocks, lit)
    found = scroll_to(page, "root.scrollHeight")
    check(foot_gap(found) <= 1.5,
          f"{what}: the premise, the reader parked {foot_gap(found):.1f}px short of the foot: "
          f"{brief(found)}")
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [lit],
          f"{what}: the premise, the light isn't on {lit}: {brief(found)}")
    check_blue_line(found, lined, what)
    check(found["blocks"][lit]["bottom"] > found["band"]["top"] + 40
          and found["blocks"][lit]["top"] < found["band"]["foot"],
          f"{what}: the premise, the lit paragraph isn't on the screen to hold: {brief(found)}")
    worst_clear = held_through(
        page, lit,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what), f"{what}, the X taking the line away")
    found = measure(page)
    check(foot_gap(found) <= 1.5,
          f"{what}: the clear left the reader {foot_gap(found):.1f}px short of the foot, "
          "so the press after it wouldn't be parked where the room stands")
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [lit],
          f"{what}: clearing the line moved the read off {lit}: {brief(found)}")
    worst_press = held_through(
        page, lit,
        lambda: press(page, shape, "#read-bookmark", "the strip's bookmark"),
        lambda: wait_line(page, lit, what), f"{what}, the line arriving at the foot")
    found = measure(page)
    check_blue_line(found, lit, what)
    check(foot_gap(found) <= 1.5,
          f"{what}: the press left {foot_gap(found):.1f}px below a reader parked at the foot")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused") is False,
          f"{what}: bookmarking at the foot paused the read")
    notes.append(f"ends: parked at the foot, a clear below the lit paragraph and a press "
                 f"on it held paragraph {lit} to {worst_clear:.2f}px and "
                 f"{worst_press:.2f}px a frame, the room standing below it")
    act(page, shape, "#read-aloud-stop")
    harness.wait_stopped(page)
    # To the head, where the owner takes the floor away, before the
    # nested document opens in this same scroller.
    scroll_to(page, "0")


class Nested(TypedDict):
    band: Band
    items: list[Block]
    paragraphs: list[Block]
    lines: int
    before_item: int
    line_box: Box | None


NESTED_JS = "() => {" + BAND_JS + """
  const box = (node) => {
    if (!node || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, left: r.left, right: r.right,
             width: r.width, height: r.height };
  };
  const drawn = (el) => ({ ...box(el),
    text: (el.textContent || '').trim().slice(0, 48),
    lit: el.getAttribute('data-reading-block') === 'current' });
  const items = [...document.querySelectorAll('#doc-body li')];
  const lines = [...document.querySelectorAll('#doc-body .doc-bookmark-line')];
  return {
    band: { ...band, bottom: view.bottom, scroll_top: root.scrollTop,
            scroll_height: root.scrollHeight, client_height: root.clientHeight },
    items: items.map(drawn),
    paragraphs: blocks.map(drawn),
    lines: lines.length,
    before_item: lines.length === 1 ? items.indexOf(lines[0].nextElementSibling) : -1,
    line_box: lines.length === 1 ? box(lines[0]) : null,
  };
}"""


def nested_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """A covering list item is the deepest one, not the first.

    Blocks nest in the reader's block walk, so an outer item, the
    item under it and the deepest item under that can all cover the
    band at once, with nothing starting there. Keeping the first
    covering span would line the whole outer item; the deepest is
    the chunk the reader is actually in, and its line stands inside
    the deepest list, before that item alone.

    The Markdown renderer draws every item flat for now, indentation
    or not, so no document the server can serve arrives nested yet.
    The leg therefore reshapes the drawn list into the nesting its
    source asked for — the same three items, in the same order, so
    block N still means the same words — and everything after that
    is the real press: the reader's own block walk, placement, line
    and hold. When the renderer learns to nest, the reshaping is the
    only part that should go."""
    what = "nested"
    scroll_to(page, "0")
    before = cast(Nested, page.evaluate(NESTED_JS))
    check(len(before["items"]) == 3 and len(before["paragraphs"]) == 2 and before["lines"] == 0,
          f"{what}: the premise, the document drew {len(before['items'])} items and "
          f"{len(before['paragraphs'])} paragraphs with {before['lines']} lines")
    check(before["items"][2]["text"].startswith("Nested deepest item"),
          f"{what}: the premise, the items aren't in source order: "
          f"{[one['text'] for one in before['items']]}")
    page.evaluate(
        """() => {
          const items = [...document.querySelectorAll('#doc-body li')];
          const inner = document.createElement('ul');
          inner.append(items[1]);
          items[0].append(inner);
          const deepest = document.createElement('ul');
          deepest.append(items[2]);
          items[1].append(deepest);
        }""")
    harness.settle_reader(page)
    # The deepest item centred over the band, as the huge leg places
    # its paragraph; its parents cover the band with it, which the
    # premise below proves rather than assumes.
    place(page, 2, "band.top - (r.height - (band.foot - band.top)) / 2", "#doc-body li")
    found = cast(Nested, page.evaluate(NESTED_JS))
    band = found["band"]
    check(len(found["items"]) == 3, f"{what}: the premise, {len(found['items'])} items after nesting")
    for at, one in enumerate(found["items"]):
        check(one["top"] < band["top"] - 10 and one["bottom"] > band["foot"] + 10,
              f"{what}: the premise, item {at} ({one['top']:.0f} to {one['bottom']:.0f}) "
              f"doesn't cover the band ({band['top']:.0f} to {band['foot']:.0f}), "
              "so this placement can't tell the deepest from its parents")
    starts = [one["text"][:24] for one in found["paragraphs"] + found["items"]
              if band["top"] - 0.5 <= one["top"] < band["foot"]]
    check(not starts,
          f"{what}: the premise, {starts} start(s) in the band, so the press would "
          "take a start rather than the covering chunk")
    worst = held_through(
        page, 2,
        lambda: press(page, shape, "#doc-bookmark", "the bar's bookmark"),
        lambda: browser_waits.wait_until(
            page,
            """() => {
              const items = [...document.querySelectorAll('#doc-body li')];
              const lines = [...document.querySelectorAll('#doc-body .doc-bookmark-line')];
              return lines.length === 1 && lines[0].nextElementSibling === items[2];
            }""",
            f"{what}: one line before the deepest item"),
        f"{what}, the line arriving", selector="#doc-body li")
    found = cast(Nested, page.evaluate(NESTED_JS))
    check(found["lines"] == 1 and found["before_item"] == 2,
          f"{what}: the line stands before item {found['before_item']}, not the deepest: {found}")
    line_box = found["line_box"]
    check(line_box is not None and line_box["bottom"] <= found["items"][2]["top"] + 1
          and line_box["height"] >= 24,
          f"{what}: the line {line_box} hasn't its own room above the deepest item")
    drawn = measure(page)
    check(drawn["lines"][0]["colour"] == drawn["accent"],
          f"{what}: the deepest item's line isn't in the accent")
    notes.append(f"nested: the deepest of three covering items took the line before "
                 f"itself, held to {worst:.2f}px a frame")


# The between case, where the bookmark's room and the lit paragraph's
# hold (`#3398 highlighted-paragraph-hold`) meet in one document. The
# agreed shape is that the lit paragraph wins while a read stands:
# `drawBookmark` holds the lit block in the same synchronous act that
# moves the line's room, so the hold's mutation watch should see only
# the net result. Neither lane's walk could prove that. The strip leg
# above moves a line that stood on the previous lit paragraph, and its
# short leg has no read standing at all, so these legs run at assembly
# and nowhere earlier.
#
# A synchronous press and a later layout condition want different
# recorders, and the difference isn't ceremony. The press takes
# `held_through`'s per-frame trace, because the line and the correction
# share one task and a frame can only catch a move nobody held. A
# reflow takes the condition probe below, sampled from observers
# registered after the page's own: an animation frame runs before the
# size observers in the same rendering update, so it would catch layout
# the hold was about to correct and no paint ever showed. That's the
# paragraph-hold walk's probe, borrowed for its reason.
CONDITION_ARM_JS = """(index) => {
  const probe = { index, tops: [] };
  window.__docConditionProbe = probe;
  const sample = () => {
    const el = [...document.querySelectorAll('#doc-body > p')][probe.index];
    probe.tops.push(el ? el.getBoundingClientRect().top : null);
  };
  probe.sample = sample;
  sample();
  probe.resize = new ResizeObserver(sample);
  probe.resize.observe(document.getElementById('doc-body'));
  probe.resize.observe(document.getElementById('scroll-area'));
  probe.mutation = new MutationObserver(sample);
  probe.mutation.observe(document.getElementById('doc-body'), { childList: true, subtree: true });
}"""

CONDITION_DISARM_JS = """() => {
  const probe = window.__docConditionProbe;
  probe.sample();
  probe.resize.disconnect();
  probe.mutation.disconnect();
  return probe.tops;
}"""


def body_size(page: Page) -> tuple[float, float]:
    size = cast(dict[str, float], page.evaluate(
        "() => { const box = document.getElementById('doc-body').getBoundingClientRect();"
        " return { width: box.width, height: box.height }; }"))
    return float(size["width"]), float(size["height"])


def check_reflow(page: Page, before: tuple[float, float], what: str) -> None:
    """A reflow's premise: the body's own box really changed.

    Judging only that a paragraph didn't move, or that a scroller didn't,
    would let a leg pass over a layout that never moved either. The
    paragraph-hold walk owes its legs the same premise for that reason.
    """
    after = body_size(page)
    moved = max(abs(after[0] - before[0]), abs(after[1] - before[1]))
    check(moved > 10,
          f"{what}: the premise, the body went {before[0]:.1f}x{before[1]:.1f} to "
          f"{after[0]:.1f}x{after[1]:.1f}, so nothing reflowed to judge the hold through")


def held_through_conditions(page: Page, index: int, action: Callable[[], None],
                            landed: Callable[[], None], what: str) -> float:
    """Block `index` keeps its pixel through one layout condition.

    One pixel rather than the press's half, which is the paragraph-hold
    walk's allowance and for its reason: a scroll write lands on a whole
    pixel, and the correction here answers a reflow whose drift needn't
    be whole. The worst sample matters as much as where it ended, since
    a correction a paint late still showed the reader their paragraph
    somewhere else.
    """
    baseline = measure(page)["blocks"][index]["top"]
    before = body_size(page)
    page.evaluate(CONDITION_ARM_JS, index)
    try:
        action()
        landed()
        harness.settle_reader(page)
    finally:
        tops = cast(list[float | None], page.evaluate(CONDITION_DISARM_JS))
    check_reflow(page, before, what)
    check(bool(tops) and all(top is not None for top in tops),
          f"{what}: block {index} left the body mid-condition: {tops}")
    worst = max(abs(cast(float, top) - baseline) for top in tops)
    check(worst <= 1.0,
          f"{what}: block {index} moved {worst:.2f}px from {baseline:.2f} over "
          f"{len(tops)} condition samples; a hold the bookmark press had quietly "
          f"broken would read exactly like this: {tops}")
    return worst


def larger_root(page: Page) -> ElementHandle:
    """A reader's larger system font, as the paragraph-hold walk stands it in."""
    return page.add_style_tag(content="html { font-size: 150% !important; }")


def wait_root_font(page: Page, larger: bool, what: str) -> None:
    browser_waits.wait_until(
        page,
        "() => Number.parseFloat(getComputedStyle(document.documentElement).fontSize) "
        + ("> 20" if larger else "<= 20"),
        f"{what}: the root font never {'grew' if larger else 'came back'}")


def stand_device_voice(page: Page, shape: Shape, what: str) -> None:
    """The device voice, once the toggle stands decided (`#1549`).

    The desk walk already picked it and a reload kept it, so this waits
    for a decision rather than for the shipped default the strip leg
    waits for in a fresh context.
    """
    browser_waits.wait_until(
        page,
        """() => { const toggle = document.getElementById('audio-source');
                    return !!toggle && !toggle.hidden
                      && readAloudOwner().agentReadAloud !== null
                      && readAloudOwner().agentReadAloud !== undefined; }""",
        f"{what}: the voice toggle to stand decided")
    set_voice(page, shape.touch, "device")


def start_held_read(page: Page, shape: Shape, blocks: list[str], what: str) -> None:
    """Read from the head on the device voice, then hold it where it lit.

    Held for the paragraph-hold walk's reason: that voice says 400ms a
    character, so one block outruns the page's 60-second speech watchdog
    and a hot host could let the watchdog decide a leg. The hold doesn't
    ask whether the voice is speaking, and a navigator jump cues its
    target held and paints it at once, so every move after this is one
    the walk asked for. The utterance has to have started before the
    pause, or a seek would supersede a pending read with a fresh
    speaking one and put the watchdog back over the legs.
    """
    stand_device_voice(page, shape, what)
    scroll_to(page, "0")
    act(page, shape, "#read-aloud")
    harness.wait_count(page, f"1 of {len(blocks)}")
    harness.wait_lit(page, blocks[0])
    browser_waits.wait_until(
        page,
        """() => { const owner = readAloudOwner();
                    return owner.pendingRead === null && !!owner.nowPlaying
                      && owner.nowPlaying.paused === false
                      && window.deviceSpeech.some((one) => one.started !== null)
                      && document.getElementById('read-aloud-label')?.textContent.trim() === 'Pause'; }""",
        f"{what}: the device read to start speaking with Pause on offer")
    act(page, shape, "#read-aloud")
    browser_waits.wait_until(
        page,
        """() => { const owner = readAloudOwner();
                    return !!owner.nowPlaying && owner.nowPlaying.paused === true
                      && document.getElementById('read-steer')?.getAttribute('data-paused') === 'true'; }""",
        f"{what}: Pause to hold the document read")
    harness.settle_reader(page)


def wheel_away(page: Page, index: int, what: str) -> None:
    """The reader's own hand, until block `index` stands wholly above the band.

    A real wheel repeated on the condition rather than priced in pixels,
    as the paragraph-hold walk leaves a read: momentum differs by host,
    and what the leg needs is a reader who has plainly left.
    """
    for _ in range(8):
        found = measure(page)
        if found["blocks"][index]["bottom"] <= found["band"]["top"]:
            return
        box = page.locator("#scroll-area").bounding_box()
        check(box is not None, f"{what}: the scroller has no box to wheel over")
        assert box is not None
        page.mouse.move(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
        page.mouse.wheel(0, 900)
        harness.settle_reader(page)
    found = measure(page)
    check(found["blocks"][index]["bottom"] <= found["band"]["top"],
          f"{what}: the reader's own wheel never left block {index}: {brief(found)}")


BETWEEN_LIT = 6
BETWEEN_LINED = 13


def between_long_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """Acts one and three: a line arriving between, then a hand that leaves.

    The line stands well below the light, put there by jumping the read
    to it and back, so the strip press takes the old room away below the
    lit paragraph and brings the new room in above it in one synchronous
    act. One scroll position can't keep both blocks put through that,
    and the lit one is the one that has to win. Holding its pixel across
    the press isn't the whole claim, though: a hold the press quietly
    broke would leave the pixel exactly where the press put it, and only
    a later layout condition can tell a standing hold from a broken one.
    So the root font grows to 150% and comes back, each under the
    condition probe, and the paragraph owes its pixel to both.

    Then a real wheel leaves the read, and a following reflow must move
    the scroller by nothing. Without that act a hold that never lets go
    would look like success all the way through this leg.

    The placement is the landing's own throughout. A scripted scroll
    while the hold stands is itself the cancelling shape the hold reads
    as a reader moving, so the walk never writes the scroller between
    the jump back and the wheel.
    """
    what = "between long"
    blocks = ends_paragraphs()
    start_held_read(page, shape, blocks, what)
    jump_read(page, shape, blocks, BETWEEN_LINED)
    press(page, shape, "#read-bookmark", "the strip's bookmark")
    wait_line(page, BETWEEN_LINED, what)
    jump_read(page, shape, blocks, BETWEEN_LIT)
    found = measure(page)
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [BETWEEN_LIT],
          f"{what}: the premise, the light isn't on {BETWEEN_LIT}: {brief(found)}")
    check([one["before"] for one in found["lines"]] == [BETWEEN_LINED],
          f"{what}: the premise, the line isn't where the jump left it: {brief(found)}")
    apart = found["blocks"][BETWEEN_LINED]["top"] - found["blocks"][BETWEEN_LIT]["bottom"]
    check(apart > 200,
          f"{what}: the premise, the lined paragraph stands {apart:.0f}px below the lit "
          f"one, so the line's room isn't plainly between two blocks: {brief(found)}")
    check(found["band"]["scroll_top"] > 100 and foot_gap(found) > 100,
          f"{what}: the premise, the reader stands at {found['band']['scroll_top']:.0f} "
          f"with {foot_gap(found):.0f}px below, so a clamp rather than the holds could "
          "decide where the paragraph ends up")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused") is True,
          f"{what}: the premise, the jumps didn't cue their targets held")
    check_strip_bookmark(found, what)
    worst = held_through(
        page, BETWEEN_LIT,
        lambda: press(page, shape, "#read-bookmark", "the strip's bookmark"),
        lambda: wait_line(page, BETWEEN_LIT, what), f"{what}, the line arriving between")
    found = measure(page)
    check([one["before"] for one in found["lines"]] == [BETWEEN_LIT]
          and found["lines"][0]["colour"] == found["accent"],
          f"{what}: the one line isn't the accent's, before the lit paragraph: {brief(found)}")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused") is True,
          f"{what}: bookmarking between the blocks resumed a held read")
    font: list[ElementHandle] = []
    worst_grew = held_through_conditions(
        page, BETWEEN_LIT, lambda: font.append(larger_root(page)),
        lambda: wait_root_font(page, True, what),
        f"{what}, the root font at 150% after the press")
    worst_back = held_through_conditions(
        page, BETWEEN_LIT, lambda: font[0].evaluate("el => el.remove()"),
        lambda: wait_root_font(page, False, what),
        f"{what}, the root font back after the press")
    notes.append(f"between: a line {apart:.0f}px below the light moved onto the lit "
                 f"paragraph {BETWEEN_LIT}, held to {worst:.2f}px a frame, and the hold "
                 f"the press left standing restored it through a 150% root font and back "
                 f"({worst_grew:.2f}px, {worst_back:.2f}px a condition)")

    # Act three. The hand is real, and what it has to break is the hold
    # the two reflows just proved was standing.
    before_wheel = measure(page)["band"]["scroll_top"]
    wheel_away(page, BETWEEN_LIT, what)
    found = measure(page)
    check(found["band"]["scroll_top"] > before_wheel + 100,
          f"{what}: the premise, the wheel moved the reader from {before_wheel:.0f} to "
          f"{found['band']['scroll_top']:.0f}, so they never plainly left")
    parked = found["band"]["scroll_top"]
    before_body = body_size(page)
    font.append(larger_root(page))
    wait_root_font(page, True, what)
    harness.settle_reader(page)
    check_reflow(page, before_body, f"{what}, a reflow after the wheel away")
    moved = measure(page)["band"]["scroll_top"] - parked
    check(abs(moved) <= 1.0,
          f"{what}: a reflow after the reader wheeled away dragged the scroller "
          f"{moved:+.1f}px from {parked:.0f}, so the hold never let go")
    notes.append(f"between: a real wheel away broke the hold, and a following 150% root "
                 f"font moved the scroller {moved:+.2f}px")
    # The font coming back can honestly clamp a reader parked past the
    # shrunken foot, so nothing judges that move; it's cleanup.
    font[1].evaluate("el => el.remove()")
    harness.settle_reader(page)
    act(page, shape, "#read-aloud-stop")
    harness.wait_stopped(page)
    scroll_to(page, "0")


def between_short_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """Act two: the short document, with a read standing where the floor is.

    This is the paragraph hold's own named caveat. The document fits the
    screen with nothing to scroll, so the strip press can only hold the
    lit pixel if the scroll owner's floor arrives below it, and that
    floor raises the very maximum the hold's foot-clamp test compares
    against. A taller window then clamps the reader back up onto the
    raised maximum, in the exact shape of a reader scrolling — scroller
    and block going opposite ways by the same amount — and the hold has
    to recognise it as a clamp rather than a hand.

    The window coming back is what judges that recognition, because
    nothing at the clamped place can. A hold that stands retries the
    landing's pixel as soon as the room returns, while one that read
    the clamp as the reader leaving has paused following and leaves the
    paragraph where the clamp put it. The growth takes half the floor's
    scroll rather than a named number of pixels, so the clamp neither
    reaches the head — where the scroll watch takes the floor away
    altogether — nor leaves the two outcomes within a pixel of each
    other. A root-font growth wouldn't do this work here: at a raised
    foot the hold's own nudge is entitled to clamp, so a paragraph that
    didn't come back would prove nothing about the recognition.
    """
    what = "between short"
    blocks = between_short_paragraphs()
    start_held_read(page, shape, blocks, what)
    found = measure(page)
    band = found["band"]
    check(len(found["blocks"]) == len(blocks),
          f"{what}: the premise, {len(found['blocks'])} blocks drawn")
    check(not found["lines"], f"{what}: the premise, a line already stands: {brief(found)}")
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [0],
          f"{what}: the premise, the read doesn't stand on the first paragraph: {brief(found)}")
    check(band["scroll_top"] == 0 and foot_gap(found) <= 0,
          f"{what}: the premise, the document scrolls by {foot_gap(found):.0f}px with the "
          f"strip standing, so the press wouldn't need a floor: {brief(found)}")
    check_strip_bookmark(found, what)
    worst = held_through(
        page, 0,
        lambda: press(page, shape, "#read-bookmark", "the strip's bookmark"),
        lambda: wait_line(page, 0, what), f"{what}, the line arriving")
    found = measure(page)
    check_blue_line(found, 0, what)
    stood = found["band"]["scroll_top"]
    lit_top = found["blocks"][0]["top"]
    check(stood > 10,
          f"{what}: the reader stands at {stood:.1f} after the press, so no floor "
          "arrived below to hold the lit paragraph with")
    check(stood >= 20 and foot_gap(found) <= 1.5,
          f"{what}: the premise, the reader stands at {stood:.1f} with "
          f"{foot_gap(found):.1f}px below, not parked on a raised maximum a taller "
          f"window can clamp by a discriminating amount: {brief(found)}")
    check(page.evaluate("() => readAloudOwner().nowPlaying?.paused") is True,
          f"{what}: bookmarking the short document resumed a held read")

    client_before = found["band"]["client_height"]
    grow = max(8, int(stood // 2))

    def resize(height: int) -> None:
        page.set_viewport_size({"width": shape.width, "height": height})
        browser_waits.wait_until(
            page, f"() => window.innerHeight === {height}",
            f"{what}: the window never became {height}px tall")
        harness.settle_reader(page)

    resize(shape.height + grow)
    found = measure(page)
    check(found["band"]["client_height"] > client_before + grow / 2,
          f"{what}: the premise, the scroller went {client_before:.0f}px to "
          f"{found['band']['client_height']:.0f}px tall for a window {grow}px taller")
    check(found["band"]["scroll_top"] < stood - 4 and found["band"]["scroll_top"] > 0,
          f"{what}: the taller window left the reader at "
          f"{found['band']['scroll_top']:.1f} from {stood:.1f}, so the browser "
          f"didn't clamp them by an amount this leg can judge: {brief(found)}")
    check(foot_gap(found) <= 1.5,
          f"{what}: the clamp left {foot_gap(found):.1f}px below the reader, so they "
          "don't stand on the raised maximum the hold compares against")
    check(found["blocks"][0]["top"] > lit_top + 4,
          f"{what}: the premise, the lit paragraph stands at "
          f"{found['blocks'][0]['top']:.1f} from {lit_top:.1f}, so the clamp didn't "
          "move it enough for the return to mean anything")
    check([at for at, one in enumerate(found["blocks"]) if one["lit"]] == [0],
          f"{what}: the clamp took the light off the paragraph being read: {brief(found)}")

    resize(shape.height)
    found = measure(page)
    check(abs(found["blocks"][0]["top"] - lit_top) <= 1.0,
          f"{what}: the window came back and the lit paragraph stands at "
          f"{found['blocks'][0]['top']:.1f}, not its landing's {lit_top:.1f}; the hold "
          f"read the floor's clamp as the reader scrolling away: {brief(found)}")
    check(abs(found["band"]["scroll_top"] - stood) <= 1.5 and foot_gap(found) <= 1.5,
          f"{what}: the return left the reader at {found['band']['scroll_top']:.1f} "
          f"with {foot_gap(found):.1f}px below, not back on the raised maximum {stood:.1f}")
    notes.append(f"between: a document that fits the screen, read standing, held its lit "
                 f"paragraph to {worst:.2f}px a frame on a floor at {stood:.0f}px, and a "
                 f"window {grow}px taller clamped it without breaking the hold, which "
                 f"restored the landing's pixel when the room returned")
    act(page, shape, "#read-aloud-stop")
    harness.wait_stopped(page)
    # Back to the head, where the owner takes the floor away again.
    scroll_to(page, "0")


def list_head_leg(page: Page, shape: Shape, shots: Path | None, notes: list[str]) -> None:
    """A list item near the head, bookmarked and then cleared there.

    Head room goes on the block's parent, so clearing a line before a
    list item at a scroll of nothing stands the room inside the list
    itself, as padding, until the scroll watch reclaims it. Whether
    that gap reads as anything is a looks question rather than a hold
    conflict, and the scenes press mid-document on paragraphs, so this
    leg stands the state and photographs it. The assertions are the
    premises a picture needs — the item kept its pixel, the reader
    stayed at nothing, and the room really is inside the list — not a
    verdict on how it looks.
    """
    what = "ends list head"
    scroll_to(page, "0")
    found = cast(Nested, page.evaluate(NESTED_JS))
    check(len(found["items"]) >= 6 and found["lines"] == 0,
          f"{what}: the premise, the document drew {len(found['items'])} items with "
          f"{found['lines']} lines")
    check(found["items"][0]["top"] >= found["band"]["top"] - 0.5,
          f"{what}: the premise, the first item doesn't start in the band: {found}")
    press(page, shape, "#doc-bookmark", "the bar's bookmark")
    browser_waits.wait_until(
        page,
        """() => {
              const items = [...document.querySelectorAll('#doc-body li')];
              const lines = [...document.querySelectorAll('#doc-body .doc-bookmark-line')];
              return lines.length === 1 && lines[0].nextElementSibling === items[0]
                && lines[0].parentNode === items[0].parentNode;
            }""",
        f"{what}: one line inside the list, before its first item")
    scroll_to(page, "0")
    found = cast(Nested, page.evaluate(NESTED_JS))
    check(found["band"]["scroll_top"] == 0 and found["before_item"] == 0,
          f"{what}: the premise, the reader parked at {found['band']['scroll_top']:.1f} "
          f"with the line before item {found['before_item']}: {found}")
    shot(page, shots, "ends-list-head-bookmarked")
    worst = held_through(
        page, 0,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what), f"{what}, the X taking the line away",
        selector="#doc-body li")
    found = cast(Nested, page.evaluate(NESTED_JS))
    room = cast(float, page.evaluate(
        "() => Number.parseFloat(getComputedStyle(document.querySelector('#doc-body li')"
        ".parentNode).paddingTop)"))
    check(found["band"]["scroll_top"] == 0,
          f"{what}: the reader stands at {found['band']['scroll_top']:.1f} after the "
          "clear, so the hold came from a scroll nobody had room for")
    check(room > 10,
          f"{what}: the list carries {room:.1f}px of head room after the clear, so the "
          "still wouldn't show the gap it's taken for")
    shot(page, shots, "ends-list-head-cleared")
    notes.append(f"ends: a list item at the head kept its pixel to {worst:.2f}px a frame "
                 f"through the clear, with {room:.0f}px of room standing inside the list")
    # Down past that room, where the owner reclaims it unseen.
    scroll_to(page, "600")
    scroll_to(page, "0")



def rooms_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """Two head rooms in a row, on different parents, and where they go.

    One head room stands for the page, and a document is the first
    caller that can ask for it on several parents in turn — the body
    for a paragraph, a list for an item. The second clear therefore
    owes the room it drops as well as its own line, or the item jumps
    by the whole earlier room, which a synced bookmark arriving below
    a held block would do to anybody. The same leg judges the room's
    life after that, since the list-head leg's cleanup only tidied past
    it: scrolling past the room's height isn't scrolling past the
    room, a hidden reader's room doesn't spend the list's scroll, and
    a document opening doesn't inherit its predecessor's gap.
    """
    what = "ends rooms"

    def standing() -> dict[str, float]:
        return cast(dict[str, float], page.evaluate(
            """() => {
              const pad = (node) => node
                ? Number.parseFloat(getComputedStyle(node).paddingTop) : 0;
              return { body: pad(document.getElementById('doc-body')),
                       list: pad(document.querySelector('#doc-body ul')) };
            }"""))

    def line_before_item() -> None:
        browser_waits.wait_until(
            page,
            """() => {
                  const items = [...document.querySelectorAll('#doc-body li')];
                  const lines = [...document.querySelectorAll('#doc-body .doc-bookmark-line')];
                  return lines.length === 1 && lines[0].nextElementSibling === items[0];
                }""",
            f"{what}: one line before the first item")

    scroll_to(page, "0")
    press(page, shape, "#doc-bookmark", "the bar's bookmark")
    wait_line(page, 0, what)
    scroll_to(page, "0")
    held_through(
        page, 0,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what), f"{what}, the body's room arriving")
    body_room = standing()["body"]
    check(body_room > 10,
          f"{what}: the premise, the body carries {body_room:.1f}px of head room, "
          "so there's no earlier room for the next clear to drop")
    # The item takes the line next, through the strip: scrolling it to
    # the head would reclaim the body's room by construction, since
    # that room ends where the opening starts, so a read standing on
    # the item is the local shape of a line arriving under a held block.
    blocks = cast(list[str], page.evaluate(
        "() => [...document.querySelectorAll('#doc-body > p, #doc-body li')]"
        ".map((one) => one.textContent.trim())"))
    check(len(blocks) == 17 and blocks[1].startswith("Rooms item 0"),
          f"{what}: the premise, the document drew {len(blocks)} blocks "
          f"with {blocks[1][:24]!r} second")
    start_held_read(page, shape, blocks, what)
    jump_read(page, shape, blocks, 1)
    check(standing()["body"] > 10,
          f"{what}: the premise, the jump to the item reclaimed the body's room")
    press(page, shape, "#read-bookmark", "the strip's bookmark")
    line_before_item()
    scroll_to(page, "0")
    check(standing()["body"] > 10,
          f"{what}: the premise, the body's room went before the second clear")
    worst = held_through(
        page, 0,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what),
        f"{what}, the X dropping one room for another", selector="#doc-body li")
    rooms = standing()
    held_item = cast(Nested, page.evaluate(NESTED_JS))["items"][0]["top"]
    check(measure(page)["band"]["scroll_top"] == 0 and rooms["body"] <= 0.5,
          f"{what}: the reader or the old room still stands after the clear: {rooms}")
    check(rooms["list"] > body_room + 20,
          f"{what}: the list carries {rooms['list']:.1f}px where the body held "
          f"{body_room:.1f}px, so the new room didn't take the dropped one in")
    act(page, shape, "#read-aloud-stop")
    harness.wait_stopped(page)
    harness.settle_reader(page)
    opening_top = measure(page)["blocks"][0]["top"]
    held_item = cast(Nested, page.evaluate(NESTED_JS))["items"][0]["top"]
    # Past the room's height, with the room itself still on screen.
    early = int(rooms["list"] + 10)
    scroll_to(page, str(early))
    check(abs(standing()["list"] - rooms["list"]) <= 0.5,
          f"{what}: scrolling {early}px reclaimed {rooms['list']:.1f}px of room "
          "that still shows inside the list")
    moved = opening_top - measure(page)["blocks"][0]["top"]
    check(abs(moved - early) <= 1.5,
          f"{what}: the opening moved {moved:.1f}px for a {early}px scroll, "
          "so reclaiming the room jumped what stands above it")
    # Wholly off the top, the room goes and the item rides the scroll alone.
    # The distance comes from the rects: this desk document hasn't 600px of
    # scroll in it, and a clamped write would fail the exactness for the
    # wrong reason.
    scroll_to(page, "0")
    geometry = cast(dict[str, float], page.evaluate(
        """() => {
              const area = document.getElementById('scroll-area');
              const list = document.querySelector('#doc-body ul');
              return { list_top: list.getBoundingClientRect().top,
                       area_top: area.getBoundingClientRect().top,
                       maximum: area.scrollHeight - area.clientHeight };
            }"""))
    held_item = cast(Nested, page.evaluate(NESTED_JS))["items"][0]["top"]
    past = geometry["list_top"] + rooms["list"] - geometry["area_top"]
    distance = int(min(geometry["maximum"] - 20, past + 150))
    check(distance > past + 40,
          f"{what}: the premise, the document's {geometry['maximum']:.0f}px of scroll "
          f"can't take the reader well past a room ending {past:.0f}px down")
    scroll_to(page, str(distance))
    check(standing()["list"] <= 0.5,
          f"{what}: the room still stands after scrolling wholly past it: {standing()}")
    item_top = cast(Nested, page.evaluate(NESTED_JS))["items"][0]["top"]
    check(abs((held_item - item_top) - distance) <= 2,
          f"{what}: the item moved {held_item - item_top:.1f}px for a {distance}px scroll, "
          "so the reclaim didn't give back exactly what the room had moved")
    # A room again, then Back: the list's own scroll isn't the reader's to spend.
    scroll_to(page, "0")
    press(page, shape, "#doc-bookmark", "the bar's bookmark")
    wait_line(page, 0, what)
    scroll_to(page, "0")
    held_through(
        page, 0,
        lambda: press(page, shape, "#doc-body .doc-bookmark-clear", "the line's X"),
        lambda: wait_line(page, None, what), f"{what}, a room to leave behind")
    check(standing()["body"] > 10, f"{what}: no room stands to leave behind: {standing()}")
    # Back refreshes the list behind its stale cards and restores the recorded
    # place when the answer lands, so the leg waits for the redraw it can see
    # before it asserts an absolute scroll of its own.
    page.evaluate(
        """() => {
              window.__roomsListRedrawn = false;
              new MutationObserver(() => { window.__roomsListRedrawn = true; })
                .observe(document.getElementById('documents-list'), { childList: true });
            }""")
    back_to_list(page, shape)
    browser_waits.wait_until(
        page, "() => window.__roomsListRedrawn === true",
        f"{what}: the list refresh behind Back to redraw its cards")
    harness.settle_reader(page)
    found = measure(page)
    check(found["band"]["scroll_height"] - found["band"]["client_height"] > 250,
          f"{what}: the premise, the list barely scrolls, so a hidden room "
          f"spending its place wouldn't show: {found['band']}")
    found = scroll_to(page, "200")
    check(found["band"]["scroll_top"] >= 190,
          f"{what}: the list stands at {found['band']['scroll_top']:.0f} for a 200px "
          "scroll, so the hidden reader's room subtracted itself from it")
    open_document(page, shape, "ends-rooms", "Rooms paragraph 7")
    check(max(standing().values()) <= 0.5,
          f"{what}: the reopened document inherited its predecessor's room: {standing()}")
    notes.append(f"ends: a second clear on a different parent held the item to "
                 f"{worst:.2f}px a frame with {rooms['list']:.0f}px standing in the "
                 f"list, the room stayed while it showed and went unseen, and a "
                 f"hidden room spent neither the list's scroll nor the next open")


def geometry_legs(page: Page, shape: Shape, shots: Path | None, notes: list[str]) -> None:
    """The ends and the nested list, once, in the desk walk's context.

    The module header says why one window is enough. Each document
    is this leg's alone, as the shapes' documents are, since a line
    left in one would honestly be waiting in the next."""
    open_document(page, shape, "ends-short", "Short paragraph 0")
    short_leg(page, shape, notes)
    back_to_list(page, shape)
    open_document(page, shape, "ends-long", ends_paragraph(0)[:32])
    top_leg(page, shape, notes)
    foot_leg(page, shape, notes)
    back_to_list(page, shape)
    open_document(page, shape, "ends-nested", "Nested closing")
    nested_leg(page, shape, notes)
    back_to_list(page, shape)
    open_document(page, shape, "ends-list-head", "List head paragraph 7")
    list_head_leg(page, shape, shots, notes)
    back_to_list(page, shape)
    open_document(page, shape, "between-long", ends_paragraph(0)[:32])
    between_long_leg(page, shape, notes)
    back_to_list(page, shape)
    open_document(page, shape, "between-short", between_short_paragraphs()[0][:32])
    between_short_leg(page, shape, notes)
    back_to_list(page, shape)
    open_document(page, shape, "ends-rooms", "Rooms paragraph 7")
    rooms_leg(page, shape, notes)
    back_to_list(page, shape)


def server_synced(base: str) -> tuple[dict[str, dict[str, object]], dict[str, dict[str, object]]]:
    """The server's `doc-bookmarks` and `doc-states`, from one read,
    so a poll never judges a bookmark against a star from another
    moment. The two keys are the point: a tab from before bookmarks
    rewrites `doc-states` whole on its next star, and a key it never
    heard of is one it can't write."""
    settings = call(base, "GET", "/api/v1/client-settings", READ_TOKEN)
    held: dict[str, dict[str, dict[str, object]]] = {}
    for entry in cast(list[dict[str, object]], settings["settings"]):
        if entry["key"] in ("vibe-talk.voice.doc-bookmarks", "vibe-talk.voice.doc-states") \
                and entry["value"]:
            parsed: object = json.loads(str(entry["value"]))
            if isinstance(parsed, dict):
                held[str(entry["key"])] = {
                    str(key): cast(dict[str, object], value)
                    for key, value in parsed.items() if isinstance(value, dict)}
    return (held.get("vibe-talk.voice.doc-bookmarks", {}),
            held.get("vibe-talk.voice.doc-states", {}))


def bookmark_block(kept: dict[str, object] | None) -> int | None:
    """The block a kept entry names, where the entry is a bare
    `{b, w}` — no wrapper, since the value holds bookmarks alone —
    carrying a fingerprint of the shape `bookmarkWords` writes. The
    words themselves aren't the walk's to recompute; the module tests
    own that hash."""
    if kept is None or set(kept) != {"b", "w"}:
        return None
    block, words = kept.get("b"), kept.get("w")
    if not isinstance(block, int) or isinstance(block, bool) or not isinstance(words, str):
        return None
    return block if len(words) == 16 and all(one in "0123456789abcdef" for one in words) else None


def wait_synced(base: str, wanted: dict[str, int], starred: str,
                what: str) -> tuple[dict[str, dict[str, object]], dict[str, dict[str, object]]]:
    """Poll the server's copy until it carries every bookmark wanted.

    The condition, behind the hang backstop, because the mirror can still
    be in flight on a loaded host — a fresh context opened before it lands
    would converge on nothing and the leg would prove nothing. The star
    is waited for in `doc-states`, where it always lived, and no entry
    there may carry a bookmark: that separation is what a stale tab's
    star can't erase."""
    deadline = time.monotonic() + browser_waits.HANG_BACKSTOP_MS / 1000
    marks: dict[str, dict[str, object]] = {}
    states: dict[str, dict[str, object]] = {}
    while True:
        marks, states = server_synced(base)
        if (all(bookmark_block(marks.get(key)) == block for key, block in wanted.items())
                and states.get(starred, {}).get("s") == 1):
            check(all("k" not in one and "b" not in one for one in states.values()),
                  f"{what}: a bookmark is riding doc-states, where a stale tab's star "
                  f"would erase it: {states}")
            return marks, states
        check(time.monotonic() < deadline,
              f"{what}: the server's doc-bookmarks never carried {wanted} with {starred} "
              f"starred in doc-states: bookmarks {marks}, states {states}")
        time.sleep(0.25)


def wait_local_bookmarks(page: Page, wanted: dict[str, int], what: str) -> None:
    """Wait until this device holds the earlier walks' bookmarks.

    A press before the first settings read lands would push this
    device's empty map over everyone else's, which is a known hazard
    of the sync rather than anything the bookmark did; waiting on the
    kept value itself keeps the survival check after the walk honest
    instead of racy."""
    if not wanted:
        return
    browser_waits.wait_until(
        page,
        f"""() => {{
          try {{
            const held = JSON.parse(localStorage.getItem('vibe-talk.voice.doc-bookmarks') || '{{}}');
            return Object.entries({json.dumps(wanted)})
              .every(([key, block]) => held[key] && held[key].b === block);
          }} catch {{ return false; }}
        }}""",
        f"{what}: the earlier walks' bookmarks to land on this device")


def walk(page: Page, shape: Shape, shots: Path | None, notes: list[str]) -> None:
    """One full walk in one context: no read, the strip, then persistence
    as far as this device can take it. The fresh context is the caller's,
    since the server has to hold the state before it opens."""
    label = shape.label
    blocks = paragraphs(label, PARAGRAPHS)
    check(page.evaluate(
        f"() => matchMedia('(prefers-color-scheme: {shape.scheme})').matches") is True,
        f"{label}: the premise, this context isn't in the {shape.scheme} scheme")
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    check_list_has_no_bookmark(page, label)

    open_document(page, shape, shape.main, paragraphs(label, PARAGRAPHS)[0][:32])
    no_read_leg(page, shape, label, shots, notes)
    strip_leg(page, shape, label, blocks, shots, notes)

    # The star beside the bookmark: the two sync in keys of their own
    # now, so neither write may take the other away with it.
    act(page, shape, "#doc-star")
    browser_waits.wait_until(
        page,
        "() => document.getElementById('doc-star')?.getAttribute('aria-pressed') === 'true'",
        f"{label}: the header star to take")
    check([one["before"] for one in measure(page)["lines"]] == [LIT_HELD],
          f"{label}: starring the document took its bookmark away")

    # Close and reopen on this device, then a reload. The scrubber walk's
    # reload lands in the list, and that pattern is borrowed whole.
    back_to_list(page, shape)
    check_list_has_no_bookmark(page, label)
    open_document(page, shape, shape.main, blocks[0][:32])
    wait_line(page, LIT_HELD, f"{label} reopened")
    check(page.locator("#doc-star").get_attribute("aria-pressed") == "true",
          f"{label}: reopening lost the star")
    page.reload(wait_until="load")
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    open_document(page, shape, shape.main, blocks[0][:32])
    wait_line(page, LIT_HELD, f"{label} after a reload")
    browser_waits.wait_until(
        page,
        "() => document.getElementById('doc-star')?.getAttribute('aria-pressed') === 'true'",
        f"{label}: the star to survive a reload")
    notes.append(f"{label}: line and star survived close, reopen and reload")

    # Per document: a second document has no line, and lining it leaves
    # the first one's place for the fresh context to find.
    back_to_list(page, shape)
    other_label = f"{label}other"
    open_document(page, shape, shape.other, paragraph(other_label, 0)[:32])
    found = measure(page)
    check(not found["lines"] and not found["controls"]["doc-bookmark"]["bookmarked"],
          f"{label}: a document never bookmarked carries a line: {brief(found)}")
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    harness.settle_reader(page)
    found = measure(page)
    check(starts_on_screen(found)[:1] == [0],
          f"{label}: the premise, the second document's starts are {starts_on_screen(found)}")
    press(page, shape, "#doc-bookmark", "the bar's bookmark")
    wait_line(page, 0, f"{label} second document")

    back_to_list(page, shape)
    open_document(page, shape, shape.huge, f"Huge {label} closing")
    huge_leg(page, shape, label, notes)
    back_to_list(page, shape)


def fresh_leg(page: Page, shape: Shape, notes: list[str]) -> None:
    """A device with empty storage: its line can only be the server's.

    Convergence is waited for on the drawn line itself, since the synced
    value can land before or after the document it names."""
    label = shape.label
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    open_document(page, shape, shape.main, paragraphs(label, PARAGRAPHS)[0][:32])
    wait_line(page, LIT_HELD, f"{label} fresh context")
    browser_waits.wait_until(
        page,
        "() => document.getElementById('doc-star')?.getAttribute('aria-pressed') === 'true'",
        f"{label}: the star to converge on a fresh device")
    check(measure(page)["controls"]["doc-bookmark"]["bookmarked"],
          f"{label}: the fresh device's icon doesn't say bookmarked")
    notes.append(f"{label}: a fresh context converged on paragraph {LIT_HELD}, star and all")


def narrow_leg(page: Page, shape: Shape, shots: Path | None, notes: list[str]) -> None:
    """900x800 with a read standing, where the desk corner is tightest.

    900px is the floor of the 900-1199px regime, and the Reader box
    centres at its own width in the band the bar leaves it — a band
    ending at the bookmark's own right edge, since the bookmark took
    the one slot that arithmetic never reserved against the box. A
    read standing is the wide case: Stop joins the box and Read
    becomes Pause. The leg measures the box either side of the read
    starting, so a read that didn't widen it can't pass for the tight
    case, and then the icon has to stand clear of the box, beside the
    hamburger and hittable."""
    label = shape.label
    blocks = paragraphs(label, PARAGRAPHS)
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    check_list_has_no_bookmark(page, label)
    open_document(page, shape, shape.main, blocks[0][:32])
    no_read_leg(page, shape, label, shots, notes, removal=False)
    found = measure(page)
    resting = found["controls"]["control-pane"]["box"]
    check(resting is not None and found["controls"]["read-aloud-stop"]["box"] is None,
          f"{label}: the premise, the resting Reader box or Stop isn't as expected: {brief(found)}")
    assert resting is not None
    # The strip leg's voice setup, in this fresh context: wait for the
    # shipped default to land before flipping to the device voice,
    # where nothing ends a block by itself (`#1549`).
    browser_waits.wait_until(
        page,
        """() => { const toggle = document.getElementById('audio-source');
                    return !!toggle && !toggle.hidden
                      && toggle.getAttribute('aria-checked') === 'true'; }""",
        f"{label}: the server voice to be the picked source")
    set_voice(page, shape.touch, "device")
    scroll_to(page, "0")
    act(page, shape, "#read-aloud")
    harness.wait_count(page, f"1 of {PARAGRAPHS}")
    harness.wait_lit(page, blocks[0])
    browser_waits.wait_until(
        page,
        "() => !document.getElementById('read-aloud-stop').hidden"
        " && readAloudOwner().nowPlaying && readAloudOwner().nowPlaying.paused === false",
        f"{label}: Stop to stand in the Reader box while the read plays")
    harness.settle_reader(page)
    found = measure(page)
    check_bar_icon(found, shape, f"{label} narrow desk playing")
    pane = found["controls"]["control-pane"]
    stop = found["controls"]["read-aloud-stop"]
    icon = found["controls"]["doc-bookmark"]["box"]
    check(pane["box"] is not None and stop["box"] is not None and icon is not None,
          f"{label}: the Reader box, Stop or the bookmark has no box: {pane} {stop} {icon}")
    assert pane["box"] is not None and stop["box"] is not None and icon is not None
    check(pane["box"]["left"] - 1 <= stop["box"]["left"]
          and stop["box"]["right"] <= pane["box"]["right"] + 1,
          f"{label}: Stop {stop['box']} isn't inside the Reader box {pane['box']}")
    check(pane["box"]["width"] > resting["width"] + 10,
          f"{label}: the premise, the Reader box is {pane['box']['width']:.0f}px playing "
          f"against {resting['width']:.0f}px at rest, so Stop didn't widen it")
    check(pane["box"]["right"] <= icon["left"] + 1,
          f"{label}: the Reader box {pane['box']} runs over the bookmark {icon} "
          "with Stop shown at 900px")
    notes.append(f"{label}: at 900x800 with a read playing the Reader box grew from "
                 f"{resting['width']:.0f}px to {pane['box']['width']:.0f}px for Stop, "
                 f"and the icon stands {icon['left'] - pane['box']['right']:.0f}px clear "
                 "of it, beside the hamburger")
    shot(page, shots, f"{label}-playing")


SHAPES = (
    Shape("phone", 412, 915, True, "dark", "phone-main", "phone-huge", "phone-other"),
    Shape("desk", 1280, 800, False, "light", "desk-main", "desk-huge", "desk-other"),
)
NARROW = Shape("narrow", 900, 800, False, "light", "narrow-main", "narrow-main", "narrow-main")


def fresh_page(browser: Browser, base: str, shape: Shape) -> tuple[BrowserContext, Page]:
    ctx = browser.new_context(
        viewport={"width": shape.width, "height": shape.height},
        has_touch=shape.touch, is_mobile=shape.touch, color_scheme=shape.scheme)
    browser_waits.hot_host_timeouts(ctx)
    page = ctx.new_page()
    browser_waits.hot_host_timeouts(page)
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    page.add_init_script(harness.DEVICE_VOICE)
    page.add_init_script(harness.MEDIA_PROBE)
    page.goto(base + "/?v=docs", wait_until="load")
    page.wait_for_selector("#documents-list .doc-card", timeout=browser_waits.HANG_BACKSTOP_MS)
    return ctx, page


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--screenshots", type=Path, default=None,
                        help="also write one PNG a state under this directory")
    args = parser.parse_args()
    shots: Path | None = args.screenshots
    if shots is not None:
        shots.mkdir(parents=True, exist_ok=True)
    port = free_port()
    base = f"http://127.0.0.1:{port}"
    sidecar = ThreadingHTTPServer(("127.0.0.1", 0), harness.SidecarHandler)
    threading.Thread(target=sidecar.serve_forever, daemon=True).start()
    sidecar_base = f"http://127.0.0.1:{sidecar.server_address[1]}"
    with tempfile.TemporaryDirectory(prefix="documents-bookmark-check-") as tmp:
        work = Path(tmp)
        for shape in SHAPES:
            (work / shape.main).write_text("\n\n".join(paragraphs(shape.label, PARAGRAPHS)) + "\n")
            (work / shape.huge).write_text(huge_document(shape.label))
            (work / shape.other).write_text(
                "\n\n".join(paragraphs(f"{shape.label}other", 6)) + "\n")
        (work / NARROW.main).write_text("\n\n".join(paragraphs(NARROW.label, PARAGRAPHS)) + "\n")
        (work / "ends-short").write_text(short_document())
        (work / "ends-long").write_text("\n\n".join(ends_paragraphs()) + "\n")
        (work / "ends-nested").write_text(nested_document())
        (work / "ends-list-head").write_text(list_head_document())
        (work / "ends-rooms").write_text(rooms_document())
        # The ends words again, in a document of this leg's alone: the
        # foot leg left its line in ends-long, and the device voice
        # caches nothing for a second document to trip over.
        (work / "between-long").write_text("\n\n".join(ends_paragraphs()) + "\n")
        (work / "between-short").write_text("\n\n".join(between_short_paragraphs()) + "\n")
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "documents-bookmark-check-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{CHANNEL}"\nlabel = "lead team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            '[documents]\n'
            'paste_url_prefixes = ["https://paste.example/"]\n'
            'paste_command = ["/bin/cat", "--", "{}"]\n'
            '[read_aloud]\nbackend = "local"\n'
            f'[local_tts]\nendpoint = "{sidecar_base}"\nvoice = "check-voice"\n'
        )
        server_log = work / "server.log"
        server = subprocess.Popen(
            [str(ROOT / "target/release/vibe-talk"), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=server_log.open("wb"), stderr=subprocess.STDOUT)
        try:
            browser_waits.wait_for_server(
                server, lambda: call(base, "GET", "/healthz", READ_TOKEN), server_log)
            names = [name for shape in SHAPES for name in (shape.main, shape.huge, shape.other)]
            names += [NARROW.main, "ends-short", "ends-long", "ends-nested", "ends-list-head",
                      "between-long", "between-short", "ends-rooms"]
            call(base, "POST", f"/api/v1/channels/{CHANNEL}/reply", WRITE_TOKEN,
                 {"text": "Docs: " + " and ".join(f"https://paste.example/{name}" for name in names)})
            docs: list[dict[str, object]] = []

            def registered() -> bool:
                nonlocal docs
                call(base, "GET", f"/api/v1/channels/{CHANNEL}/page?limit=20&render=html", WRITE_TOKEN)
                answer = call(base, "GET", "/api/v1/documents?limit=20", READ_TOKEN)
                docs = cast(list[dict[str, object]], answer["documents"])
                return len(docs) == len(names)

            browser_waits.wait_for_fixture(
                server, server_log, registered, f"the fold to register {len(names)} document(s)",
                detail=lambda: docs)
            keys = {str(one["file_name"]): str(one["key"]) for one in docs}
            check(set(keys) == set(names), f"the fold registered {sorted(keys)}, not {sorted(names)}")
            notes: list[str] = []
            synced_wanted: dict[str, int] = {}
            with sync_playwright() as pw:
                browser = pw.chromium.launch(args=CHROMIUM_AUDIO_ARGS)
                for shape in SHAPES:
                    # The walks share one server, so the previous walk's
                    # voice choice would otherwise be picked here (`#1549`).
                    harness.forget_synced_source(base)
                    ctx, page = fresh_page(browser, base, shape)
                    wait_local_bookmarks(page, synced_wanted, shape.label)
                    walk(page, shape, shots, notes)
                    if shape.label == "desk":
                        # Once, for the reason the header gives: the clamp
                        # is about scroll length, not width.
                        geometry_legs(page, shape, shots, notes)
                    # The server has to hold it before this device goes
                    # away: the fresh context below converges from there.
                    # Earlier walks stay in the wanted set, so the desk's
                    # stars and presses can't clobber the phone's lines
                    # and still pass.
                    synced_wanted.update(
                        {keys[shape.main]: LIT_HELD, keys[shape.other]: 0, keys[shape.huge]: 1})
                    _marks, states = wait_synced(
                        base, synced_wanted, keys[shape.main], shape.label)
                    check(states[keys[shape.main]].get("h") is None,
                          f"{shape.label}: the main document gained a hide nobody asked for: {states}")
                    notes.append(f"{shape.label}: doc-bookmarks on the server carries "
                                 f"{LIT_HELD}/0/1 as bare entries, the star in doc-states")
                    ctx.close()
                    ctx, page = fresh_page(browser, base, shape)
                    fresh_leg(page, shape, notes)
                    ctx.close()
                harness.forget_synced_source(base)
                ctx, page = fresh_page(browser, base, NARROW)
                narrow_leg(page, NARROW, shots, notes)
                ctx.close()
                browser.close()
            for note in notes:
                print(f"  {note}")
            print("documents bookmark browser check: the first start on screen past a straddler, "
                  "a covering chunk, the lit chunk playing and held in Auto's slot, the blue "
                  "line and its X holding every frame's pixel in a short document, at the top "
                  "and parked at the foot, the deepest of nested items, a list item cleared "
                  "at the head, the between case where a line below the light moves onto it "
                  "and the hold stands through a reflow, a floor's clamp and a real wheel, "
                  "and the synced bookmark "
                  "on a fresh device, at 412x915 touch dark, 1280x800 light and 900x800 playing")
            return 0
        finally:
            server.terminate()
            server.wait(timeout=10)
            sidecar.shutdown()


if __name__ == "__main__":
    sys.exit(main())
