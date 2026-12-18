#!/usr/bin/env python3
"""The Threads view's chips, Ctrl/Cmd+S there, the owner's centred main rows, and Back and Forward, in real
Chromium at 1280x800 and 393x852.

The owner, 2026-10-22, of the Threads view (Cmd+3) after `#419 threads-view-main-messages`:

* `#421 chip-states`: "The Main messages toggle ... doesn't change its visual style when it is toggled on
  off", and the chips are renamed Main channel and Unpack msgs. One rule presses every toggle chip.
* `#422 composer-key-stay`: "when I press Cmd-S even if I have Main messages view on, it jumps to a
  DIFFERENT view". The chord never changes the view when the view has a box.
* `#424 threads-main-own-center`: the owner's main-channel rows among the cards looked like the previous
  thread's follow-ups; they are centred, at their width.
* `#426 threads-sort-toggle`: "order by thread creation vs latest update", a chip saying the order.
* `#430 threads-main-own-sent`: "I still don't see the message that I just sent to the main channel":
  under Hide read the Threads view's main rows left the owner's own message out.
* `#432 read-mode-unify`: one read mode for every view, the cards included, key h saying it; Fold read
  (was Collapse read) folds runs of read threads behind the one fold line ("… N folded messages …", `#2691`).
* `#440 thread-card-pack-toggle`: each thread packed and unpacked from its card; an up triangle
  packing a thread in place. `#2691 vibe-talk-thread-list-pack-unpack-last-k`: Unpack one toggle
  (Packed/Unpacked) with an All | Last K scope, a card press unpacking at the last K, its
  "N unread" standing every unread open.
* `#423 back-key-consistency`: "if I press Cmd-[ on the thread list view it jumps back to the Main view but
  it does NOT have kind of navigation (or back?) effect on other views". Ctrl/Cmd+[ and ] walk back and
  forward through the places visited, in every view.

The fake-DOM suite (tests/js/voice_page.test.mjs) pins the rules; this measures them as drawn and pressed.
It serves the checked-out page and the fake API of tests/two_column_browser.py (24 messages, three
threads), two of Main's messages (220 and 223) the owner's, from one loopback origin. At each size: sign in
(All), the Threads view from the picker ->

1. the three chips at rest look alike, each pressed looks like the others pressed and unlike at rest
   (border, background and words, as computed), and each says its state in aria-pressed; named Pack all
   (Unpack's first state, #440), Main channel and Latest update (Main and Latest on a phone);
2. Main channel on -> Cmd+S from a card: the focus in the box at the foot of the cards, the Threads view
   kept; Reply on a main-channel message, Cmd+S: the reply's box, still the Threads view; Main channel off
   -> Cmd+S goes back to the view the list was chosen from (negative control);
3. Main channel and Unpack msgs on -> 220 (the owner's) centred in the cards' column within 2px, as wide as
   in All, its left edge clearly apart from the previous thread's last unpacked row's (12px at
   least: `#501 thread-bridge-gutter` took the unpacked rows to the slim phone gutter, so the
   step between the two edges is that inset now, not the full gutter it measured when it was
   16px; centred, in its own colour and bridgeless, it is still no follow-up); 203 (the agent's)
   with the margins it has in All; 220 in All on the owner's side as before (negative controls);
4. Back and Forward: Ctrl+1 (Main), Ctrl+2 (All), Ctrl+3 (Threads), on a desk Ctrl+4 (two columns), a
   thread opened from the list, Settings -> Cmd+[ walks back through each in turn to where it started,
   Cmd+] forward again to the last, where it says so and stays; the bare ] is not Forward (the page
   tests cover Back at the start, Esc as a step back and a page opened on the thread list);
5. the order chip: the cards by latest update (replica, canary, runner), the chip saying so; d -> by
   creation (runner, replica, canary), the chip "Thread created" ("Created" on a phone) and pressed, the
   highlighted card still on screen; a reload keeps it; a press goes back; the chips beside the glass;
6. Hide read, Main channel on: a message sent from the box at the foot is among the main rows at once;
7. the replica and canary threads read on the server, reloaded: in All, h -> the button says Fold read, the
   status line says so, and run lines are drawn; the Threads view -> "… 2 folded messages …" over their two
   cards, the runner's card (unread, newest) drawn; a tap on the line opens it; h -> Hide read: the two read
   cards gone, the runner's left; h -> Show read: all three;
8. Packed: no rows, no scope controls, every edge its own colour; Unpacked (All): every thread
   open; Last 3: the runner's older replies behind one fold line (5 folded, 3 unread), its newest
   three open, the replica whole, no card moved; the triangle on the replica's first unpacked row
   (aria-label Pack thread): no disc behind it, larger than the triangle the disc held, a hit
   target of 32px at least, in the replica's own colour as its edge and bridge are (`#450
   pack-triangle-hue`); pressed, the replica packed, its card within a pixel of where it was; a
   click on the replica's card goes whole, last K, collapsed; the runner's "N unread" press folds
   only its read replies.

No page error and no sideways scroll at any step. Pass --screenshots DIR to keep a PNG of each state;
--web-root DIR to run against another copy of the page (an older one fails it at the chips).
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING

import offline_cache_browser as fixture
from inline_reply_browser import ReplyColumnsApi, sign_in
from offline_cache_browser import OWNER_ID, SPEAKERS, Json, check, handler_for
from two_column_browser import CANARY, REPLICA, RUNNER, Desk
import page_sources
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import BrowserType, Page

SIZES = (("desk", 1280, 800, False), ("phone", 393, 852, True))

CHIPS = ("side-unpack", "side-main", "side-order")

# Main's messages the owner wrote: 220 between the canary thread's last move (218) and the runner's (221).
OWN_MAIN = ("220", "223")

# A chip's look and state, as computed.
CHIP_JS = """(id) => {
    const n = document.getElementById(id); const s = getComputedStyle(n);
    const r = n.getBoundingClientRect();
    return {pressed: n.getAttribute('aria-pressed'), text: n.innerText.trim(), drawn: n.getClientRects().length > 0,
            look: [s.borderTopColor, s.backgroundColor, s.color].join(' | '), left: r.left, right: r.right};
}"""

# Where the focus is, and the view.
STATE_JS = """() => ({focus: document.activeElement ? document.activeElement.id : null,
    layout: document.getElementById('screen-main').getAttribute('data-columns'),
    view: document.getElementById('thread-select').value,
    screen: document.getElementById('frame-body').getAttribute('data-screen'),
    overflow: document.documentElement.scrollWidth - window.innerWidth})"""

# Row `id` in list `list`, and the column it stands in, as drawn; with the last unpacked row before it.
ROW_JS = """([list, id]) => {
    const host = document.getElementById(list);
    const rows = [...host.children];
    const at = rows.findIndex((li) => li.getAttribute('data-id') === id);
    if (at < 0) return null;
    const row = rows[at]; const r = row.getBoundingClientRect(); const s = getComputedStyle(row);
    const h = host.getBoundingClientRect(); const hs = getComputedStyle(host);
    const left = h.left + parseFloat(hs.paddingLeft) + parseFloat(hs.borderLeftWidth);
    const right = h.right - parseFloat(hs.paddingRight) - parseFloat(hs.borderRightWidth);
    const prior = rows.slice(0, at).reverse().find((li) => li.hasAttribute('data-unpack-thread') && li.getClientRects().length > 0);
    const p = prior ? prior.getBoundingClientRect() : null;
    return {left: r.left, right: r.right, width: r.width, who: row.getAttribute('data-who'),
            main: row.hasAttribute('data-main-row'), marginLeft: s.marginLeft, marginRight: s.marginRight,
            column: {left, right}, prior: p ? {id: prior.getAttribute('data-id'), left: p.left,
            thread: prior.getAttribute('data-unpack-thread')} : null};
}"""


class PolishApi(ReplyColumnsApi):
    """`ReplyColumnsApi`, with two of Main's messages the owner's."""

    def __init__(self) -> None:
        super().__init__()
        for index, row in enumerate(self.messages):
            if str(row.get("id")) in OWN_MAIN:
                self.messages[index] = {**row, **SPEAKERS["me"]}

    def client_config(self, scope: str) -> Json:
        return {**super().client_config(scope), "owner_author_id": OWNER_ID}


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--browser-executable", default=os.environ.get("VIBE_TALK_CHROMIUM"),
                        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)")
    parser.add_argument("--web-root", type=Path, default=fixture.WEB_ROOT,
                        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})")
    parser.add_argument("--screenshots", type=Path, help="directory to write one PNG per state into (default: none)")
    parser.add_argument("--port", type=int, default=0,
                        help="loopback port for the fake server (default: 0, any free port)")
    parser.add_argument("--only", choices=("chips", "compose", "center", "back", "order", "sent", "readmode", "pack"), action="append",
                        help="run only these parts of the walk, repeatable (default: all of them)")
    parser.add_argument("--size", choices=[size[0] for size in SIZES], action="append",
                        help="walk only at these sizes, repeatable: desk is 1280x800, phone 393x852 (default: both)")
    return parser.parse_args()


def cycle_read_mode(page: Page) -> None:
    """`#1355 phone-bar-discuss-slot`: Show/Fold read in the hamburger menu."""
    if page.locator("#action-menu").is_hidden():
        page.click("#action-menu-open")
    page.click("#todo-filter")
    page.keyboard.press("Escape")


def main() -> int:
    args = arguments()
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
        for label, width, height, touch in SIZES:
            if args.size and label not in args.size:
                continue
            report.append(walk(playwright.chromium, args, label, width, height, touch))
    for line in report:
        print(line)
    return 0


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int, touch: bool) -> str:
    api = PolishApi()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), handler_for(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-threads-polish-") as profile:
            context = chromium.launch_persistent_context(
                profile, headless=True, executable_path=args.browser_executable,
                viewport={"width": width, "height": height}, color_scheme="dark", has_touch=touch, is_mobile=touch)
            browser_waits.hot_host_timeouts(context)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            desk = Desk(page, args.screenshots, f"threads-polish-{label}", width, height)
            page.goto(f"http://127.0.0.1:{server.server_port}/", wait_until="load")
            sign_in(desk)
            parts = args.only or ["chips", "compose", "center", "back", "order", "sent", "readmode", "pack"]
            if "chips" in parts:
                chips_walk(desk, touch)
            if "compose" in parts:
                compose_walk(desk)
            if "center" in parts:
                center_walk(desk)
            if "back" in parts:
                back_walk(desk)
            if "order" in parts:
                order_walk(desk, touch)
            if "sent" in parts:
                sent_walk(desk)
            # Last: it marks two threads read on the server, which every later step would see.
            if "readmode" in parts or "pack" in parts:
                read_mode_walk(desk, api)
            # After it, with the replica and canary threads read and the runner's not.
            if "pack" in parts:
                pack_walk(desk)
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height}: " + "; ".join(desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


def state(desk: Desk) -> dict[str, object]:
    found = desk.page.evaluate(STATE_JS)
    assert isinstance(found, dict)
    desk.check(float(found["overflow"]) <= 0, f"the page scrolls sideways: {found}")
    return found


def to_threads(desk: Desk) -> None:
    """The Threads view from the picker, its three cards drawn."""
    desk.page.select_option("#thread-select", "threads")
    desk.wait_for("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list'"
                  " && document.querySelectorAll('#side-cards > li[data-card]').length === 3",
                  "the view picker did not show the thread list")
    desk.settled()


def set_chip(desk: Desk, chip: str, on: bool) -> None:
    """Press `chip` until it is on or off."""
    page = desk.page
    for _ in range(3):
        if (page.get_attribute(f"#{chip}", "aria-pressed") == "true") == on:
            break
        page.click(f"#{chip}")
        desk.settled()
    desk.wait_for(f"() => document.getElementById('{chip}').getAttribute('aria-pressed') === '{'true' if on else 'false'}'",
                  f"#{chip} did not turn {'on' if on else 'off'}")
    desk.settled()


def chip(desk: Desk, name: str) -> dict[str, object]:
    found = desk.page.evaluate(CHIP_JS, name)
    assert isinstance(found, dict)
    return found


def chips_walk(desk: Desk, touch: bool) -> None:
    to_threads(desk)
    for name in CHIPS:
        set_chip(desk, name, False)
    rest = {name: chip(desk, name) for name in CHIPS}
    for name, found in rest.items():
        desk.check(found["drawn"] is True and found["pressed"] == "false", f"#{name} is not offered at rest: {found}")
    looks = {str(found["look"]) for found in rest.values()}
    desk.check(len(looks) == 1, f"the chips at rest do not look alike: {rest}")
    names = {name: str(found["text"]) for name, found in rest.items()}
    desk.check(names == ({"side-unpack": "Pack all", "side-main": "Main", "side-order": "Latest"} if touch else
                         {"side-unpack": "Pack all", "side-main": "Main channel", "side-order": "Latest update"}),
               f"the chips' names: {names}")
    pressed: dict[str, dict[str, object]] = {}
    for name in CHIPS:
        set_chip(desk, name, True)
        pressed[name] = chip(desk, name)
        desk.check(pressed[name]["look"] != rest[name]["look"], f"#{name} pressed looks as it does at rest: {pressed[name]['look']}")
        desk.shot(f"1-{name}-pressed")
        set_chip(desk, name, False)
        desk.check(chip(desk, name)["look"] == rest[name]["look"], f"#{name} let go does not look as it did at rest")
    looks = {str(found["look"]) for found in pressed.values()}
    desk.check(len(looks) == 1, f"the chips pressed do not look alike: {pressed}")
    for name in CHIPS:
        set_chip(desk, name, True)
    desk.shot("1-all-pressed")
    for name in CHIPS:
        set_chip(desk, name, False)
    state(desk)
    desk.notes.append(f"chips at rest [{rest['side-main']['look']}], pressed [{pressed['side-main']['look']}], all three alike each way")


def chord(desk: Desk, key: str) -> None:
    """Ctrl/Cmd+`key` as a Mac reader presses it: Cmd."""
    desk.page.keyboard.press(f"Meta+{key}")
    desk.settled()


def compose_walk(desk: Desk) -> None:
    page = desk.page
    to_threads(desk)
    set_chip(desk, "side-main", True)
    desk.wait_for("() => document.getElementById('channel-composer').parentNode.id === 'side-list'",
                  "Main channel did not put the main channel's box at the foot of the cards")
    page.focus("#side-cards > li[data-card] .side-card")
    chord(desk, "s")
    desk.wait_for("() => document.activeElement && document.activeElement.id === 'channel-compose-text' "
                  "&& document.getElementById('screen-main').getAttribute('data-columns') === 'list' "
                  "&& document.getElementById('thread-select').value === 'threads'",
                  "Cmd+S did not focus the box at the foot")
    found = state(desk)
    desk.check(found["layout"] == "list" and found["view"] == "threads", f"Cmd+S left the Threads view: {found}")
    desk.check(found["focus"] == "channel-compose-text", f"Cmd+S did not focus the box at the foot: {found}")
    desk.shot("2-cmd-s-foot-box")
    # A reply open under a main-channel message is the box.
    page.evaluate("() => document.querySelector(\"#side-cards > li[data-main-row][data-id='203']\").scrollIntoView({block: 'center'})")
    page.evaluate("() => document.querySelector(\"#side-cards > li[data-id='203'] .reply-button\").click()")
    desk.wait_for("() => !document.getElementById('side-reply').hidden", "Reply on a main-channel message did not open the reply")
    page.focus("#side-scroll")
    chord(desk, "s")
    desk.wait_for("() => document.activeElement && document.activeElement.id === 'reply-text' "
                  "&& document.getElementById('screen-main').getAttribute('data-columns') === 'list'",
                  "Cmd+S with a reply open did not focus the reply")
    found = state(desk)
    desk.check(found["layout"] == "list" and found["focus"] == "reply-text", f"Cmd+S with a reply open: {found}")
    desk.shot("2-cmd-s-reply")
    page.click("#reply-cancel")
    # `#846 draft-chip-honest`: Cancel on words asks first; Esc on the question puts the reply down, words kept.
    if page.is_visible("#reply-discard"):
        page.keyboard.press("Escape")
    desk.wait_for("() => document.getElementById('side-reply').hidden", "Cancel did not put the reply away")
    # Negative control: Main channel off, no box in the Threads view: back to the view it was chosen from (All).
    set_chip(desk, "side-main", False)
    page.focus("#side-scroll")
    chord(desk, "s")
    desk.wait_for("() => document.activeElement && document.activeElement.id === 'channel-compose-text' "
                  "&& document.getElementById('screen-main').getAttribute('data-columns') !== 'list' "
                  "&& document.getElementById('thread-select').value === 'flat'",
                  "Cmd+S with Main channel off did not go back to All and its box")
    found = state(desk)
    desk.check(found["layout"] != "list" and found["view"] == "flat" and found["focus"] == "channel-compose-text",
               f"Cmd+S with Main channel off did not go back to All and its box: {found}")
    desk.notes.append("Cmd+S in the Threads view with Main channel on: the box at the foot, then the open reply, the view kept; "
                      "off, back to All")


def number(value: object) -> float:
    """A measurement the page answered, as a number."""
    return float(str(value))


def row(desk: Desk, list_id: str, message: str) -> dict[str, object]:
    found = desk.page.evaluate(ROW_JS, [list_id, message])
    desk.check(isinstance(found, dict), f"{message} is not in #{list_id}")
    assert isinstance(found, dict)
    return found


def center_walk(desk: Desk) -> None:
    page = desk.page
    page.select_option("#thread-select", "flat")
    desk.wait_for("() => document.getElementById('thread-select').value === 'flat'", "the picker did not show All")
    desk.wait_for("() => ['220', '203'].every((id) => [...document.getElementById('discord-log').children]"
                  ".some((li) => li.getAttribute('data-id') === id && li.getClientRects().length > 0))",
                  "All did not draw 220 and 203")
    own_all, agent_all = row(desk, "discord-log", "220"), row(desk, "discord-log", "203")
    desk.check(own_all["who"] == "me" and agent_all["who"] == "coder", f"the premise: 220 the owner's, 203 the agent's: {own_all} {agent_all}")
    to_threads(desk)
    set_chip(desk, "side-main", True)
    set_chip(desk, "side-unpack", True)
    desk.wait_for(f"() => document.querySelectorAll(\"#side-cards > li[data-unpack-thread='{CANARY}']\").length >= 2",
                  "Unpack msgs did not unpack the canary thread")
    page.evaluate("() => document.querySelector(\"#side-cards > li[data-id='220']\").scrollIntoView({block: 'center'})")
    desk.settled()
    desk.shot("3-own-main-centred")
    own, agent = row(desk, "side-cards", "220"), row(desk, "side-cards", "203")
    desk.check(own["main"] is True and own["who"] == "me", f"the premise is 220 the owner's main row among the cards: {own}")
    column = own["column"]
    assert isinstance(column, dict)
    middle = (number(column["left"]) + number(column["right"])) / 2
    centre = (number(own["left"]) + number(own["right"])) / 2
    desk.check(abs(centre - middle) <= 2, f"220 is not centred: its centre {centre:.1f}px, the column's {middle:.1f}px")
    desk.check(abs(number(own["width"]) - number(own_all["width"])) <= 1.5,
               f"220 is not as wide as in All: {own['width']} against {own_all['width']}")
    prior = own["prior"]
    desk.check(isinstance(prior, dict) and prior["thread"] == CANARY, f"the premise: the canary thread's rows before 220: {prior}")
    assert isinstance(prior, dict)
    apart = abs(number(own["left"]) - number(prior["left"]))
    # `#501 thread-bridge-gutter`: on a phone the unpacked rows stand on the slim bridge gutter,
    # so the step from their left edge to the centred row's is that inset (0.85rem at the default
    # root size in the cards, more at a desk), where it was a whole gutter when 16px was named.
    # What `#424` asks is that the two edges are not lined up; 12px keeps that honest.
    desk.check(apart >= 12, f"220's left edge is {apart:.1f}px from {prior['id']}'s, the canary thread's last unpacked row")
    # Negative controls: the agent's main row has the margins it has in All, and the owner's row in All is on his side.
    desk.check((agent["marginLeft"], agent["marginRight"]) == (agent_all["marginLeft"], agent_all["marginRight"]),
               f"203, the agent's, moved: {agent['marginLeft']}/{agent['marginRight']} against {agent_all['marginLeft']}/{agent_all['marginRight']} in All")
    desk.check(float(str(own_all["marginRight"]).removesuffix("px")) == 0 and float(str(own_all["marginLeft"]).removesuffix("px")) > 0,
               f"220 in All is not on the owner's side: {own_all['marginLeft']}/{own_all['marginRight']}")
    state(desk)
    set_chip(desk, "side-unpack", False)
    set_chip(desk, "side-main", False)
    desk.notes.append(f"220 centred ({centre:.1f}px against {middle:.1f}px), {number(own['width']):.0f}px wide ({number(own_all['width']):.0f}px "
                      f"in All), {apart:.0f}px left of {prior['id']}; 203 as in All")


def where(desk: Desk) -> str:
    """Where the reader is, as the walk names places: a screen, or the view on the channel."""
    found = state(desk)
    if found["screen"] != "main":
        return str(found["screen"])
    if found["layout"] == "two":
        return "two+thread" if desk.page.evaluate("() => !document.getElementById('side-pane').hidden") else "two"
    return "threads" if found["layout"] == "list" else str(found["view"])


def wait_where(desk: Desk, want: str) -> None:
    """Wait until `where` would name `want`, by the same fields it reads (`#1118`)."""
    desk.wait_for("() => { const screen = document.getElementById('frame-body').getAttribute('data-screen'); "
                  "const layout = document.getElementById('screen-main').getAttribute('data-columns'); "
                  "const place = screen !== 'main' ? screen : layout === 'two' "
                  "? (document.getElementById('side-pane').hidden ? 'two' : 'two+thread') "
                  ": layout === 'list' ? 'threads' : document.getElementById('thread-select').value; "
                  f"return place === '{want}'; }}", f"the walk did not reach {want}")


def back_walk(desk: Desk) -> None:
    page = desk.page
    to_threads(desk)
    page.keyboard.press("Control+1")
    desk.wait_for("() => document.getElementById('thread-select').value === 'main'", "Ctrl+1 did not show Main")
    visits = ["main"]
    page.keyboard.press("Control+2")
    desk.wait_for("() => document.getElementById('thread-select').value === 'flat'", "Ctrl+2 did not show All")
    visits.append("flat")
    if desk.width >= 1000:
        page.keyboard.press("Control+4")
        desk.wait_for("() => document.getElementById('screen-main').getAttribute('data-columns') === 'two'", "Ctrl+4 did not show two columns")
        visits.append("two")
    page.keyboard.press("Control+3")
    desk.wait_for("() => document.getElementById('screen-main').getAttribute('data-columns') === 'list'", "Ctrl+3 did not show the thread list")
    visits.append("threads")
    desk.settled()
    page.click(f"#side-cards > li[data-id='{CANARY}'] :is(button.side-card-open, .side-card-open-count)")
    desk.wait_for("() => document.getElementById('thread-select').value.startsWith('thread:')", "the card did not open its thread")
    visits.append(str(page.evaluate("() => document.getElementById('thread-select').value")))
    desk.settled()
    page.keyboard.press(",")
    desk.wait_for("() => document.getElementById('frame-body').getAttribute('data-screen') === 'settings'", ", did not open Settings")
    visits.append("settings")
    desk.settled()
    desk.check(where(desk) == visits[-1], f"the premise is {visits[-1]}: {where(desk)}")
    walked = [where(desk)]
    for at in range(len(visits) - 2, -1, -1):
        chord(desk, "BracketLeft")
        wait_where(desk, visits[at])
        now = where(desk)
        walked.append(now)
        desk.check(now == visits[at], f"Cmd+[ from {visits[at + 1]} went to {now}, not {visits[at]}")
        if at == len(visits) - 3:
            desk.shot("4-back-to-thread-list")
    # The bare ] is not Forward (it is the columns' key).
    page.keyboard.press("]")
    desk.settled()
    desk.check(where(desk) == "main", f"the bare ] moved: {where(desk)}")
    for at in range(1, len(visits)):
        chord(desk, "BracketRight")
        wait_where(desk, visits[at])
        now = where(desk)
        desk.check(now == visits[at], f"Cmd+] from {visits[at - 1]} went to {now}, not {visits[at]}")
    chord(desk, "BracketRight")
    desk.wait_for("() => document.getElementById('status').textContent === 'Nothing to go forward to.'",
                  "Forward at the end did not say so")
    desk.check(where(desk) == "settings", "Forward past the last place moved")
    status = str(page.evaluate("() => document.getElementById('status').textContent"))
    desk.check(status == "Nothing to go forward to.", f"Forward at the end said {status!r}")
    desk.shot("4-forward-at-end")
    page.keyboard.press("Escape")
    desk.settled()
    desk.notes.append("Cmd+[ back through " + " <- ".join(reversed(walked)) + ", Cmd+] forward again; at the end it says so")



CARD_ORDER_JS = "() => [...document.querySelectorAll('#side-cards > li[data-card]')].map((li) => li.getAttribute('data-id'))"

# The order chip, the glass and the heading's other chips, as drawn.
ORDER_CHIP_JS = """() => {
    const box = (id) => { const n = document.getElementById(id); const r = n.getBoundingClientRect();
        return {left: r.left, right: r.right, drawn: n.getClientRects().length > 0}; };
    const chip = document.getElementById('side-order');
    return {text: chip.innerText.trim(), label: chip.getAttribute('aria-label'), pressed: chip.getAttribute('aria-pressed'),
            glass: box('search-toggle'), chips: ['side-unpack', 'side-main', 'side-order'].map(box)};
}"""


def order_walk(desk: Desk, touch: bool) -> None:
    page = desk.page
    to_threads(desk)
    updated, created = [REPLICA, CANARY, RUNNER], [RUNNER, REPLICA, CANARY]

    def chip_state() -> dict[str, object]:
        found = page.evaluate(ORDER_CHIP_JS)
        assert isinstance(found, dict)
        glass = found["glass"]
        assert isinstance(glass, dict)
        for one in found["chips"]:
            assert isinstance(one, dict)
            desk.check(one["drawn"] is True and float(one["right"]) <= float(glass["left"]) - 2 and float(one["left"]) >= 0,
                       f"a chip of the heading runs into the glass or off the window: {found['chips']} beside {glass}")
        return found

    found = chip_state()
    desk.check(page.evaluate(CARD_ORDER_JS) == updated, f"the cards are not by latest update: {page.evaluate(CARD_ORDER_JS)}")
    desk.check(found["text"] == ("Latest" if touch else "Latest update") and found["label"] == "Order: Latest update"
               and found["pressed"] == "false", f"the order chip at the default: {found}")
    # The canary card highlighted, then d: by creation, the card still on screen.
    page.click(f"#side-cards > li[data-id='{CANARY}'] .side-card")
    desk.settled()
    page.focus("#side-scroll")
    page.keyboard.press("d")
    desk.wait_for("() => document.getElementById('side-order').getAttribute('aria-pressed') === 'true'", "d did not change the order")
    desk.wait_for(f"() => [...document.querySelectorAll('#side-cards > li[data-card]')].map((li) => li.getAttribute('data-id')).join(',') === '{','.join(created)}' "
                  "&& document.getElementById('side-order').getAttribute('aria-label') === 'Order: Thread created'",
                  "the cards are not by creation")
    desk.settled()
    found = chip_state()
    desk.check(page.evaluate(CARD_ORDER_JS) == created, f"the cards are not by creation: {page.evaluate(CARD_ORDER_JS)}")
    desk.check(found["text"] == ("Created" if touch else "Thread created") and found["label"] == "Order: Thread created",
               f"the order chip by creation: {found}")
    seen = page.evaluate(f"""() => {{ const a = document.getElementById('side-scroll').getBoundingClientRect();
        const r = document.querySelector("#side-cards > li[data-id='{CANARY}']").getBoundingClientRect();
        return r.bottom > a.top && r.top < a.bottom; }}""")
    desk.check(seen is True, "the highlighted card went off screen when the order changed")
    desk.shot("5-order-created")
    page.reload(wait_until="load")
    desk.wait_for("() => document.querySelectorAll('#side-cards > li[data-card]').length === 3", "the reload did not show the cards")
    desk.wait_for(f"() => [...document.querySelectorAll('#side-cards > li[data-card]')].map((li) => li.getAttribute('data-id')).join(',') === '{','.join(created)}'",
                  "a reload forgot the order")
    desk.check(page.evaluate(CARD_ORDER_JS) == created, "a reload forgot the order")
    page.click("#side-order")
    desk.wait_for("() => document.getElementById('side-order').getAttribute('aria-pressed') === 'false'", "a press did not go back to latest update")
    desk.wait_for(f"() => [...document.querySelectorAll('#side-cards > li[data-card]')].map((li) => li.getAttribute('data-id')).join(',') === '{','.join(updated)}'",
                  "a press did not put the cards back by latest update")
    desk.check(page.evaluate(CARD_ORDER_JS) == updated, "a press did not put the cards back by latest update")
    desk.notes.append(f"cards by latest update {updated}, d by creation {created} with the highlighted card on screen, kept "
                      f"across a reload; the chips before the glass")



def sent_walk(desk: Desk) -> None:
    page = desk.page
    to_threads(desk)
    for _ in range(3):
        if page.get_attribute("#todo-filter", "data-read-mode") == "fold":
            break
        cycle_read_mode(page)
        desk.settled()
    desk.check(page.get_attribute("#todo-filter", "data-read-mode") == "fold", "the read mode button never reached Fold read")
    set_chip(desk, "side-main", True)
    words = f"sent from the foot at {desk.width}px"
    page.fill("#channel-compose-text", words)
    page.click("#channel-send")
    desk.wait_for(f"() => [...document.querySelectorAll('#side-cards > li[data-main-row]')].some((li) => li.innerText.includes({words!r}))",
                  "under Fold read the message just sent is not among the main rows")
    found = state(desk)
    desk.check(found["layout"] == "list", f"sending left the Threads view: {found}")
    desk.shot("6-own-sent-hide-read")
    set_chip(desk, "side-main", False)
    desk.notes.append("under Fold read the message sent from the foot box among the main rows at once")



# The replica's and the canary's messages, root and replies: their two threads read whole.
READ_THREADS = ("209", "210", "212", "214", "215", "216", "218")

READ_MODE_JS = """() => ({label: document.getElementById('todo-filter-label').innerText.replace(/\\s+/g, ' ').trim(),
    mode: document.getElementById('todo-filter').getAttribute('data-read-mode'),
    status: document.getElementById('status').textContent,
    lines: [...document.querySelectorAll('#discord-log > li[data-read-run=head], #side-cards > li[data-read-run=head]')]
        .filter((li) => li.getClientRects().length > 0).map((li) => li.querySelector('.read-run').innerText.replace(/\\s+/g, ' ').trim()).filter(Boolean),
    cards: [...document.querySelectorAll('#side-cards > li[data-card]')].filter((li) => li.getClientRects().length > 0
        && !li.hasAttribute('data-read-run')).map((li) => li.getAttribute('data-id'))})"""

# The cards and run lines `READ_MODE_JS` reports, as expressions a wait can hold the page to (`#1118`).
READ_CARDS_JOIN_JS = ("[...document.querySelectorAll('#side-cards > li[data-card]')]"
                      ".filter((li) => li.getClientRects().length > 0 && !li.hasAttribute('data-read-run'))"
                      ".map((li) => li.getAttribute('data-id')).join(',')")
READ_LINES_JS = ("[...document.querySelectorAll('#discord-log > li[data-read-run=head], #side-cards > li[data-read-run=head]')]"
                 ".filter((li) => li.getClientRects().length > 0)"
                 ".map((li) => (li.querySelector('.read-run')?.innerText || '').replace(/\\s+/g, ' ').trim()).filter(Boolean)")


def read_mode(desk: Desk) -> dict[str, object]:
    found = desk.page.evaluate(READ_MODE_JS)
    assert isinstance(found, dict)
    return found


def read_mode_walk(desk: Desk, api: PolishApi) -> None:
    page = desk.page
    with api.lock:
        api.dismissed.update(READ_THREADS)
    # Reloaded in All, so All is read afresh and knows its replies are Done; reopened on the thread list it
    # would be drawn from the rows held, the replies' Done arriving with All's own read later.
    page.select_option("#thread-select", "flat")
    desk.wait_for("() => document.getElementById('thread-select').value === 'flat'", "the picker did not show All")
    # The address names All before the reload stands on it (`#462 webapp-deep-links`): reloaded on the
    # thread list's address instead, the page would rightly reopen there, and All's own read — the one
    # carrying the replies' Done — would still be coming when `h` is pressed below.
    desk.wait_for("() => location.search.includes('v=all')", "the address did not name All")
    page.reload(wait_until="load")
    desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id], #side-cards > li[data-card]').length > 0",
                  "the reload drew no list")
    page.select_option("#thread-select", "flat")
    desk.wait_for("() => document.getElementById('thread-select').value === 'flat'", "the picker did not show All")
    # An unread reply (213) drawn as its own row says All's read landed: Main never draws it, and
    # the read replies themselves may still be hidden by the read mode the walk left on.
    desk.wait_for("() => [...document.querySelectorAll('#discord-log > li')].some((li) => "
                  "((li.getAttribute('data-ids') || '') + ' ' + (li.getAttribute('data-id') || '')).includes('213'))",
                  "All's own read, with its replies in it, did not land", seconds=30)
    desk.settled()
    while page.get_attribute("#todo-filter", "data-read-mode") != "show":
        cycle_read_mode(page)
        desk.settled()
    page.focus("#scroll-area")
    page.keyboard.press("h")
    # `#1118 browser-fixed-frame-settle`: two frames could pass before the fold's render drew the run
    # lines, so wait on the lines themselves (the same expression `read_mode` reads), not on frames.
    desk.wait_for(f"() => {{ const lines = {READ_LINES_JS}; "
                  "return document.getElementById('todo-filter').getAttribute('data-read-mode') === 'fold' "
                  "&& document.getElementById('todo-filter-label').innerText.replace(/\\s+/g, ' ').trim() === 'Fold read' "
                  "&& document.getElementById('status').textContent.startsWith('Fold read:') "
                  "&& lines.length > 0 && lines.every((line) => line.includes('folded message')); }",
                  "Fold read by h drew no run line in All", seconds=30)
    found = read_mode(desk)
    desk.check(found["mode"] == "fold" and found["label"] == "Fold read", f"h did not move the button to Fold read: {found}")
    desk.check(str(found["status"]).startswith("Fold read:"), f"h did not say Fold read: {found['status']!r}")
    lines = found["lines"]
    assert isinstance(lines, list)
    desk.check(len(lines) > 0 and all("folded message" in str(line) for line in lines), f"Fold read by h drew no run line in All: {lines}")
    desk.shot("7-fold-read-all")
    to_threads(desk)
    found = read_mode(desk)
    desk.check(found["lines"] == ["… 2 folded messages …"], f"the two read threads are not one line: {found}")
    desk.check(found["cards"] == [RUNNER], f"the unread runner's card is not the one card drawn whole: {found}")
    desk.shot("7-fold-read-threads")
    page.click(f"#side-cards > li[data-id='{REPLICA}'] .read-run")
    desk.wait_for(f"() => {READ_LINES_JS}.length === 0 && {READ_CARDS_JOIN_JS} === '{REPLICA},{CANARY},{RUNNER}'",
                  "a tap on the line did not open it")
    found = read_mode(desk)
    desk.check(found["lines"] == [] and found["cards"] == [REPLICA, CANARY, RUNNER], f"a tap on the line did not open it: {found}")
    page.focus("#side-scroll")
    # `#3326`: the opened run is mixed, so h folds fully before it shows.
    page.keyboard.press("h")
    page.keyboard.press("h")
    desk.wait_for(f"() => document.getElementById('todo-filter').getAttribute('data-read-mode') === 'show' "
                  f"&& {READ_CARDS_JOIN_JS} === '{REPLICA},{CANARY},{RUNNER}'", "Show read did not bring every card back")
    found = read_mode(desk)
    desk.check(found["mode"] == "show" and found["cards"] == [REPLICA, CANARY, RUNNER], f"Show read did not bring every card back: {found}")
    desk.shot("7-show-read-threads")
    state(desk)
    desk.notes.append("h in All: Fold read said and drawn; Threads view: '… 2 folded messages …' over the read cards, opened by a tap; "
                      "Fold read leaves the runner behind its line; Show read all three")



PACK_JS = """() => {
    const card = (id) => document.querySelector(`#side-cards > li[data-card][data-id='${id}']`);
    const info = (id) => { const li = card(id); const r = li.getBoundingClientRect();
        return {state: li.getAttribute('data-card-state'), edge: getComputedStyle(li).borderLeftColor, top: r.top,
                rows: document.querySelectorAll(`#side-cards > li[data-unpack-thread='${id}']`).length}; };
    return {mode: document.getElementById('side-cards').getAttribute('data-unpack'),
            chip: document.getElementById('side-unpack').innerText.trim(),
            pressed: document.getElementById('side-unpack').getAttribute('aria-pressed'),
            runner: info('RUNNER'), replica: info('REPLICA'), canary: info('CANARY')};
}""".replace("RUNNER", RUNNER).replace("REPLICA", REPLICA).replace("CANARY", CANARY)


# `#450 pack-triangle-hue`. A thread's pack triangle as drawn: the button's box and colour, the mark
# behind the triangle (there is to be none), the triangle itself (the mark's ::before: its width is its
# two transparent sides, its height its coloured base), and the card edge it is to match.
TRIANGLE_JS = """(id) => {
    const button = document.querySelector(`#side-cards > li[data-unpack-thread='${id}'] .unpack-pack`);
    if (!button) return null;
    const mark = button.querySelector('.unpack-pack-mark');
    const tri = getComputedStyle(mark, '::before');
    const card = document.querySelector(`#side-cards > li[data-card][data-id='${id}']`);
    const r = button.getBoundingClientRect(); const s = getComputedStyle(button); const m = getComputedStyle(mark);
    return {width: r.width, height: r.height, color: s.color, background: s.backgroundColor,
            outline: s.outlineColor, title: button.getAttribute('title'),
            aria: button.getAttribute('aria-keyshortcuts'),
            markBorder: m.borderTopWidth, markBackground: m.backgroundColor, markRadius: m.borderTopLeftRadius,
            triWidth: parseFloat(tri.borderLeftWidth) + parseFloat(tri.borderRightWidth),
            triHeight: parseFloat(tri.borderBottomWidth), triColor: tri.borderBottomColor,
            edge: getComputedStyle(card).borderLeftColor};
}"""


def triangle(desk: Desk, thread_id: str) -> dict[str, object]:
    found = desk.page.evaluate(TRIANGLE_JS, thread_id)
    assert isinstance(found, dict), f"no triangle on {thread_id}'s first unpacked row"
    return found


def packs(desk: Desk) -> dict[str, object]:
    found = desk.page.evaluate(PACK_JS)
    assert isinstance(found, dict)
    return found


def unpack_to(desk: Desk, pressed: str) -> None:
    for _ in range(3):
        if desk.page.get_attribute("#side-unpack", "aria-pressed") == pressed:
            return
        desk.page.click("#side-unpack")
        desk.settled()
    desk.check(desk.page.get_attribute("#side-unpack", "aria-pressed") == pressed, f"Unpack never reached {pressed}")


def pack_walk(desk: Desk) -> None:
    page = desk.page
    to_threads(desk)
    # `#2691 vibe-talk-thread-list-pack-unpack-last-k`: one Packed/Unpacked toggle, and
    # while Unpacked a scope — All, or Last K. Packed: no rows, no scope controls, every
    # card's edge its own colour.
    unpack_to(desk, "false")
    found = packs(desk)
    runner, replica, canary = found["runner"], found["replica"], found["canary"]
    assert isinstance(runner, dict) and isinstance(replica, dict) and isinstance(canary, dict)
    desk.check(found["chip"] == "Pack all" and found["mode"] == "packed", f"the chip packed: {found}")
    desk.check(runner["rows"] == 0 and replica["rows"] == 0 and canary["rows"] == 0,
               f"Packed left rows under a card: {found}")
    desk.check(page.evaluate("() => document.getElementById('side-unpack-scope').hidden"),
               "the scope controls are offered while Packed")
    desk.check(len({runner["edge"], replica["edge"], canary["edge"]}) == 3,
               f"the cards' edges are not their own colours: {found}")
    desk.shot("8-packed")

    # Unpacked, scope All: every thread's messages stand open under its card.
    unpack_to(desk, "true")
    desk.wait_for(f"() => document.querySelectorAll(\"#side-cards > li[data-unpack-thread='{RUNNER}']\").length > 0",
                  "Unpacked did not unpack the runner")
    desk.settled()
    found = packs(desk)
    runner, replica, canary = found["runner"], found["replica"], found["canary"]
    assert isinstance(runner, dict) and isinstance(replica, dict) and isinstance(canary, dict)
    desk.check(found["chip"] == "Unpack msgs" and found["mode"] == "unpacked", f"the chip unpacked: {found}")
    desk.check(runner["rows"] > 0 and replica["rows"] > 0 and canary["rows"] > 0,
               f"Unpacked left a thread packed: {found}")
    desk.check(not page.evaluate("() => document.getElementById('side-unpack-scope').hidden"),
               "the scope controls are not offered while Unpacked")
    desk.check(page.get_attribute("#side-unpack-all", "aria-pressed") == "true"
               and page.get_attribute("#side-unpack-lastk", "aria-pressed") == "false",
               "the scope does not start at All")
    desk.shot("8-unpacked-all")
    runner_top = float(str(runner["top"]))

    # Scope Last (K = 3): the runner's older replies fold behind one line, its newest
    # three stand open; the replica's three replies all stand; no card moves.
    page.click("#side-unpack-lastk")
    desk.wait_for("() => document.getElementById('side-unpack-lastk').getAttribute('aria-pressed') === 'true'",
                  "the Last scope was not taken")
    desk.settled()
    desk.check(page.get_attribute("#side-unpack-k", "value") == "3", "the K field does not start at 3")
    shown = page.evaluate(f"""() => [...document.querySelectorAll("#side-cards > li[data-unpack-thread='{RUNNER}']")]
        .filter((li) => li.getAttribute('data-read-run') !== 'member' && !li.hidden)
        .map((li) => li.getAttribute('data-id'))""")
    desk.check(shown == ["202", "204", "217", "219", "221"],
               f"Last 3 did not stand the root, the fold line and the newest three replies: {shown}")
    line = page.evaluate(f"""() => {{ const head = document.querySelector("#side-cards > li[data-unpack-thread='{RUNNER}'][data-read-run='head']");
        return head ? head.querySelector('.read-run').textContent : null; }}""")
    desk.check(line is not None and "5 folded messages, 5 unread" in str(line),
               f"the Last 3 fold line: {line!r}")
    replica_shown = page.evaluate(f"""() => [...document.querySelectorAll("#side-cards > li[data-unpack-thread='{REPLICA}']")]
        .filter((li) => li.getAttribute('data-read-run') !== 'member' && !li.hidden)
        .map((li) => li.getAttribute('data-id'))""")
    desk.check(replica_shown == ["209", "210", "212", "214"],
               f"Last 3 folded part of a three-reply thread: {replica_shown}")
    runner_after = packs(desk)["runner"]
    assert isinstance(runner_after, dict)
    desk.check(abs(float(str(runner_after["top"])) - runner_top) <= 1,
               "the Last scope moved the runner's card")
    desk.shot("8-unpacked-lastk")
    page.click("#side-unpack-all")
    desk.wait_for(f"() => !document.querySelector(\"#side-cards > li[data-unpack-thread='{RUNNER}'][data-read-run='head']\")",
                  "All scope left the runner folded")
    desk.settled()

    # The triangle packs a thread in place: the replica's, mid-list, under Unpack all. (The runner's card is
    # the last: packing it shortens the list under the reader, and at the list's end the browser clamps.)
    desk.wait_for(f"() => document.querySelector(\"#side-cards > li[data-unpack-thread='{REPLICA}'] .unpack-pack\") !== null",
                  "the replica's first unpacked row holds no triangle")
    label = page.get_attribute(f"#side-cards > li[data-unpack-thread='{REPLICA}'] .unpack-pack", "aria-label")
    desk.check(label == "Pack thread", f"the triangle is named {label!r}")
    # `#450 pack-triangle-hue`. Plain, larger, and in the thread's own colour. The triangle the disc
    # held was 0.6rem wide and 0.42rem tall (9.6px by 6.7px at the page's root size); this one is at
    # least half as wide again each way, with nothing drawn behind it, on a target a thumb can hit.
    drawn = triangle(desk, REPLICA)
    desk.check(drawn["markBorder"] == "0px" and drawn["markBackground"] in ("rgba(0, 0, 0, 0)", "transparent")
               and drawn["markRadius"] == "0px",
               f"the triangle still stands in a disc: border {drawn['markBorder']}, background {drawn['markBackground']}, radius {drawn['markRadius']}")
    desk.check(float(str(drawn["triWidth"])) >= 15 and float(str(drawn["triHeight"])) >= 10,
               f"the triangle is {drawn['triWidth']}px by {drawn['triHeight']}px, no bigger than the one in the disc")
    desk.check(float(str(drawn["width"])) >= 32 and float(str(drawn["height"])) >= 32,
               f"the triangle's hit target is {drawn['width']}px by {drawn['height']}px")
    desk.check(drawn["color"] == drawn["edge"] and drawn["triColor"] == drawn["edge"],
               f"the triangle is {drawn['triColor']}, the replica's edge {drawn['edge']}")
    # `#2107 vibe-talk-shortcut-hover-hints`: the title names the act alone; the ^ is said by
    # aria-keyshortcuts and, on a fine pointer, by the drawn hint below (in words: Caret) —
    # both from the keymap, so neither can drift from the binding or outlive the single-key switch.
    desk.check("Pack" in str(drawn["title"]) and drawn["aria"] == "^",
               f"the triangle's title {drawn['title']!r}, aria-keyshortcuts {drawn['aria']!r}")
    # Its hover wash and keyboard ring are that same colour, where a pointer can hover (a desk).
    if page.evaluate("() => matchMedia('(hover: hover) and (pointer: fine)').matches"):
        tri_sel = f"#side-cards > li[data-unpack-thread='{REPLICA}'] .unpack-pack"
        page.locator(tri_sel).hover()
        desk.wait_for("() => { const b = document.querySelector('#side-cards .unpack-pack:hover'); "
                      "return b && !['rgba(0, 0, 0, 0)', 'transparent'].includes(getComputedStyle(b).backgroundColor); }",
                      "a resting mouse lights no wash on the triangle")
        hovered = page.evaluate(
            "() => { const b = document.querySelector('#side-cards .unpack-pack:hover');"
            " return b ? getComputedStyle(b).backgroundColor : null; }")
        desk.check(hovered not in (None, "rgba(0, 0, 0, 0)", "transparent"),
                   f"a resting mouse lights no wash on the triangle: {hovered}")
        # The drawn hint names the act and its key in words (`#2107`): the title's Pack
        # sentence over "Caret", the ^ binding as the hint names punctuation keys. A rest
        # is re-made until it shows: a render's scroll can dismiss a hint still waiting
        # out its delay, as it dismisses a reader's, and a resting reader's hand re-rests.
        hinted = ""
        for _ in range(50):
            box = page.locator(tri_sel).bounding_box()
            if box:
                # Out and back in: moving inside the mark raises no new pointerover.
                page.mouse.move(box["x"] - 6, box["y"] - 6)
                page.mouse.move(box["x"] + box["width"] / 2, box["y"] + box["height"] / 2)
            page.wait_for_timeout(200)
            hinted = str(page.evaluate(
                "() => { const tip = document.querySelector('.key-tooltip');"
                " return tip && !tip.hidden ? tip.textContent : ''; }"))
            if "Caret" in hinted:
                break
        desk.check("Pack" in hinted and "Caret" in hinted, f"the triangle's hint: {hinted!r}")
        desk.shot("8-triangle-hint")
        page.keyboard.press("Tab")
        page.locator(tri_sel).focus()
        desk.wait_for(f"() => document.activeElement === document.querySelector(\"{tri_sel}\") "
                      f"&& getComputedStyle(document.querySelector(\"{tri_sel}\")).outlineStyle !== 'none' "
                      f"&& getComputedStyle(document.querySelector(\"{tri_sel}\")).outlineColor === '" + str(drawn["edge"]) + "'",
                      "the triangle's keyboard ring is not in its edge's colour")
        ring = page.evaluate(
            f"() => {{ const s = getComputedStyle(document.querySelector(\"{tri_sel}\"));"
            " return {style: s.outlineStyle, color: s.outlineColor}; }")
        desk.check(ring["style"] != "none" and ring["color"] == drawn["edge"],
                   f"the triangle's keyboard ring is {ring}, its edge {drawn['edge']}")
        page.locator(tri_sel).evaluate("(b) => b.blur()")
        page.mouse.move(0, 0)
        desk.settled()
    desk.notes.append(f"the pack triangle {float(str(drawn['triWidth'])):.0f}px by {float(str(drawn['triHeight'])):.0f}px on a "
                      f"{float(str(drawn['width'])):.0f}px target, in its card edge's colour {drawn['edge']}, "
                      "its ^ said by aria-keyshortcuts and the drawn hint (Caret)")
    page.evaluate(f"() => document.querySelector(\"#side-cards > li[data-card][data-id='{REPLICA}']\").scrollIntoView({{block: 'start'}})")
    desk.settled()
    before = packs(desk)["replica"]
    assert isinstance(before, dict)
    desk.shot("8-triangle")
    # A raw tap at the triangle's centre on the phone: Playwright's tap first scrolls the
    # target to the viewport's centre, which resets this list's scrollTop to 0 and would
    # move the card before the pack is even asked to hold it. The owner's tap does not.
    tri_box = page.locator(f"#side-cards > li[data-unpack-thread='{REPLICA}'] .unpack-pack").bounding_box()
    if "phone" in desk.label and tri_box:
        page.touchscreen.tap(tri_box["x"] + tri_box["width"] / 2, tri_box["y"] + tri_box["height"] / 2)
    else:
        page.click(f"#side-cards > li[data-unpack-thread='{REPLICA}'] .unpack-pack")
    desk.wait_for(f"() => document.querySelectorAll(\"#side-cards > li[data-unpack-thread='{REPLICA}']\").length === 0",
                  "the triangle did not pack the replica")
    desk.settled()
    after = packs(desk)["replica"]
    assert isinstance(after, dict)
    moved = float(str(after["top"])) - float(str(before["top"]))
    desk.check(abs(moved) <= 1, f"packing moved the replica's card by {moved:.1f}px")
    unpack_to(desk, "false")
    # A click on the replica's card, which says its first message (the runner's says a summary, so goes two
    # ways): whole, the last K, collapsed (`#2691`).
    for want in ("expanded", "lastk", "collapsed"):
        page.click(f"#side-cards > li[data-card][data-id='{REPLICA}'] .side-card")
        desk.wait_for(f"() => document.querySelector(\"#side-cards > li[data-card][data-id='{REPLICA}']\").getAttribute('data-card-state') === '{want}'",
                      f"a click on the replica's card did not go to {want}")
        desk.settled()
        lit = page.evaluate("() => document.querySelectorAll('#side-cards > li[data-highlighted]').length")
        desk.check(lit == 0, "a click on a card of the thread list highlighted it")
    # The runner card's "N unread" press: every unread reply stands open, the read ones folded.
    page.click(f"#side-cards > li[data-card][data-id='{RUNNER}'] .side-card")
    desk.settled()
    unread_press = page.evaluate(f"""() => {{ const b = document.querySelector("#side-cards > li[data-card][data-id='{RUNNER}'] .side-card-unread-press");
        return b ? b.getAttribute('aria-label') : null; }}""")
    desk.check(unread_press is not None and "unread" in str(unread_press), f"the runner's N unread is not its own press: {unread_press!r}")
    page.click(f"#side-cards > li[data-card][data-id='{RUNNER}'] .side-card-unread-press")
    desk.wait_for(f"() => document.querySelector(\"#side-cards > li[data-card][data-id='{RUNNER}']\").getAttribute('data-card-state') === 'unreads'",
                  "the N unread press did not unpack at the unreads")
    desk.settled()
    # The runner's replies are all unread here, so the press stands every one open and
    # folds nothing; the read-folding half is pinned where read replies exist (the page
    # suite's mixed thread, and the Last scope's count above).
    folded = page.evaluate(f"""() => [...document.querySelectorAll("#side-cards > li[data-unpack-thread='{RUNNER}']")]
        .filter((li) => li.hasAttribute('data-read-run')).map((li) => li.getAttribute('data-id'))""")
    desk.check(folded == [], f"the unreads press folded {folded} of an all-unread thread")
    shown = page.evaluate(f"""() => [...document.querySelectorAll("#side-cards > li[data-unpack-thread='{RUNNER}']")]
        .filter((li) => !li.hidden).map((li) => li.getAttribute('data-id'))""")
    desk.check(shown == ["202", "204", "206", "208", "211", "213", "217", "219", "221"],
               f"the unreads press did not stand every reply open: {shown}")
    desk.shot("8-unreads")
    unpack_to(desk, "false")
    state(desk)
    desk.notes.append("Packed: no rows, no scope; Unpacked All: every thread open; Last 3: the runner's older "
                      "replies behind one line (5 folded, 5 unread), the replica whole, no card moved; the "
                      f"triangle packed the replica, its card moved {moved:.1f}px; card clicks went whole, last K, "
                      "collapsed; the N unread press stood every reply of the all-unread runner open")


if __name__ == "__main__":
    raise SystemExit(main())
