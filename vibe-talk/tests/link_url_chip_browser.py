#!/usr/bin/env python3
"""Walk the Links menu's checkboxes in real Chromium, at a 393x852 phone and a 1280x800 desk.

The filename keeps `#620 link-url-chip`'s name (its DAG entry points here); the chip itself is
gone. Links now keeps the WHOLE messages that hold a hyperlink and pops a menu under its button:
"URLs only", and under it the dependent "Include link text". Only URLs only narrows the rows to
their raw addresses and stands the kind chips; its query reads the addresses alone, or the
addresses and display names with link text included -- never the words round them. The fake-DOM
suite pins the rules; this lays them out for real.

It serves the checked-out page and the small fake API of tests/bookmark_browser.py from one loopback
origin, over a channel of twenty messages, six with a link: three READMEs as the server labels them
by their folders, one source file, and two documents on another host -- one displayed as "the
primer", a name in no address, one with an address longer than a phone is wide. At each size:

  Links -> the six messages whole, the menu under the button, URLs only unchecked, Include link
  text disabled, no chips, nothing drawn through the opaque menu scrolled over a seam -> an outside
  press puts the menu away with Links still on, Links brings it back, Escape puts it away, Links
  brings it back -> URLs only: raw addresses wrapped inside the list, the six kinds standing ->
  reloaded: whole messages again, the checkbox not kept -> URLs only again, "primer" typed finds
  nothing, Include link text finds its one link as name and address, a body-only word still finds
  nothing, "deep" finds the nested address -> both boxes unchecked: that message whole again.
  No horizontal overflow and no page error at any step.

Pass --web-root DIR to run it against another copy of the page, and --screenshots DIR to keep a PNG of
each stage. VIBE_TALK_TEST_PORT picks the loopback port (default: any free one).
"""

from __future__ import annotations

import os
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, TypedDict

import search_dates_browser as week
from bookmark_browser import AGENT, CHANNEL, TOKEN, FakeApi, Json, check, handler_for, message
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserContext, Page, Playwright

# (label, width, height, touch): the phone the issue names; a phone over 400px wide, where the author
# filter stands on the bar's line and the list no longer starts below a control hung under it, which is
# where the owner saw the list through the row; and a desk.
SIZES = (("phone", 393, 852, True), ("phone-412", 412, 915, True), ("desk", 1280, 800, False))

REPO = "https://github.com/example/widgets"
LONG = ("https://docs.example.com/handbook/operations/release-engineering/runbooks/2026/"
        "canary-promotion-and-rollback-procedure.html")
# (address, the label the server draws it with, the words around it) for the six messages with a
# link; every other message has none. The file labels are src/link_labels.rs's; "the primer"
# is a display name in no address and no message's words, for Include link text.
LINKS: tuple[tuple[str, str, str], ...] = (
    (f"{REPO}/blob/main/vibe-talk/README.md", "vibe-talk/README.md", "The page's notes are in"),
    (f"{REPO}/blob/main/README.md", "widgets/README.md", "Start from"),
    (f"{REPO}/blob/main/tools/deep/nested/README.md", "nested/README.md", "The nested tool says how, in"),
    (f"{REPO}/blob/main/src/render.rs#L10", "widgets:render.rs#L10", "The renderer starts at"),
    ("https://docs.example.com/guide", "the primer", "Background:"),
    (LONG, "the canary runbook", "Before promoting, read"),
)
# Where each linked message stands among the twenty: the rest are plain words between them, so the
# Links view leaves a counted line in every gap.
LINKED_AT = (3, 6, 9, 12, 15, 18)


def anchor(href: str, label: str) -> str:
    """A link as the server writes one: its label, its address in the title."""
    return (f'<a href="{href}" title="{href}" target="_blank" rel="noopener noreferrer nofollow">'
            f"{label}</a>")


class LinkApi(FakeApi):
    """The fake API of tests/bookmark_browser.py over the twenty messages above."""

    def __post_init__(self) -> None:
        links = iter(LINKS)
        for index in range(20):
            if index in LINKED_AT:
                href, label, words = next(links)
                row = message(index, f"{words} {href}", AGENT)
                row["content_html"] = f"<p>{words} {anchor(href, label)}</p>\n"
            else:
                row = message(index, f"Status line {index}: the shard is still warming.", AGENT)
            self.messages.append(row)


def serve(api: FakeApi, web_root: Path) -> tuple[ThreadingHTTPServer, threading.Thread, str]:
    port = int(os.environ.get("VIBE_TALK_TEST_PORT", "0"))
    server = ThreadingHTTPServer(("127.0.0.1", port), handler_for(api, web_root))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, thread, f"http://127.0.0.1:{server.server_port}/"


class Box(TypedDict):
    """An element's box on the screen, in CSS px."""

    top: float
    bottom: float
    left: float
    right: float
    height: float


class ShownLink(TypedDict):
    """One link the Links view shows, as `STATE_JS` reads it."""

    text: str
    href: str
    box: Box | None
    row: Box | None
    lines: int
    split: list[str]
    scrollWidth: int  # noqa: N815 - the DOM's name
    clientWidth: int  # noqa: N815 - the DOM's name
    raw: bool


class Choice(TypedDict):
    """One menu checkbox and its label."""

    checked: bool
    disabled: bool
    box: Box | None
    label: Box | None
    words: str


class Chip(TypedDict):
    """One kind chip, drawn or not."""

    id: str
    text: str
    pressed: str | None
    struck: bool
    box: Box | None


class WholeRow(TypedDict):
    """One drawn message row and the hyperlinks in its body."""

    text: str
    linksView: bool  # noqa: N815 - the probe's name
    body: bool
    hrefs: list[str]


class LinksState(TypedDict):
    """What `STATE_JS` answers."""

    hidden: bool
    row: Box | None
    buttons: list[Chip]
    links: list[ShownLink]
    bodies: list[WholeRow]
    bar: Box | None
    button: Box | None
    pressed: str | None
    expanded: str | None
    urls: Choice
    include: Choice
    chipsHidden: bool  # noqa: N815 - the probe's name
    rawGone: bool  # noqa: N815 - the probe's name
    background: str
    overflow: float


# The menu, its checkboxes and chips, the whole rows, and every raw link shown.
STATE_JS = """() => {
  const box = (node) => {
    if (!node || !node.getClientRects().length) return null;
    const r = node.getBoundingClientRect();
    return {top: r.top, bottom: r.bottom, left: r.left, right: r.right, height: r.height};
  };
  const row = document.getElementById('link-kinds');
  const buttons = [...row.querySelectorAll('#link-kind-chips button')].map((b) => ({
    id: b.id, text: b.firstChild ? b.firstChild.textContent : '', pressed: b.getAttribute('aria-pressed'),
    struck: getComputedStyle(b).textDecorationLine.includes('line-through'), box: box(b)}));
  const choice = (id) => { const n = document.getElementById(id);
    return {checked: n.checked, disabled: n.disabled, box: box(n), label: box(n.closest('label')),
            words: n.closest('label').textContent.trim()}; };
  const bodies = [...document.querySelectorAll('#discord-log > li[data-id]:not(.search-hidden)')]
    .filter((li) => li.getClientRects().length)
    .map((li) => ({text: li.textContent, linksView: li.hasAttribute('data-links-view'),
      body: Boolean(li.querySelector(':scope > .body')?.getClientRects().length),
      hrefs: [...li.querySelectorAll(':scope > .body a')].map((a) => a.getAttribute('href'))}));
  const links = [...document.querySelectorAll('#discord-log > li:not(.search-hidden) .row-link')]
    .filter((a) => a.getClientRects().length)
    .map((a) => {
      const lines = new Set([...a.getClientRects()].map((r) => Math.round(r.top))).size;
      const range = document.createRange();
      range.selectNodeContents(a);
      const textLines = new Set([...range.getClientRects()].map((r) => Math.round(r.top))).size;
      // Each place the text goes onto a new line inside one of its parts, rather than between the parts
      // the page offers breaks between (after a slash and the like) or after a hyphen, as the part and
      // the character before the break.
      const split = [];
      for (const node of [...a.childNodes].filter((one) => one.nodeType === 3)) {
        let top = null;
        for (let i = 0; i < node.data.length; i += 1) {
          const one = document.createRange();
          one.setStart(node, i);
          one.setEnd(node, i + 1);
          const rect = one.getClientRects()[0];
          if (!rect) continue;
          if (top !== null && Math.round(rect.top) > top && node.data[i - 1] !== '-') split.push(`${node.data} at ${i}`);
          top = Math.round(rect.top);
        }
      }
      return {text: a.textContent, href: a.getAttribute('href'), box: box(a), row: box(a.closest('li')), lines: textLines, split,
              scrollWidth: a.scrollWidth, clientWidth: a.clientWidth, raw: a.parentNode.hasAttribute('data-raw')};
    });
  const linksButton = document.getElementById('links-filter');
  return {
    hidden: row.hidden, row: box(row), buttons, links, bodies,
    bar: box(document.getElementById('search-float')), button: box(linksButton),
    pressed: linksButton.getAttribute('aria-pressed'), expanded: linksButton.getAttribute('aria-expanded'),
    urls: choice('links-urls-only'), include: choice('links-include-text'),
    chipsHidden: document.getElementById('link-kind-chips').hidden,
    rawGone: document.getElementById('link-raw') === null,
    background: getComputedStyle(row).backgroundColor,
    overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
  };
}"""

# The menu is a popover over the list, so what matters scrolled under it is that it is opaque and
# takes the press itself: no row showing through it, no tap passing to one it covers.
UNDER_ROW_JS = """() => {
  const row = document.getElementById('link-kinds');
  const r = row.getBoundingClientRect();
  const hit = document.elementFromPoint((r.left + r.right) / 2, (r.top + r.bottom) / 2);
  return {scrolled: document.getElementById('scroll-area').scrollTop,
          background: getComputedStyle(row).backgroundColor,
          hitInside: Boolean(hit && row.contains(hit))};
}"""

# Scroll the list so that the first shown unmatched line stands under the menu.
SCROLL_GAP_UNDER_ROW_JS = """() => {
  const area = document.getElementById('scroll-area');
  const row = document.getElementById('link-kinds').getBoundingClientRect();
  const seam = [...document.querySelectorAll('#discord-log > li')]
    .find((li) => li.getClientRects().length && /unmatched/.test(li.textContent) && li.getBoundingClientRect().top > row.bottom);
  if (!seam) return null;
  const s = seam.getBoundingClientRect();
  area.scrollTop += (s.top + s.height / 2) - (row.top + row.height / 2);
  const now = seam.getBoundingClientRect();
  return {seam: {top: now.top, bottom: now.bottom}, row: {top: row.top, bottom: row.bottom}, text: seam.textContent.trim()};
}"""


def settled(page: Page) -> None:
    """Two frames and nothing more (`#1118 browser-fixed-frame-settle`): a paint frame after an
    `until` has pinned the state, before link geometry, or to land a scroll. Never the only
    wait before reading what a press draws: `until` that first."""
    page.evaluate("() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")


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


def shot(page: Page, shots: Path | None, name: str) -> None:
    if shots is not None:
        page.screenshot(path=str(shots / f"{name}.png"))


def open_links(page: Page, label: str, touch: bool) -> None:
    page.wait_for_selector("#search-toggle", state="visible", timeout=10_000)
    if page.evaluate("() => document.getElementById('discord-log').getClientRects().length === 0"):
        browser_waits.cycle_view(page)
    until(page, "() => document.querySelectorAll('#discord-log > li[data-id]').length === 20",
          f"{label}: the channel did not open with its twenty messages")
    settled(page)
    if page.evaluate("() => document.getElementById('search-toggle').getAttribute('aria-pressed') !== 'true'"):
        press(page, "#search-toggle", touch)
    page.wait_for_selector("#links-filter", state="visible", timeout=10_000)
    # Off, a press turns Links on and opens the menu; on with it put away, the same press reopens it.
    if page.evaluate("() => document.getElementById('link-kinds').hidden"):
        press(page, "#links-filter", touch)
    until(page, "() => !document.getElementById('link-kinds').hidden "
                "&& document.getElementById('links-filter').getAttribute('aria-pressed') === 'true' "
                "&& [...document.querySelectorAll('#discord-log > li[data-id]:not(.search-hidden)')]"
                ".filter((li) => li.getClientRects().length).length === 6",
          f"{label}: Links came on without its menu and the six linked messages")
    settled(page)


def whole_messages(state: LinksState, label: str, stage: str, want: tuple[tuple[str, str, str], ...] = LINKS) -> None:
    """The wanted messages whole -- body up, words and display name in it, no raw link list."""
    check(not state["links"], f"{label} {stage}: a raw link list stands in a whole message's place")
    check(len(state["bodies"]) == len(want),
          f"{label} {stage}: {len(state['bodies'])} rows stand, not {len(want)}")
    for href, name, words in want:
        row = next((b for b in state["bodies"] if href in b["hrefs"]), None)
        check(row is not None and row["body"] and not row["linksView"]
              and words in row["text"] and name in row["text"],
              f"{label} {stage}: {href} does not stand whole with its words: {row}")
    check(state["overflow"] <= 0, f"{label} {stage}: the page is {state['overflow']}px wider than the window")


def links_written(state: LinksState, label: str, stage: str) -> None:
    """Every raw link shown is written as its whole address, and fits the list."""
    want = {href for href, _name, _words in LINKS}
    shown = state["links"]
    check(len(shown) > 0, f"{label} {stage}: no link is shown")
    for link in shown:
        check(link["href"] in want, f"{label} {stage}: a link to an address the channel never held: {link}")
        check(link["text"] == link["href"],
              f"{label} {stage}: {link['href']} is written {link['text']!r}, not as its address")
        check(link["raw"], f"{label} {stage}: the list carries no data-raw under URLs only")
        box, row = link["box"], link["row"]
        if box is not None and row is not None:
            check(box["left"] >= row["left"] - 1 and box["right"] <= row["right"] + 1,
                  f"{label} {stage}: {link['href']} runs out of its row: {box} vs {row}")
        check(link["scrollWidth"] <= link["clientWidth"] + 1,
              f"{label} {stage}: {link['href']} is cut off rather than wrapped")
        check(not link["split"], f"{label} {stage}: {link['href']} breaks inside {link['split']}")
    check(state["overflow"] <= 0, f"{label} {stage}: the page is {state['overflow']}px wider than the window")


def menu_sane(state: LinksState, label: str, width: int, stage: str) -> None:
    """The menu under the bar, spanning Links' middle, whole inside the screen."""
    row, bar, button = state["row"], state["bar"], state["button"]
    check(row is not None and bar is not None and button is not None, f"{label} {stage}: no menu boxes")
    if row is None or bar is None or button is None:
        return
    mid = (button["left"] + button["right"]) / 2
    check(row["top"] >= bar["bottom"] - 1 and row["left"] <= mid <= row["right"]
          and row["left"] >= 0 and row["right"] <= width,
          f"{label} {stage}: the menu is not under Links inside the screen: {row} vs {button} / {bar}")


def shown_links_js(count: int) -> str:
    return ("() => [...document.querySelectorAll('#discord-log > li:not(.search-hidden) .row-link')]"
            f".filter((a) => a.getClientRects().length).length === {count}")


def walk(page: Page, label: str, touch: bool, shots: Path | None, width: int) -> str:
    browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page))
    open_links(page, label, touch)

    state = page.evaluate(STATE_JS)
    check(state["rawGone"] and state["pressed"] == "true" and state["expanded"] == "true",
          f"{label}: Links is not on and expanded with the old URL chip gone: {state['pressed']}/{state['expanded']}")
    check(state["urls"]["words"] == "URLs only" and not state["urls"]["checked"]
          and not state["urls"]["disabled"], f"{label}: URLs only is not standing unchecked: {state['urls']}")
    check(state["include"]["words"] == "Include link text" and not state["include"]["checked"]
          and state["include"]["disabled"], f"{label}: Include link text is not the disabled child: {state['include']}")
    urls_label, child_label = state["urls"]["label"], state["include"]["label"]
    check(urls_label is not None and child_label is not None
          and child_label["top"] >= urls_label["bottom"] - 1
          and child_label["left"] > urls_label["left"],
          f"{label}: the child does not stand indented under URLs only")
    check(state["chipsHidden"] and all(b["box"] is None for b in state["buttons"]),
          f"{label}: kind chips stand before URLs only")
    menu_sane(state, label, width, "whole")
    whole_messages(state, label, "whole")
    shot(page, shots, f"{label}-links-menu-whole")

    # A popover over the list: scrolled over a seam it is opaque and takes the press itself.
    placed = page.evaluate(SCROLL_GAP_UNDER_ROW_JS)
    settled(page)
    check(placed is not None, f"{label}: no unmatched line to scroll under the menu")
    under = page.evaluate(UNDER_ROW_JS)
    check(under["scrolled"] > 0 and under["hitInside"]
          and under["background"] not in ("transparent", "rgba(0, 0, 0, 0)"),
          f"{label}: rows show or tap through the menu: {under}")
    page.evaluate("() => { document.getElementById('scroll-area').scrollTop = 0; }")
    settled(page)

    # Outside pointerdown puts the menu away, Links stays on; Links on-and-closed reopens it
    # rather than turning the filter off. Escape from inside does the same, focus on Links.
    press(page, "#search-field", touch)
    until(page, "() => document.getElementById('link-kinds').hidden "
                "&& document.getElementById('links-filter').getAttribute('aria-pressed') === 'true' "
                "&& document.getElementById('links-filter').getAttribute('aria-expanded') === 'false'",
          f"{label}: an outside press did not put only the menu away")
    press(page, "#links-filter", touch)
    until(page, "() => !document.getElementById('link-kinds').hidden "
                "&& document.getElementById('links-filter').getAttribute('aria-pressed') === 'true'",
          f"{label}: Links on with the menu closed did not reopen it")
    page.focus("#links-urls-only")
    page.keyboard.press("Escape")
    until(page, "() => document.getElementById('link-kinds').hidden "
                "&& document.getElementById('links-filter').getAttribute('aria-pressed') === 'true' "
                "&& document.activeElement === document.getElementById('links-filter')",
          f"{label}: Escape did not put the menu away onto Links")
    press(page, "#links-filter", touch)
    until(page, "() => !document.getElementById('link-kinds').hidden",
          f"{label}: the menu did not come back after Escape")

    press(page, "#links-urls-only", touch)
    until(page, "() => document.getElementById('links-urls-only').checked "
                "&& !document.getElementById('links-include-text').disabled "
                "&& !document.getElementById('link-kind-chips').hidden",
          f"{label}: URLs only did not enable its child and stand the chips")
    until(page, "() => { const ls = [...document.querySelectorAll('#discord-log > li:not(.search-hidden) .row-link')]"
                ".filter((a) => a.getClientRects().length); "
                "return ls.length === 6 && ls.every((a) => a.textContent === a.getAttribute('href')); }",
          f"{label}: URLs only did not write every link as its address")
    state = page.evaluate(STATE_JS)
    check([b["text"] for b in state["buttons"]] == ["PRs", "Commits", "Actions", "Issues", "Files", "Other"]
          and all(b["pressed"] == "true" and not b["struck"] for b in state["buttons"]),
          f"{label}: the six kinds are not standing on: {state['buttons']}")
    menu_sane(state, label, width, "urls only")
    links_written(state, label, "addresses")
    longest = next((link for link in state["links"] if link["href"] == LONG), None)
    check(longest is not None and (not touch or longest["lines"] > 1),
          f"{label}: the long address is not wrapped onto more lines on the phone: {longest}")
    shot(page, shots, f"{label}-links-menu-urls-only")

    # The checkbox is this search's, not the device's: a reload starts whole again.
    page.reload(wait_until="load")
    open_links(page, label, touch)
    state = page.evaluate(STATE_JS)
    check(not state["urls"]["checked"] and state["include"]["disabled"] and state["chipsHidden"],
          f"{label}: URLs only outlasted a reload")
    whole_messages(state, label, "after the reload")

    # Query words under URLs only read addresses alone: "primer" is only a display name.
    press(page, "#links-urls-only", touch)
    until(page, shown_links_js(6), f"{label}: URLs only again did not list the six addresses")
    page.fill("#search-field", "primer")
    until(page, shown_links_js(0), f"{label}: a display-name word matched under URLs only alone")
    press(page, "#links-include-text", touch)
    until(page, shown_links_js(1), f"{label}: Include link text did not find the primer")
    state = page.evaluate(STATE_JS)
    check(state["include"]["checked"]
          and [link["text"] for link in state["links"]] == [f"the primer \u2014 {LINKS[4][0]}"],
          f"{label}: link text included shows {[link['text'] for link in state['links']]}")
    shot(page, shots, f"{label}-links-menu-include-text")
    # ...and never the words round the link, even with its text included.
    page.fill("#search-field", "Background")
    until(page, shown_links_js(0), f"{label}: a body-only word matched under URLs only")
    page.fill("#search-field", "deep")
    until(page, shown_links_js(1), f"{label}: 'deep' did not leave the one address holding it")
    state = page.evaluate(STATE_JS)
    check([link["text"] for link in state["links"]] == [f"{LINKS[2][1]} \u2014 {LINKS[2][0]}"],
          f"{label}: the searched address shows {[link['text'] for link in state['links']]}")

    press(page, "#links-include-text", touch)
    press(page, "#links-urls-only", touch)
    until(page, "() => !document.getElementById('links-urls-only').checked "
                "&& document.getElementById('links-include-text').disabled "
                "&& !document.querySelector('#discord-log .row-link')",
          f"{label}: unchecking URLs only did not bring the whole message back")
    state = page.evaluate(STATE_JS)
    whole_messages(state, label, "whole again", (LINKS[2],))
    return f"{len(LINKS)} whole messages, menu put away and back, raw and link-text search"


def launch(playwright: Playwright, browser: str | None, profile: str, width: int, height: int,
           touch: bool) -> BrowserContext:
    if touch:
        _bw_ctx = playwright.chromium.launch_persistent_context(
            profile, headless=True, executable_path=browser, timezone_id=week.ZONE,
            viewport={"width": width, "height": height}, color_scheme="dark",
            device_scale_factor=2.625, is_mobile=True, has_touch=True,
        )
        browser_waits.hot_host_timeouts(_bw_ctx)
        return _bw_ctx
    _bw_ctx = playwright.chromium.launch_persistent_context(
        profile, headless=True, executable_path=browser, timezone_id=week.ZONE,
        viewport={"width": width, "height": height}, color_scheme="dark",
    )
    browser_waits.hot_host_timeouts(_bw_ctx)
    return _bw_ctx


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
    with sync_playwright() as playwright:
        for label, width, height, touch in SIZES:
            api = LinkApi()
            server, thread, url = serve(api, web_root)
            try:
                with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-links-menu-") as profile:
                    context = launch(playwright, args.browser_executable, profile, width, height, touch)
                    page = context.pages[0]
                    errors: list[str] = []
                    page.on("pageerror", lambda error: errors.append(str(error)))
                    page.goto(url, wait_until="load")
                    note = walk(page, label, touch, args.screenshots, width)
                    check(not errors, f"{label}: the page threw: {errors}")
                    version = context.browser.version if context.browser else "Chromium"
                    context.close()
                    report.append(f"{version} {label} {width}x{height}: {note}")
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
