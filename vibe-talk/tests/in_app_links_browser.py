#!/usr/bin/env python3
"""Follow a link to a message inside the app, in real Chromium, and come back with Back.

`#543 in-app-message-links`. The owner, 2026-10-26: threads whose messages cite earlier ones by their
chat permalinks are "really horrible on mobile" — every tap leaves for the chat service — so a link to a
message in a channel the app reads opens the message in the app, and the Android back gesture returns.
The server marks such a link with what it names (src/message_links.rs); the fake-DOM suite
(tests/js/voice_page.test.mjs) pins what the page does with the mark, its history entries and their
undoing, but it lays nothing out and has no real history, so it cannot say whether the reader really
lands on the message, whether a real Back (a browser traversal, the gesture's own path) undoes the jump,
or whether the reader's message comes back at the same height. This does.

It serves the checked-out page and the fake API of tests/two_column_browser.py — a channel taller than
the window with three threads — and gives three messages bodies as the server renders a link to a
message: 220 a bare link to 206, a reply in the runner thread; 207 a named link to 201, six rows up;
and 206 itself a bare link to 201, for a second jump from the first's landing. Each anchor carries the
`data-msg` the server writes for that address.

At 1280x800 and at 393x852 with touch, the same walk:

  the channel opened in All, the reader scrolled up so 220 sits a third of the way down -> 220's link
  is drawn as the app's, "#lead team › reply" -> tapped: the runner thread opens and 206 is landed on,
  one history entry deeper, the address naming 206 -> a real Back (`page.go_back`): the thread closes,
  All is back, 220 at the height it was -> 207's link, "the plan", tapped: 201 landed on up the list
  -> a real Back: 207 at the height it was -> 220's link again, and from 206 in the thread its own link
  to 201, "#lead team › message": two entries over the start, All again on 201 -> Back: the thread, on
  206 -> Back: All, 220 at the height it was, on the entry the first jump was taken from.

`#890 voice-page-linked-highlight`: the first landing on 206 is drawn marked as the linked message, an edge
on the row and a "Linked message" note at its head, on screen, with a × a thumb can take; on the desk the
mouse crossing another message selects it and the mark stays.

`#1336 doc-back-side-thread-hidden`, on the desk only: in two columns, a document link (`data-doc`,
the other mark `wireMessageLinks` takes in-app) in a reply of the side column's thread opens the
reader, and the reader's Back restores that thread visibly — its pane drawn again, not left
`display: none` with its rows in the DOM but no box. A phone has no side column to restore (one
column, or the thread list), so this step is the desk's.

`#2863 vibe-talk-message-pop-out`: 220's body also names 201 ("the plan"), so it references two other
messages, the owner's floating index. On the desk, last: 220's ⋯ menu offers Open in window (the stylesheet
draws it in the desktop regime) -> chosen: a second page opens, blank (about:blank) and of this origin, its
opener this page, holding 220 drawn in the page's own stylesheets (its body's colours and font are this
page's) with no script and no load but the stylesheets -> each of its two links clicked: 206, then 201,
landed HERE in All (the stay rule: no thread opens), the Linked message mark on screen, the pop-out still
open and unchanged -> this page's Back undoes the last landing -> this page reloaded: the pop-out shows its
stale banner and its in-app links lose their addresses. On the phone the same menu does not draw the item.
Stills (--screenshots): the open menu and the pop-out, each in dark and light, and the phone's menu.

No page error at any step. Pass --screenshots DIR to keep a PNG of each landing.
"""

from __future__ import annotations

import argparse
import os
import tempfile
import threading
from http.server import ThreadingHTTPServer
from pathlib import Path
from typing import TYPE_CHECKING, Literal
from urllib.parse import quote, unquote, urlsplit

import offline_cache_browser as fixture
from offline_cache_browser import CHANNEL, SCOPES, TOKEN, Json, check, handler_for
from two_column_browser import RUNNER, ColumnsApi, Desk
import page_sources
import browser_waits

if TYPE_CHECKING:
    from collections.abc import Callable

    from playwright.sync_api import BrowserContext, BrowserType, Page, Route

# (label, width, height, phone). The phone is the owner's: 393x852.
SIZES = (("desk-1280", 1280, 800, False), ("phone-393", 393, 852, True))
LINK_ATTRS = 'target="_blank" rel="noopener noreferrer nofollow"'


def address(message_id: str) -> str:
    """The message's address in the service, as a Discord client hands one out."""
    return f"https://discord.com/channels/100000000000000009/{CHANNEL['id']}/{message_id}"


def mark(message_id: str, thread: str = "") -> str:
    """The `data-msg` the server writes on a link to the message, a reply in `thread`."""
    return ":".join(quote(part, safe="") for part in ("discord", str(CHANNEL["id"]), message_id, thread))


def link_body(href: str, data: str, text: str) -> str:
    return f'<p>see <a href="{href}" data-msg="{data}" {LINK_ATTRS}>{text}</a> above</p>\n'


DOC_KEY = "paste:side-doc"
DOC_HREF = "https://paste.example/side-doc"
DOC_ROW: Json = {
    "key": DOC_KEY, "kind": "paste", "issue_number": None, "issue_status": None,
    "url": DOC_HREF, "file_name": "side-doc", "title": "Side guide",
    "fetched": True, "version": "1", "fetched_ms": 1_790_000_000_000, "moved_to": None,
    "mention_count": 1, "first_mentioned_ms": 1_790_000_000_000, "last_mentioned_ms": 1_790_000_000_000,
    "mentions": [{"channel_id": CHANNEL["id"], "message_id": "208", "thread_id": RUNNER,
                  "posted_ms": 1_790_000_000_000, "author": "ci-bot", "label": "the side guide"}],
}
DOC_CONTENT = "# Side guide\n\nOpened from the side thread.\n\nMore words follow here.\n"


def doc_link_body() -> str:
    """A body as the server renders a link to a document: its `data-doc` mark (`#1073`)."""
    return f'<p>read <a href="{DOC_HREF}" data-doc="{DOC_KEY}" {LINK_ATTRS}>the side guide</a> here</p>\n'


class LinkedApi(ColumnsApi):
    """The columns channel, two late messages linking to earlier ones as the server renders them,
    and one runner reply (208) linking to a document, for the side column's walk (`#1336`)."""

    def __init__(self) -> None:
        super().__init__()
        for row in self.messages:
            if row["id"] == "220":
                # `#2863`: two references, the pop-out's floating index; the first is the one the
                # walk above taps in the list.
                row["content_html"] = (link_body(address("206"), mark("206", RUNNER), address("206"))
                                       + link_body(address("201"), mark("201"), "the plan"))
            if row["id"] == "207":
                row["content_html"] = link_body(address("201"), mark("201"), "the plan")
            if row["id"] == "206":
                row["content_html"] = link_body(address("201"), mark("201"), address("201"))
            if row["id"] == "208":
                row["content_html"] = doc_link_body()

    def post(self, path: str, body: Json) -> tuple[int, Json]:
        if path == "/api/v1/documents/fetch":
            return 200, {"ok": True}
        return super().post(path, body)


def documents_handler(api: LinkedApi) -> type:
    """The fake API's handler, plus the Documents list and the one document this walk reads."""
    base = handler_for(api)

    class Handler(base):  # type: ignore[valid-type, misc]
        def do_GET(self) -> None:  # noqa: N802 - BaseHTTPRequestHandler's API
            path = unquote(urlsplit(self.path).path)
            if path in ("/api/v1/documents", f"/api/v1/documents/{DOC_KEY}"):
                if SCOPES.get(self.headers.get("Authorization") or "") is None:
                    self.json(401, {"error": "unauthenticated", "detail": "unknown token"})
                elif path == "/api/v1/documents":
                    self.json(200, {"documents": [DOC_ROW], "total": 1, "revision": 1})
                else:
                    self.json(200, {"document": {"title": "Side guide", "url": DOC_HREF, "kind": "paste"},
                                    "content": DOC_CONTENT, "outline": ["Side guide"]})
                return
            super().do_GET()

    return Handler


# Where the reader is: the row's top in the window, the list's scroll, the thread heading, the picker,
# the status line, the history's length, where the browser is in it (forward entries count in the
# length, so a depth is read from the Navigation API's index) and the address.
SPOT_JS = """(id) => {
    const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
    return {
        top: row ? row.getBoundingClientRect().top : null,
        scroll: document.getElementById('scroll-area').scrollTop,
        thread: !document.getElementById('thread-heading').hidden,
        picker: document.getElementById('thread-select').value,
        status: document.getElementById('status').textContent,
        length: history.length,
        index: navigation.currentEntry.index,
        search: location.search,
    };
}"""

# A link in a row: its words, whether the app took it, and its middle, for a tap.
LINK_JS = """(id) => {
    const a = document.querySelector(`#discord-log > li[data-id="${id}"] .md a[data-msg]`);
    if (!a) return null;
    a.scrollIntoView({block: 'nearest'});
    const r = a.getBoundingClientRect();
    return {text: a.textContent, inApp: a.hasAttribute('data-in-app'), href: a.getAttribute('href'),
            x: r.left + Math.min(r.width / 2, 20), y: r.top + r.height / 2};
}"""


# `#2863 vibe-talk-message-pop-out`. The open ⋯ menu's Open in window: there, drawn (a box), its words, and
# the item above it.
POPOUT_ITEM_JS = """() => {
    const item = document.querySelector('.row-more-menu:not([hidden]) .row-popout-button');
    return {present: Boolean(item), drawn: Boolean(item) && item.getClientRects().length > 0,
            text: item ? item.textContent : '', after: item?.previousElementSibling?.className || ''};
}"""

# The pop-out drawn and its stylesheets applied.
POPOUT_READY_JS = """() => {
    const sheets = [...document.styleSheets];
    return Boolean(document.querySelector('.popout-message')) && sheets.length > 0
        && sheets.every((sheet) => { try { return sheet.cssRules.length > 0; } catch (_e) { return false; } });
}"""

# What the pop-out is: its address, its opener's origin, what runs and loads in it, its body's look, and
# what it holds.
POPOUT_FACTS_JS = """() => {
    const style = getComputedStyle(document.body);
    return {
        url: location.href, openerOrigin: window.opener ? window.opener.location.origin : null,
        sheets: [...document.querySelectorAll('link[rel="stylesheet"]')].map((link) => link.href),
        scripts: document.scripts.length,
        resources: performance.getEntriesByType('resource').map((entry) => entry.name),
        background: style.backgroundColor, color: style.color, font: style.fontFamily,
        id: document.querySelector('.popout-message')?.getAttribute('data-id') || null,
        links: document.querySelectorAll('.popout-message a[data-msg]').length,
        show: document.querySelector('.popout-show')?.textContent || '',
        stale: !document.querySelector('.popout-stale').hidden,
    };
}"""

# This page's body, as the pop-out's is compared with it.
BODY_STYLE_JS = """() => {
    const style = getComputedStyle(document.body);
    return {background: style.backgroundColor, color: style.color, font: style.fontFamily,
            sheets: [...document.querySelectorAll('link[rel="stylesheet"]')].map((link) => link.href)};
}"""

# A stale pop-out: its banner's words, in-app links still holding an address, its button disabled.
POPOUT_STALE_JS = """() => ({
    words: document.querySelector('.popout-stale').textContent,
    hrefs: document.querySelectorAll('.popout-message a[data-msg][href]').length,
    disabled: document.querySelector('.popout-show').disabled,
})"""


class Spot:
    """What `SPOT_JS` read, with the types each part has."""

    def __init__(self, found: Json) -> None:
        top = found["top"]
        self.top = float(top) if isinstance(top, (int, float)) else None
        self.scroll = float(str(found["scroll"]))
        self.thread = bool(found["thread"])
        self.picker = str(found["picker"])
        self.status = str(found["status"])
        self.length = int(str(found["length"]))
        self.index = int(str(found["index"]))
        self.search = str(found["search"])


def drift(before: Spot, after: Spot) -> float:
    """How far the reader's message moved between two spots, in pixels; infinite where it is not drawn."""
    if before.top is None or after.top is None:
        return float("inf")
    return abs(after.top - before.top)


class Link:
    """What `LINK_JS` read of a link, with the types each part has."""

    def __init__(self, found: Json) -> None:
        self.text = str(found["text"])
        self.in_app = bool(found["inApp"])
        self.href = str(found["href"])
        self.x = float(str(found["x"]))
        self.y = float(str(found["y"]))


# The side thread's pane and its linking row, as laid out: `#1336`'s measure. `hidden` alone
# would not say it — the check is the computed style and a real box inside the side scroller.
SIDE_JS = """() => {
    const side = document.getElementById('side-pane');
    const style = getComputedStyle(side);
    const row = document.querySelector('#side-log > li[data-id="208"]');
    const area = document.getElementById('side-scroll');
    const r = row ? row.getBoundingClientRect() : null;
    const a = area ? area.getBoundingClientRect() : null;
    return {
        sideHidden: side.hidden, sideDisplay: style.display, sideVisibility: style.visibility,
        sideRects: side.getClientRects().length,
        discordHidden: document.getElementById('pane-discord').hidden,
        docsHidden: document.getElementById('pane-docs').hidden,
        rows: document.querySelectorAll('#side-log > li[data-id]').length,
        linkedInside: Boolean(r && a && r.bottom > a.top && r.top < a.bottom
            && r.right > a.left && r.left < a.right),
        linkedRects: row ? row.getClientRects().length : 0,
        linkedText: row ? row.textContent : '',
        columns: document.getElementById('screen-main').getAttribute('data-columns'),
        viewLabel: document.getElementById('view-switch-label').textContent,
        status: document.getElementById('status').textContent,
    };
}"""

# The document link in the side thread: its words, whether the app took it, and its middle.
DOC_LINK_JS = """() => {
    const a = document.querySelector('#side-log > li[data-id="208"] .md a[data-doc]');
    if (!a) return null;
    a.scrollIntoView({block: 'center'});
    const r = a.getBoundingClientRect();
    return {text: a.textContent, inApp: a.hasAttribute('data-in-app'), href: a.getAttribute('href'),
            x: r.left + r.width / 2, y: r.top + r.height / 2};
}"""


class SideState:
    """What `SIDE_JS` read, with the types each part has."""

    def __init__(self, found: Json) -> None:
        self.side_hidden = bool(found["sideHidden"])
        self.side_display = str(found["sideDisplay"])
        self.side_visibility = str(found["sideVisibility"])
        self.side_rects = int(str(found["sideRects"]))
        self.discord_hidden = bool(found["discordHidden"])
        self.docs_hidden = bool(found["docsHidden"])
        self.rows = int(str(found["rows"]))
        self.linked_inside = bool(found["linkedInside"])
        self.linked_rects = int(str(found["linkedRects"]))
        self.linked_text = str(found["linkedText"])
        self.columns = str(found["columns"])
        self.view_label = str(found["viewLabel"])
        self.status = str(found["status"])

    def __repr__(self) -> str:
        return (f"SideState(side_hidden={self.side_hidden}, display={self.side_display!r}, "
                f"visibility={self.side_visibility!r}, rects={self.side_rects}, rows={self.rows}, "
                f"linked_inside={self.linked_inside}, linked_rects={self.linked_rects}, "
                f"columns={self.columns!r}, view={self.view_label!r}, status={self.status!r})")


LANDED_JS = """(id) => document.querySelector(`#discord-log > li[data-id="${id}"]`)?.getAttribute('data-landed') === 'true'"""

def box_of(value: object) -> dict[str, float] | None:
    """A box `MARK_JS` measured, its numbers as floats; None where the element is not drawn."""
    if not isinstance(value, dict):
        return None
    return {str(key): float(number) for key, number in value.items() if isinstance(number, (int, float))}


def number_of(value: object) -> float:
    """A coordinate the page answered, as a float."""
    return float(value) if isinstance(value, (int, float)) else 0.0


# `#890 voice-page-linked-highlight`. The linked message's mark as the browser draws it: the row's attribute and
# edge, the note at its head and the × on the note, with the boxes of the note and the × and the window's height.
MARK_JS = """(id) => {
    const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
    if (!row) return null;
    const note = row.querySelector(':scope > .linked-marker');
    const clear = note && note.querySelector('.linked-marker-clear');
    const box = (node) => {
        if (!node) return null;
        const r = node.getBoundingClientRect();
        return {top: r.top, bottom: r.bottom, width: r.width, height: r.height};
    };
    return {linked: row.getAttribute('data-linked'), shadow: getComputedStyle(row).boxShadow,
            note: box(note), words: note ? note.textContent : '', clear: box(clear),
            area: box(document.getElementById('scroll-area')),
            selected: document.querySelector('#discord-log > li[data-selected="true"]')?.getAttribute('data-id') || null};
}"""


def arguments() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument(
        "--browser-executable",
        default=os.environ.get("VIBE_TALK_CHROMIUM"),
        help="Chrome/Chromium executable (default: Playwright's bundled Chromium)",
    )
    parser.add_argument(
        "--web-root",
        type=Path,
        default=fixture.WEB_ROOT,
        help=f"directory holding the page to serve (default: the checked-out {fixture.WEB_ROOT})",
    )
    parser.add_argument(
        "--port",
        type=int,
        default=0,
        help="port for the fake API on 127.0.0.1 (default: 0, any free port)",
    )
    parser.add_argument(
        "--screenshots",
        type=Path,
        help="directory to write one PNG per landing into (default: none are kept)",
    )
    return parser.parse_args()


def main() -> int:
    args = arguments()
    try:
        from playwright.sync_api import sync_playwright
    except ImportError as error:
        raise SystemExit(
            "Python Playwright is required: python3 -m pip install --user playwright && "
            "python3 -m playwright install chromium"
        ) from error
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    fixture.WEB_ROOT = page_sources.served(args.web_root)
    report: list[str] = []
    with sync_playwright() as playwright:
        for label, width, height, phone in SIZES:
            report.append(walk(playwright.chromium, args, label, width, height, phone))
    for line in report:
        print(line)
    return 0


def walk(chromium: BrowserType, args: argparse.Namespace, label: str, width: int, height: int, phone: bool) -> str:
    """One reader at one size, against a fresh fake API and a fresh browser profile."""
    api = LinkedApi()
    server = ThreadingHTTPServer(("127.0.0.1", args.port), documents_handler(api))
    server.daemon_threads = True
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    origin = f"http://127.0.0.1:{server.server_port}"
    try:
        with tempfile.TemporaryDirectory(prefix="vibe-talk-chrome-msglinks-") as profile:
            if phone:
                context = chromium.launch_persistent_context(
                    profile, headless=True, executable_path=args.browser_executable,
                    viewport={"width": width, "height": height}, color_scheme="dark",
                    device_scale_factor=2.625, is_mobile=True, has_touch=True,
                )
                browser_waits.hot_host_timeouts(context)
            else:
                context = chromium.launch_persistent_context(
                    profile, headless=True, executable_path=args.browser_executable,
                    viewport={"width": width, "height": height}, color_scheme="dark",
                )
                browser_waits.hot_host_timeouts(context)
            # Nothing may leave for the service: a request there is a jump that did not stay.
            left: list[str] = []
            def leaving(route: Route) -> None:
                left.append(route.request.url)
                route.abort()

            context.route("https://discord.com/**", leaving)
            context.route("https://paste.example/**", leaving)
            version = context.browser.version if context.browser else "Chromium"
            page = context.pages[0]
            errors: list[str] = []
            page.on("pageerror", lambda error: errors.append(str(error)))
            reader = Reader(Desk(page, args.screenshots, label, width, height), phone)
            reader.leaving = leaving
            page.goto(f"{origin}/", wait_until="load")
            browser_waits.sign_in(page, TOKEN, browser_waits.SetupWatch(page), ready="#search-toggle")
            # `#1781`: sign-in lands on the channel, open in All.
            reader.desk.wait_for("() => document.querySelectorAll('#discord-log > li[data-id]').length === 24",
                                 "the channel did not open in All")
            reader.desk.settled()
            reader.walk()
            if not phone:
                reader.side_document()
                reader.popout(context, origin)
            else:
                reader.no_popout_on_phone()
            check(not left, f"{label}: a tap left for the service: {left}")
            check(not errors, f"{label}: the page threw: {errors}")
            context.close()
            return f"{version} at {width}x{height}: " + "; ".join(reader.desk.notes)
    finally:
        api.stopping.set()
        server.shutdown()
        server.server_close()
        thread.join()


class Reader:
    """The page at one size, and a finger or a mouse on it."""

    def __init__(self, desk: Desk, phone: bool) -> None:
        self.desk = desk
        self.phone = phone
        # The walk's route for an address that leaves for the service (`#2863` lifts and restores it).
        self.leaving: Callable[[Route], None] = lambda route: route.abort()

    @property
    def page(self) -> Page:
        return self.desk.page

    def spot(self, message_id: str) -> Spot:
        found: Json = self.page.evaluate(SPOT_JS, message_id)
        return Spot(found)

    def side_state(self) -> SideState:
        found: Json = self.page.evaluate(SIDE_JS)
        return SideState(found)

    def side_document(self) -> None:
        """`#1336 doc-back-side-thread-hidden`: on the desk, open the side thread's document and
        come back with the reader's Back. The thread the reader came from must be visible again."""
        page = self.page
        page.click("#column-toggle")
        self.desk.wait_for("() => document.getElementById('side-column').getClientRects().length > 0"
                           " && document.querySelectorAll('#side-cards > li').length === 3",
                           "two columns did not open for the side document walk")
        page.click(f"#side-cards > li[data-id='{RUNNER}'] .side-card-open")
        self.desk.wait_for("() => document.querySelectorAll('#side-log > li[data-id]').length === 9"
                           " && Boolean(document.querySelector('#side-log > li[data-id=\"208\"] .md a[data-doc]'))",
                           "the side thread with the document link did not open")
        self.desk.settled()
        before = self.side_state()
        self.desk.check(not before.side_hidden and before.side_display != "none" and before.side_rects > 0,
                        f"fixture: the side thread is not visible before its document opens: {before}")
        self.desk.check(before.rows == 9 and "the side guide" in before.linked_text,
                        f"fixture: the side thread does not draw its linking reply: {before}")

        found: Json | None = page.evaluate(DOC_LINK_JS)
        self.desk.check(found is not None, "208 draws no document link in the side thread")
        self.desk.settled()
        found = page.evaluate(DOC_LINK_JS)
        assert found is not None
        link = Link(found)
        self.desk.check(link.text == "the side guide" and link.in_app,
                        f"the side thread's document link is not the app's: {link.text!r} inApp={link.in_app}")
        page.mouse.click(link.x, link.y)
        self.desk.wait_for("() => !document.getElementById('docs-reader').hidden"
                           " && document.getElementById('doc-title').textContent.includes('Side guide')",
                           "the side thread's document link did not open the reader")
        self.desk.settled()
        reading = self.side_state()
        self.desk.shot("side-document")

        page.click("#doc-back")
        self.desk.wait_for("() => document.getElementById('pane-docs').hidden"
                           " && document.getElementById('status').textContent === 'Back where you were.'",
                           "Back from the side thread's document did not return to the channel")
        self.desk.settled()
        after = self.side_state()
        self.desk.check(after.view_label == "Channel" and after.columns == "two" and after.docs_hidden,
                        f"Back did not restore the channel in two columns: {after}")
        self.desk.check(not after.side_hidden and after.side_display != "none"
                        and after.side_visibility != "hidden" and after.side_rects > 0,
                        f"Back left the side thread hidden ({after.side_display}, {after.side_rects} boxes): {after}")
        self.desk.check(after.rows == 9 and after.linked_rects > 0 and after.linked_inside
                        and "the side guide" in after.linked_text,
                        f"Back did not put the side thread's linking reply back on screen: {after}")
        self.desk.check(reading.discord_hidden,
                        f"while the document was open the channel's own pane was never hidden: {reading}")
        self.desk.shot("side-document-back")
        self.desk.notes.append("side thread's document opened and Back restored the thread visibly")

    def scroll_to_middle(self, message_id: str) -> Spot:
        """Scroll the list so the row sits a third of the way down the window, as a reader reading it."""
        self.page.evaluate(
            """(id) => {
                const area = document.getElementById('scroll-area');
                const row = document.querySelector(`#discord-log > li[data-id="${id}"]`);
                area.scrollTop += row.getBoundingClientRect().top - area.getBoundingClientRect().top
                    - area.clientHeight / 3;
            }""",
            message_id,
        )
        self.desk.settled()
        self.page.wait_for_timeout(150)
        self.desk.settled()
        return self.spot(message_id)

    def tap_link(self, message_id: str) -> Link:
        found: Json | None = self.page.evaluate(LINK_JS, message_id)
        self.desk.check(found is not None, f"{message_id} draws no marked link")
        self.desk.settled()
        found = self.page.evaluate(LINK_JS, message_id)
        assert found is not None
        link = Link(found)
        if self.phone:
            self.page.touchscreen.tap(link.x, link.y)
        else:
            self.page.mouse.click(link.x, link.y)
        return link

    def back(self) -> None:
        """The browser's own Back: a real traversal, the path the phone's gesture takes."""
        self.page.go_back(wait_until="commit")
        self.desk.settled()

    def wait_back_where(self, message_id: str, why: str) -> Spot:
        self.desk.wait_for(
            """() => document.getElementById('status').textContent === 'Back where you were.'""", why)
        self.desk.settled()
        return self.spot(message_id)

    def same_height(self, before: Spot, after: Spot, what: str) -> None:
        moved = drift(before, after)
        self.desk.check(moved <= 2, f"{what}: Back put the reader's message at {after.top}, "
                                    f"not {before.top} ({moved:.0f}px off)")

    def linked_mark(self, message_id: str) -> None:
        """`#890 voice-page-linked-highlight`. The landed message drawn marked, its note on screen with a × a thumb
        can take; and on a desk, still marked after the mouse crosses another message and selects it."""
        mark: Json | None = self.page.evaluate(MARK_JS, message_id)
        self.desk.check(mark is not None and mark["linked"] == "true", f"{message_id} is not marked as the linked message")
        assert mark is not None
        # Both of the mark's inset shadows, the edge and the tint: a later rule (a summarised root's edge) that
        # won the cascade would leave one.
        self.desk.check(str(mark["shadow"]).count("inset") >= 2,
                        f"the linked message does not draw its edge and tint: {mark['shadow']!r}")
        note, clear, area = box_of(mark["note"]), box_of(mark["clear"]), box_of(mark["area"])
        self.desk.check(note is not None and note["height"] > 0 and "Linked message" in str(mark["words"]),
                        f"the linked message's note is not drawn: {note}")
        assert note is not None and area is not None
        self.desk.check(note["top"] >= area["top"] - 1 and note["bottom"] <= area["bottom"] + 1,
                        f"the linked message's note is off the screen: {note} in {area}")
        self.desk.check(clear is not None and clear["width"] >= 24 and clear["height"] >= 24,
                        f"the note's × is too small to take: {clear}")
        assert clear is not None
        if not self.phone:
            other: Json | None = self.page.evaluate(
                """(id) => {
                    const row = [...document.querySelectorAll('#discord-log > li[data-id]')]
                        .find((one) => one.getAttribute('data-id') !== id && one.getBoundingClientRect().height > 0
                            && one.getBoundingClientRect().top > document.getElementById('scroll-area').getBoundingClientRect().top);
                    if (!row) return null;
                    const r = row.getBoundingClientRect();
                    return {id: row.getAttribute('data-id'), x: r.left + r.width / 2, y: r.top + Math.min(r.height / 2, 12)};
                }""",
                message_id,
            )
            self.desk.check(other is not None, "no other message on screen to cross with the mouse")
            assert other is not None
            self.page.mouse.move(number_of(other["x"]), number_of(other["y"]), steps=4)
            self.desk.wait_for(f"() => document.querySelector('#discord-log > li[data-selected=\"true\"]')?.getAttribute('data-id') === '{other['id']}'",
                               f"the mouse did not select {other['id']}")
            after: Json | None = self.page.evaluate(MARK_JS, message_id)
            assert after is not None
            self.desk.check(after["selected"] == other["id"], f"the mouse did not select {other['id']}: {after['selected']}")
            self.desk.check(after["linked"] == "true", "the mouse crossing another message took the mark away")
        self.desk.notes.append(f"{message_id} marked, note {note['height']:.0f}px, x {clear['width']:.0f}x{clear['height']:.0f}px")

    def open_menu(self, message_id: str) -> None:
        """The row's ⋯ menu, opened as the pointer opens it."""
        page = self.page
        self.scroll_to_middle(message_id)
        page.click(f'#discord-log > li[data-id="{message_id}"] .row-more-button')
        self.desk.wait_for("() => document.querySelector('.row-more-menu:not([hidden])') !== null",
                           f"{message_id}'s ⋯ menu did not open")
        self.desk.settled()

    def shot_both(self, target: Page, name: str, mirrored: bool = True) -> None:
        """A still of `target` in dark and in light, the scheme put back to dark after. Both windows
        change scheme together, as one desk's would: the pop-out's theme is the main window's,
        mirrored onto its root, so a pop-out still waits for the mirror to match (a stale one, whose
        main window is gone, is mirrored no more: `mirrored=False`)."""
        if not self.desk.screenshots:
            return
        schemes: tuple[tuple[Literal["dark", "light"], bool], ...] = (("dark", True), ("light", True), ("dark", False))
        for scheme, keep in schemes:
            for page in {id(one): one for one in (self.page, target)}.values():
                page.emulate_media(color_scheme=scheme)
            self.desk.settled()
            if target is not self.page and mirrored:
                theme = self.page.evaluate("() => document.documentElement.getAttribute('data-theme')")
                target.wait_for_function(f"() => document.documentElement.getAttribute('data-theme') === {theme!r}",
                                         polling=100)
            if keep:
                target.screenshot(path=str(self.desk.screenshots / f"{self.desk.label}-{name}-{scheme}.png"))

    def no_popout_on_phone(self) -> None:
        """`#2863`: on the phone the ⋯ menu does not draw Open in window: a window there is a tab."""
        self.open_menu("220")
        drawn: Json = self.page.evaluate(POPOUT_ITEM_JS)
        self.desk.check(bool(drawn["present"]) and not drawn["drawn"],
                        f"the phone's ⋯ menu draws Open in window: {drawn}")
        self.shot_both(self.page, "menu-no-popout")
        self.page.keyboard.press("Escape")
        self.desk.notes.append("phone: the ⋯ menu holds Open in window undrawn")

    def popout(self, context: BrowserContext, origin: str) -> None:
        """`#2863 vibe-talk-message-pop-out`, on the desk: 220 popped out, its two links driving this page."""
        page = self.page
        notes = self.desk.notes
        # One column, the owner's All: the side document's walk above left two open.
        if page.evaluate("() => document.getElementById('side-column').getClientRects().length > 0"):
            page.click("#column-toggle")
            self.desk.wait_for("() => document.getElementById('side-column').getClientRects().length === 0",
                               "two columns did not close for the pop-out walk")
            self.desk.settled()
        self.scroll_to_middle("220")
        start = self.spot("220").index
        self.open_menu("220")
        drawn: Json = page.evaluate(POPOUT_ITEM_JS)
        self.desk.check(bool(drawn["drawn"]) and drawn["text"] == "Open in window",
                        f"the desk's ⋯ menu does not draw Open in window: {drawn}")
        self.desk.check(drawn["after"] == "row-copy-button",
                        f"Open in window is not under Copy text on a row with no service address: {drawn}")
        self.shot_both(page, "menu-popout")
        # Playwright holds a new window's first requests while it attaches to it, and with a route
        # installed on the context the pop-out's stylesheet request (made by this page, in the same
        # task as the open) is held for good: no browser does that. So the routes are lifted for the
        # open and put back once the pop-out has its stylesheet, still catching any later leaving.
        context.unroute_all()
        with context.expect_page() as opened:
            page.click(".row-more-menu:not([hidden]) .row-popout-button")
        popup = opened.value
        browser_waits.hot_host_timeouts(popup)
        # Polled on an interval, not on frames: a window behind the main one may be given none.
        popup.wait_for_function(POPOUT_READY_JS, polling=100)
        context.route("https://discord.com/**", self.leaving)
        context.route("https://paste.example/**", self.leaving)
        facts: Json = popup.evaluate(POPOUT_FACTS_JS)
        mine: Json = page.evaluate(BODY_STYLE_JS)
        self.desk.check(facts["url"] == "about:blank", f"the pop-out is not a blank window: {facts['url']}")
        self.desk.check(facts["openerOrigin"] == origin, f"the pop-out's opener is not this page: {facts}")
        self.desk.check(facts["sheets"] == mine["sheets"],
                        f"the pop-out does not load this page's own stylesheets: {facts['sheets']} against {mine['sheets']}")
        self.desk.check(facts["scripts"] == 0, f"something runs in the pop-out: {facts['scripts']} scripts")
        resources = facts["resources"] if isinstance(facts["resources"], list) else []
        self.desk.check(bool(resources) and all(str(name).endswith(".css") for name in resources),
                        f"the pop-out loaded something besides the stylesheets: {resources}")
        self.desk.check(facts["background"] == mine["background"] and facts["font"] == mine["font"]
                        and facts["color"] == mine["color"],
                        f"the pop-out is not drawn in this page's styles: {facts} against {mine}")
        self.desk.check(facts["id"] == "220" and facts["links"] == 2 and "Show in main window" in str(facts["show"]),
                        f"the pop-out does not hold 220 with its two links: {facts}")
        self.desk.check(not facts["stale"], "a fresh pop-out says it is stale")
        # The menu's own level goes back as choosing any item of it does; the pop-out adds none.
        self.desk.wait_for(f"() => navigation.currentEntry.index === {start}"
                           " && document.querySelector('.row-more-menu:not([hidden])') === null",
                           "opening the pop-out left this page's history moved")
        self.shot_both(popup, "popout-window")
        sheets = facts["sheets"] if isinstance(facts["sheets"], list) else []
        notes.append(f"pop-out: about:blank of this origin, this page's {len(sheets)} stylesheet(s), no script")

        landings = 0
        for target, nth in (("206", 0), ("201", 1)):
            popup.click(f".popout-message a[data-msg] >> nth={nth}")
            self.desk.wait_for(f"() => ({LANDED_JS})('{target}')", f"the pop-out's link did not land {target} here")
            self.desk.settled()
            landings += 1
            landed = self.spot(target)
            self.desk.check(not landed.thread and landed.picker == "flat",
                            f"the pop-out's link to {target} left All: {landed.picker}")
            self.desk.check(landed.index == start + landings,
                            f"the pop-out's links moved {landed.index - start} entries, not {landings}")
            mark: Json | None = page.evaluate(MARK_JS, target)
            self.desk.check(mark is not None and mark["linked"] == "true" and "Linked message" in str(mark["words"]),
                            f"{target} landed from the pop-out without its Linked message mark: {mark}")
            self.desk.check(not popup.is_closed() and popup.evaluate("() => location.href") == "about:blank"
                            and popup.evaluate("() => document.querySelector('.popout-message').getAttribute('data-id')") == "220",
                            "the pop-out changed after its link was clicked")
        self.desk.shot("popout-landed")
        notes.append("pop-out links landed 206 then 201 here in All, Linked message each time, pop-out unchanged")

        self.back()
        self.desk.wait_for("() => document.getElementById('status').textContent === 'Back where you were.'",
                           "Back after the pop-out's landing did not come back")
        self.desk.check(self.spot("201").index == start + 1, "Back did not undo exactly the last landing")

        page.reload(wait_until="load")
        popup.wait_for_function("() => document.querySelector('.popout-stale') && !document.querySelector('.popout-stale').hidden",
                                polling=100)
        stale: Json = popup.evaluate(POPOUT_STALE_JS)
        self.desk.check("reloaded or closed" in str(stale["words"]) and stale["hrefs"] == 0 and bool(stale["disabled"]),
                        f"the pop-out did not go stale when this page reloaded: {stale}")
        self.shot_both(popup, "popout-stale", mirrored=False)
        notes.append("this page reloaded: the pop-out says it is stale, in-app links inert")

    def walk(self) -> None:
        notes = self.desk.notes
        start = self.spot("220").index
        # The reply link: drawn as the app's, named by where it goes.
        before = self.scroll_to_middle("220")
        self.desk.check(not before.thread and before.picker == "flat", "the channel is not in All")
        self.desk.check(before.scroll > 0, "the reader is not scrolled up the list")
        link = self.tap_link("220")
        self.desk.check(bool(link.in_app), "the link to a reply here is not the app's")
        self.desk.check(link.text == "#lead team › reply",
                        f"the link whose text was its address reads {link.text!r}")
        self.desk.wait_for(f"() => ({LANDED_JS})('206')", "the tap did not land on the linked reply")
        landed = self.spot("206")
        self.desk.check(landed.thread and landed.picker == f"thread:{RUNNER}",
                        f"the reply's thread did not open: {landed.picker}")
        self.desk.check(landed.index == before.index + 1,
                        f"the jump moved {landed.index - before.index} history entries, not one")
        self.desk.check("m=discord%3A" in str(landed.search) and "206" in str(landed.search),
                        f"the address does not name the landed message: {landed.search}")
        self.desk.shot("landed-reply")
        notes.append(f"reply link {link.text!r} landed 206 in its thread, +1 entry")
        self.linked_mark("206")

        self.back()
        after = self.wait_back_where("220", "Back after the jump did not come back")
        self.desk.check(not after.thread and after.picker == "flat", "Back did not close the thread to All")
        self.same_height(before, after, "the reply jump")
        notes.append(f"Back: All, 220 within {drift(before, after):.0f}px")

        # The root link, named by its writer, far up the list.
        before = self.scroll_to_middle("207")
        link = self.tap_link("207")
        self.desk.check(link.text == "the plan", f"a named link lost its name: {link.text!r}")
        self.desk.wait_for(f"() => ({LANDED_JS})('201')", "the tap did not land on the linked root")
        landed = self.spot("201")
        self.desk.check(not landed.thread and landed.picker == "flat", "a jump to a root left All")
        self.desk.check(landed.scroll < before.scroll,
                        "the jump to a message up the list did not move the list")
        self.desk.shot("landed-root")
        self.back()
        after = self.wait_back_where("207", "Back after the root jump did not come back")
        self.same_height(before, after, "the root jump")
        notes.append(f"root link landed 201, Back: 207 within {drift(before, after):.0f}px")

        # Two jumps one after another, the second from the first's landing, then two Backs.
        before = self.scroll_to_middle("220")
        self.tap_link("220")
        self.desk.wait_for(f"() => ({LANDED_JS})('206')", "the first of two jumps did not land")
        self.desk.settled()
        link = self.tap_link("206")
        self.desk.check(link.text == "#lead team › message",
                        f"the link to a root whose text was its address reads {link.text!r}")
        self.desk.wait_for(f"() => ({LANDED_JS})('201') && document.getElementById('thread-heading').hidden",
                           "the second jump, from the thread to a root, did not land in All")
        self.desk.check(self.spot("201").index == before.index + 2,
                        "two jumps are not two entries over the start")
        self.back()
        self.desk.wait_for("() => !document.getElementById('thread-heading').hidden && "
                           "document.getElementById('status').textContent === 'Back where you were.'",
                           "the first Back did not return to the thread the second jump was taken from")
        self.desk.check(self.spot("206").top is not None, "the first Back's thread does not draw 206")
        self.page.evaluate("() => { document.getElementById('status').textContent = ''; }")
        self.back()
        after = self.wait_back_where("220", "the second Back did not return to the start")
        self.desk.check(not after.thread and after.picker == "flat", "the second Back did not return to All")
        self.same_height(before, after, "two stacked jumps")
        self.desk.check(after.index == before.index,
                        "two Backs did not return to the entry the first jump was taken from")
        notes.append(f"two stacked jumps, two Backs: 220 within {drift(before, after):.0f}px")
        self.desk.check(after.index == start, "the walk did not end on the entry it started on")


if __name__ == "__main__":
    raise SystemExit(main())
