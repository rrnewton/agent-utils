#!/usr/bin/env python3
"""The Documents channel filter against the REAL server (`#3417 docs-channel-filter`).

Two writable channels are configured, and five paste documents are mentioned
through the fake upstream's real reply routes: two in alpha alone, two in beta
alone, and one in both. The server's own answers are checked first, so a scoped
list can't pass here by merely hiding cards: each channel's list is exactly its
documents, its total is its own, and the shared row carries only the mention
from the channel asked about. Order isn't this walk's to prove, because the
fake's snowflakes put every mention in one created millisecond and the server's
key tie-break decides what arrives; the Rust test
`a_channel_scope_orders_counts_and_searches_by_its_own_mentions` proves order
and paging from explicit times instead.

A fresh context then walks Channel, Documents, Channel and Documents again at
375x667 (touch) and 1280x800, in light and dark. The first Documents visit is
All even though it starts from alpha; choosing beta narrows the cards through a
list request carrying `channel=` and doesn't move the channel being read; a
later switch from alpha stays in alpha rather than keeping beta. The walk also
holds the one `#discord-channel` in `#bar-pack`, All at the head of Documents
alone, the selector's absence from Voice and the reader, Back keeping the list
it left, and a return from Voice keeping the chosen scope. One extra phone
context puts the control bar in the header.

Geometry is measured, never inferred from the stylesheet. At 375 the picker's
left, width and centre in Documents must match its Channel box within half a
pixel, in All and in one channel alike. The pair, hamburger, Fetch, mode button
and selector stand whole in the viewport; neither the pack nor the page scrolls
sideways on the phone; Fetch takes the filter row's right end there, while a
desk keeps Fetch in the bar between the hamburger and the mode button. Fetch's
menu opens above the filter row on a phone and covers neither Fetch nor its hit
point in either regime.

Run where a browser works (headless shell is enough):
`python3 tests/documents_channel_filter_browser.py [--screenshots DIR]`
The shots are Channel, Documents All, Documents in beta, and Fetch's menu open,
at both sizes and in both schemes, every state asserted before its shutter. A
native select's open list doesn't photograph in headless Chromium, so the shots
show the closed selector and the walk asserts its options in the DOM instead.
BUILD.txt follows the mode-popup stamp, except that the page build comes from
the shell this binary served: a release binary embeds its page, so a web build
directory beside it could be stale in a way the stamp shouldn't hide.
"""

from __future__ import annotations

import argparse
import json
import re
import socket
import subprocess
import sys
import urllib.parse
import urllib.request
from pathlib import Path
from typing import TYPE_CHECKING, Literal, cast

import browser_scratch
import browser_waits

if TYPE_CHECKING:
    from playwright.sync_api import Browser, Page, Request

ROOT = Path(__file__).resolve().parent.parent
ALPHA = "100000000000000001"
BETA = "100000000000000002"
ALL = "*"
READ_TOKEN = "documents-channel-filter-read-token-not-a-real-credential"
WRITE_TOKEN = "documents-channel-filter-write-token-not-a-real-credential"
# The fake dates each post a minute after the last, but `Message::created_ms()`
# prefers the snowflake, and the fake mints ids as 10^18+seq. Every mention
# therefore shares one created millisecond, so these lists stand in the
# server's key tie-break rather than in mention order. What they prove is the
# scoped sets, their totals and their mentions; widening the fake's snowflake
# spacing to recover order here would move half the walks in the repo.
POSTS = (
    (ALPHA, "alpha-one", "Alpha one for the filter"),
    (BETA, "beta-one", "Beta one for the filter"),
    (ALPHA, "shared-doc", "The shared document, in alpha"),
    (BETA, "beta-two", "Beta two for the filter"),
    (ALPHA, "alpha-two", "Alpha two for the filter"),
    (BETA, "shared-doc", "The shared document, in beta"),
)
ALL_CARDS = ["alpha-one", "alpha-two", "beta-one", "beta-two", "shared-doc"]
ALPHA_CARDS = ["alpha-one", "alpha-two", "shared-doc"]
BETA_CARDS = ["beta-one", "beta-two", "shared-doc"]
CHANNEL_OPTIONS = [[ALPHA, "alpha team"], [BETA, "beta team"]]
DOCS_OPTIONS = [[ALL, "All"], *CHANNEL_OPTIONS]

Json = dict[str, object]


def check(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port: int = sock.getsockname()[1]
        return port


def call(base: str, method: str, path: str, token: str,
         body: Json | None = None) -> Json:
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(base + path, data=data, method=method)
    req.add_header("Authorization", f"Bearer {token}")
    if data:
        req.add_header("Content-Type", "application/json")
    with urllib.request.urlopen(req, timeout=15) as res:
        parsed: object = json.loads(res.read() or b"null")
    assert isinstance(parsed, dict)
    return cast(Json, parsed)


class Server:
    """One throwaway real server with `--fake-discord` and both channels seeded."""

    def __init__(self, work: Path, binary: Path) -> None:
        port = free_port()
        self.base = f"http://127.0.0.1:{port}"
        for name in {name for _, name, _ in POSTS}:
            title = name.replace("-", " ").title()
            (work / name).write_text(
                f"# {title}\n\nA document the channel filter walk can tell apart.\n")
        (work / "vibe-talk.toml").write_text(
            f'[server]\nbind = "127.0.0.1:{port}"\n'
            '[discord]\nbot_token = "documents-channel-filter-bot-token-never-sent"\n'
            f'[auth]\nread_token = "{READ_TOKEN}"\nwrite_token = "{WRITE_TOKEN}"\n'
            f'[[channels]]\nid = "{ALPHA}"\nlabel = "alpha team"\nwritable = true\n'
            f'[[channels]]\nid = "{BETA}"\nlabel = "beta team"\nwritable = true\n'
            f'[storage]\npath = "{work}/store.sqlite3"\n'
            f'[message_cache]\nenabled = true\npath = "{work}/cache.sqlite3"\n'
            "[documents]\n"
            'paste_url_prefixes = ["https://paste.example/"]\n'
            'paste_command = ["/bin/cat", "--", "{}"]\n')
        self.log = work / "server.log"
        self.process = subprocess.Popen(
            [str(binary), "--config", str(work / "vibe-talk.toml"),
             "--fake-discord", "--skip-startup-probe"],
            cwd=work, stdout=self.log.open("wb"), stderr=subprocess.STDOUT)
        browser_waits.wait_for_server(
            self.process, lambda: call(self.base, "GET", "/healthz", READ_TOKEN), self.log)
        for channel, name, words in POSTS:
            call(self.base, "POST", f"/api/v1/channels/{channel}/reply", WRITE_TOKEN,
                 {"text": f"{words}: https://paste.example/{name}"})
        seen: list[object] = []

        def registered() -> bool:
            # The fold registers a link when its channel is read, so both
            # channels get read on every poll, as the toolbar walk reads its one.
            for channel in (ALPHA, BETA):
                call(self.base, "GET",
                     f"/api/v1/channels/{channel}/page?limit=20&render=html", WRITE_TOKEN)
            answer = call(self.base, "GET", "/api/v1/documents?limit=500", READ_TOKEN)
            seen[:] = cast(list[object], answer["documents"])
            return len(seen) == 5

        browser_waits.wait_for_fixture(
            self.process, self.log, registered, "the fold to register five documents",
            detail=lambda: seen)
        self.check_served_scope()

    def documents(self, channel: str | None = None) -> list[Json]:
        scope = "" if channel is None else f"&channel={channel}"
        answer = call(self.base, "GET", f"/api/v1/documents?limit=500{scope}", READ_TOKEN)
        rows = cast(list[Json], answer["documents"])
        check(answer["total"] == len(rows),
              f"the {channel or 'all'} total isn't its own list's: {answer}")
        return rows

    def check_served_scope(self) -> None:
        """The server half, before any page: exact lists, and mentions that don't leak."""
        for channel, want in ((None, ALL_CARDS), (ALPHA, ALPHA_CARDS), (BETA, BETA_CARDS)):
            names = [str(row["file_name"]) for row in self.documents(channel)]
            check(names == want,
                  f"the served {channel or 'all-channels'} list is {names}, not {want}")
        for channel in (ALPHA, BETA):
            shared = next(row for row in self.documents(channel)
                          if row["file_name"] == "shared-doc")
            mentions = cast(list[Json], shared["mentions"])
            check([mention["channel_id"] for mention in mentions] == [channel]
                  and shared["mention_count"] == 1,
                  f"the shared row in {channel} carries another channel's mention: {shared}")

    def close(self) -> None:
        self.process.terminate()
        try:
            self.process.wait(timeout=20)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait(timeout=20)


STATE_JS = """() => {
  const box = (el) => {
    if (!el) return null;
    const r = el.getBoundingClientRect();
    return {left: r.left, right: r.right, top: r.top, bottom: r.bottom,
            width: r.width, height: r.height, hidden: el.hidden,
            display: getComputedStyle(el).display,
            visible: el.checkVisibility({checkVisibilityCSS: true}),
            parent: el.parentElement ? el.parentElement.id : null};
  };
  const byId = (id) => box(document.getElementById(id));
  const select = document.getElementById('discord-channel');
  const pack = document.getElementById('bar-pack');
  const buckets = document.querySelector('#docs-filter-bar .doc-buckets');
  const fetch = document.getElementById('docs-fetch');
  const fetchBox = box(fetch);
  const hit = fetchBox && fetchBox.visible
    ? document.elementFromPoint(fetchBox.left + fetchBox.width / 2,
                                fetchBox.top + fetchBox.height / 2)
    : null;
  return {
    innerWidth, innerHeight,
    pageScrollWidth: document.documentElement.scrollWidth,
    bodyScrollWidth: document.body ? document.body.scrollWidth : 0,
    packScrollWidth: pack.scrollWidth, packClientWidth: pack.clientWidth,
    packScrollLeft: pack.scrollLeft,
    pane: ['pane-voice', 'pane-discord', 'pane-docs']
      .find((id) => !document.getElementById(id).hidden) || null,
    docs: document.documentElement.getAttribute('data-docs'),
    theme: document.documentElement.getAttribute('data-theme'),
    selector: byId('discord-channel'), thread: byId('thread-select'),
    discuss: byId('discuss-open'), downloaded: byId('docs-downloaded-toggle'),
    starred: byId('docs-starred-toggle'), hamburger: byId('action-menu-open'),
    fetch: fetchBox, mode: byId('view-switch'), bar: byId('control-bar'),
    pack: byId('bar-pack'), filter: byId('docs-filter-bar'),
    buckets: box(buckets),
    filterPaddingRight: parseFloat(getComputedStyle(document.getElementById('docs-filter-bar')).paddingRight),
    chips: buckets ? buckets.querySelectorAll('.doc-bucket').length : 0,
    menu: byId('docs-fetch-menu'), since: byId('docs-since'),
    fetchHit: hit ? (hit.id || hit.tagName) : null,
    fetchExpanded: fetch.getAttribute('aria-expanded'),
    selectorCount: document.querySelectorAll('#discord-channel').length,
    selectorValue: select.value,
    selectorLabel: select.getAttribute('aria-label'),
    selectorOptions: [...select.options].map((o) => [o.value, o.textContent]),
    selectorHead: select.firstElementChild
      ? [select.firstElementChild.value ?? null, select.firstElementChild.textContent] : null,
    cards: [...document.querySelectorAll('#documents-list .doc-card')].map((card) => {
      const file = card.querySelector('.doc-meta-file');
      return file ? file.textContent : '';
    }),
    log: (document.getElementById('discord-log')?.textContent || '').slice(0, 600),
  };
}"""


def state(page: Page) -> Json:
    return cast(Json, page.evaluate(STATE_JS))


def box(now: Json, name: str) -> Json:
    found = now[name]
    assert isinstance(found, dict), f"no box for {name}: {now}"
    return cast(Json, found)


def num(found: Json, key: str) -> float:
    return float(cast(float, found[key]))


def settled(page: Page) -> None:
    """Two frames, so a measure reads the layout a reader sees, not a switch in flight."""
    page.evaluate(
        "() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done)))")


def until(page: Page, script: str, why: str) -> None:
    browser_waits.wait_until(page, script, why)


def wait_cards(page: Page, want: list[str], label: str) -> None:
    page.wait_for_function(
        """(want) => {
          const names = [...document.querySelectorAll('#documents-list .doc-card')].map((card) => {
            const file = card.querySelector('.doc-meta-file');
            return file ? file.textContent : '';
          });
          return JSON.stringify(names) === JSON.stringify(want);
        }""", arg=want, timeout=browser_waits.HANG_BACKSTOP_MS)
    check(state(page)["cards"] == want, f"{label}: the cards moved after they settled")


def check_selector(now: Json, value: str, options: list[list[str]], label: str) -> None:
    check(now["selectorCount"] == 1, f"{label}: not one channel selector: {now}")
    check(box(now, "selector")["parent"] == "bar-pack",
          f"{label}: the selector isn't in the bar pack: {now}")
    check(now["selectorValue"] == value,
          f"{label}: the selector shows {now['selectorValue']!r}, not {value!r}: {now}")
    check(now["selectorOptions"] == options,
          f"{label}: the selector offers {now['selectorOptions']}, not {options}")
    if options and options[0] == [ALL, "All"]:
        check(now["selectorHead"] == [ALL, "All"],
              f"{label}: All doesn't stand at the selector's head: {now}")


def check_whole(now: Json, names: tuple[str, ...], label: str) -> None:
    width = float(cast(int, now["innerWidth"]))
    height = float(cast(int, now["innerHeight"]))
    for name in names:
        found = box(now, name)
        check(bool(found["visible"]) and not found["hidden"] and found["display"] != "none",
              f"{label}: {name} isn't standing: {now}")
        check(num(found, "left") >= -0.5 and num(found, "right") <= width + 0.5
              and num(found, "top") >= -0.5 and num(found, "bottom") <= height + 0.5,
              f"{label}: {name} isn't whole in the {width:g}x{height:g} viewport: {now}")


def check_no_sideways(now: Json, label: str, *, pack: bool) -> None:
    width = int(cast(int, now["innerWidth"]))
    check(int(cast(int, now["pageScrollWidth"])) <= width + 1
          and int(cast(int, now["bodyScrollWidth"])) <= width + 1,
          f"{label}: the page scrolls sideways: {now}")
    if pack:
        check(int(cast(int, now["packScrollWidth"])) <= int(cast(int, now["packClientWidth"])) + 1
              and abs(float(cast(float, now["packScrollLeft"]))) <= 0.5,
              f"{label}: the bar pack scrolls sideways, so a member is out of reach: {now}")


def check_same_box(channel: Json, docs: Json, label: str) -> None:
    for what, before, after in (
            ("left", num(channel, "left"), num(docs, "left")),
            ("width", num(channel, "width"), num(docs, "width")),
            ("centre", num(channel, "left") + num(channel, "width") / 2,
             num(docs, "left") + num(docs, "width") / 2)):
        check(abs(after - before) <= 0.5,
              f"{label}: the picker's {what} moved {after - before:+.2f}px between Channel "
              f"({channel}) and Documents ({docs})")


def check_documents_geometry(page: Page, regime: str, channel_box: Json, label: str) -> Json:
    settled(page)
    now = state(page)
    check(now["pane"] == "pane-docs" and now["docs"] == "list",
          f"{label}: the Documents list isn't up: {now}")
    check(int(cast(int, now["chips"])) >= 4, f"{label}: the filter chips aren't drawn: {now}")
    check_whole(now, ("selector", "downloaded", "starred", "hamburger", "fetch", "mode"), label)
    check_no_sideways(now, label, pack=regime == "phone")
    selector, downloaded = box(now, "selector"), box(now, "downloaded")
    starred, hamburger = box(now, "starred"), box(now, "hamburger")
    fetch, mode = box(now, "fetch"), box(now, "mode")
    bar, filter_bar = box(now, "bar"), box(now, "filter")
    check(num(selector, "right") <= num(downloaded, "left") + 1
          and num(downloaded, "right") <= num(starred, "left") + 1
          and num(starred, "right") <= num(hamburger, "left") + 1,
          f"{label}: the bar doesn't read selector, Downloaded, Starred, hamburger: {now}")
    check(num(hamburger, "left") - num(starred, "right") < 24,
          f"{label}: the star isn't immediately left of the hamburger: {now}")
    if regime == "phone":
        check_same_box(channel_box, selector, label)
        # Fetch out of the bar row and at the filter row's right end. The
        # reserve is the filter row's own padding, not the chip scroller's,
        # and the boxes themselves say the chips stay reachable: the
        # scroller ends before Fetch begins, whatever label Fetch wears.
        centre = num(fetch, "top") + num(fetch, "height") / 2
        check((num(fetch, "bottom") <= num(bar, "top") + 1
               or num(fetch, "top") >= num(bar, "bottom") - 1)
              and num(filter_bar, "top") - 1 <= centre <= num(filter_bar, "bottom") + 1
              and abs(num(fetch, "right") - (float(cast(int, now["innerWidth"])) - 8)) <= 1,
              f"{label}: Fetch isn't at the filter row's right end: {now}")
        check(float(cast(float, now["filterPaddingRight"])) >= num(fetch, "width") + 16 - 1,
              f"{label}: the filter row doesn't reserve Fetch's measured width: {now}")
        check(num(box(now, "buckets"), "right") <= num(fetch, "left") - 7,
              f"{label}: Fetch covers the filter chips: {now}")
    else:
        # A desk keeps Fetch in the bar's row, between the hamburger
        # and the mode button. No same-box claim here, because the desktop
        # select sizes to the word it shows and All is a shorter word.
        check(num(hamburger, "right") <= num(fetch, "left") + 1
              and num(fetch, "right") <= num(mode, "left") + 1
              and num(bar, "top") - 1 <= num(fetch, "top")
              and num(fetch, "bottom") <= num(bar, "bottom") + 1,
              f"{label}: Fetch left the desktop bar: {now}")
    return now


def check_fetch_menu(now: Json, regime: str, label: str) -> None:
    check_whole(now, ("menu", "fetch"), label)
    menu, fetch, filter_bar = box(now, "menu"), box(now, "fetch"), box(now, "filter")
    check(now["fetchExpanded"] == "true", f"{label}: Fetch doesn't say its menu is open: {now}")
    check(num(menu, "bottom") <= num(fetch, "top") + 1 and now["fetchHit"] == "docs-fetch",
          f"{label}: the Fetch menu covers Fetch, or its hit point: {now}")
    if regime == "phone":
        check(num(menu, "bottom") <= num(filter_bar, "top") + 1,
              f"{label}: the Fetch menu doesn't open above the filter row: {now}")


def check_list_request(requests: list[str], mark: int, channel: str | None, label: str) -> None:
    """The list read since `mark` carried the scope to the server, or asked for all."""
    reads = []
    for url in requests[mark:]:
        parts = urllib.parse.urlsplit(url)
        if parts.path == "/api/v1/documents":
            reads.append(urllib.parse.parse_qs(parts.query))
    check(bool(reads), f"{label}: no documents list request went out")
    # The last read started is the one that painted, so a stray refresh in
    # another scope can't mask it by merely existing in the window.
    if channel is None:
        check("channel" not in reads[-1],
              f"{label}: All still scoped its list request: {reads}")
    else:
        check(reads[-1].get("channel") == [channel],
              f"{label}: the painted list request didn't carry channel={channel}: {reads}")


def open_channel(page: Page, base: str, regime: str, label: str) -> Json:
    """Alpha in Main, from its deep link, and the picker's Channel box once settled."""
    page.goto(f"{base}/?c={ALPHA}&v=main", wait_until="load")
    page.wait_for_function(
        """([alpha, beta]) => {
          const select = document.getElementById('discord-channel');
          return !document.getElementById('pane-discord').hidden
            && select.value === alpha
            && JSON.stringify([...select.options].map((o) => o.value))
               === JSON.stringify([alpha, beta])
            && (document.getElementById('discord-log')?.textContent || '').includes('Alpha two')
            && document.getElementById('thread-select').checkVisibility()
            && document.getElementById('discuss-open').checkVisibility()
            && document.getElementById('view-switch').checkVisibility();
        }""", arg=[ALPHA, BETA], timeout=browser_waits.HANG_BACKSTOP_MS)
    settled(page)
    now = state(page)
    check_selector(now, ALPHA, CHANNEL_OPTIONS, label)
    check(now["selectorLabel"] == "channel",
          f"{label}: the channel view's selector lost its own name: {now}")
    check_whole(now, ("selector", "thread", "discuss", "hamburger", "mode"), label)
    check_no_sideways(now, label, pack=regime == "phone")
    check("Beta one" not in str(now["log"]), f"{label}: alpha is showing beta's messages: {now}")
    return box(now, "selector")


def wait_channel(page: Page, channel: str, words: str, label: str) -> Json:
    page.wait_for_function(
        """([channel, words]) => !document.getElementById('pane-discord').hidden
            && document.getElementById('discord-channel').value === channel
            && (document.getElementById('discord-log')?.textContent || '').includes(words)
            && document.getElementById('thread-select').checkVisibility()""",
        arg=[channel, words], timeout=browser_waits.HANG_BACKSTOP_MS)
    settled(page)
    now = state(page)
    check_selector(now, channel, CHANNEL_OPTIONS, label)
    return now


def press(page: Page, selector: str, touch: bool) -> None:
    if touch:
        browser_waits.tap_when_clear(page, selector)
    else:
        browser_waits.click_when_clear(page, selector)


def open_fetch_menu(page: Page, touch: bool, regime: str, label: str) -> Json:
    press(page, "#docs-fetch", touch)
    until(page, "() => document.getElementById('docs-fetch-menu').checkVisibility()",
          f"{label}: the Fetch menu didn't open")
    settled(page)
    now = state(page)
    check_fetch_menu(now, regime, label)
    return now


def close_fetch_menu(page: Page, touch: bool, label: str) -> None:
    press(page, "#docs-fetch", touch)
    until(page, "() => document.getElementById('docs-fetch-menu').hidden",
          f"{label}: a second Fetch press didn't put its menu away")


def walk(page: Page, base: str, regime: str, touch: bool, label: str,
         requests: list[str], shots: Path | None, names: list[str], scheme: str) -> None:
    def shot(name: str) -> None:
        if shots is not None:
            filename = f"{label}-{name}.png"
            page.screenshot(path=str(shots / filename))
            names.append(filename)

    channel_box = open_channel(page, base, regime, f"{label} channel")
    # The scheme the shots claim, before any shutter rather than after.
    check(state(page)["theme"] == scheme,
          f"{label}: the page isn't in the {scheme} scheme")
    shot("1-channel")

    # The first visit is All, even straight from alpha, and its list request
    # asks the server for every channel.
    mark = len(requests)
    browser_waits.choose_mode(page, "docs", touch=touch)
    wait_cards(page, ALL_CARDS, f"{label} first visit")
    check_list_request(requests, mark, None, f"{label} first visit")
    now = check_documents_geometry(page, regime, channel_box, f"{label} documents all")
    check_selector(now, ALL, DOCS_OPTIONS, f"{label} documents all")
    check(now["selectorLabel"] == "documents channel",
          f"{label}: over Documents the selector didn't take the scope's name: {now}")
    shot("2-documents-all")

    # One channel, chosen on the native select. The open list itself can't be
    # photographed headless; the options above and the narrowed cards are the
    # evidence, with the scope on the wire rather than hidden client-side.
    mark = len(requests)
    page.select_option("#discord-channel", BETA)
    wait_cards(page, BETA_CARDS, f"{label} documents beta")
    check_list_request(requests, mark, BETA, f"{label} documents beta")
    now = check_documents_geometry(page, regime, channel_box, f"{label} documents beta")
    check_selector(now, BETA, DOCS_OPTIONS, f"{label} documents beta")
    shot("3-documents-beta")
    open_fetch_menu(page, touch, regime, f"{label} fetch menu")
    shot("4-fetch-menu")
    close_fetch_menu(page, touch, label)

    # Beta was only a Documents scope: the channel still being read is alpha,
    # and it offers no All. Then the switch that matters — Documents was last
    # left in beta, so staying in alpha here can't pass on a kept choice.
    browser_waits.choose_mode(page, "discord", touch=touch)
    now = wait_channel(page, ALPHA, "Alpha two", f"{label} channel after beta")
    check(now["selectorLabel"] == "channel" and "Beta one" not in str(now["log"]),
          f"{label}: a Documents choice moved the channel being read: {now}")
    if regime == "phone":
        check_same_box(channel_box, box(now, "selector"), f"{label} channel again")
        check_no_sideways(now, f"{label} channel again", pack=True)
    mark = len(requests)
    browser_waits.choose_mode(page, "docs", touch=touch)
    wait_cards(page, ALPHA_CARDS, f"{label} channel to documents")
    check_list_request(requests, mark, ALPHA, f"{label} channel to documents")
    now = check_documents_geometry(page, regime, channel_box, f"{label} documents alpha")
    check_selector(now, ALPHA, DOCS_OPTIONS, f"{label} documents alpha")

    # The reader stands the selector down with the list's other filters, and
    # Back returns to the scoped list it left rather than adopting anything.
    page.locator("#documents-list .doc-card", has_text="alpha-one").first.click()
    page.wait_for_selector("#doc-body h1", timeout=browser_waits.HANG_BACKSTOP_MS)
    until(page, "() => document.documentElement.getAttribute('data-docs') === 'reader'",
          f"{label}: the reader didn't stand")
    settled(page)
    now = state(page)
    check(box(now, "selector")["display"] == "none"
          and not box(now, "selector")["visible"]
          and not box(now, "fetch")["visible"]
          and not box(now, "downloaded")["visible"]
          and not box(now, "starred")["visible"],
          f"{label}: a list filter still stands over the reader: {now}")
    page.locator("#doc-back").click()
    wait_cards(page, ALPHA_CARDS, f"{label} back to alpha")
    check_selector(state(page), ALPHA, DOCS_OPTIONS, f"{label} back to alpha")

    # Voice isn't scoped by the selector at all, and a return from there isn't
    # a channel switch: beta, chosen before Voice, is still the scope although
    # alpha is the channel being read.
    page.select_option("#discord-channel", BETA)
    wait_cards(page, BETA_CARDS, f"{label} beta before voice")
    browser_waits.choose_mode(page, "voice", touch=touch)
    until(page, "() => !document.getElementById('pane-voice').hidden",
          f"{label}: Voice didn't stand")
    settled(page)
    now = state(page)
    check(bool(box(now, "selector")["hidden"]) and not box(now, "selector")["visible"],
          f"{label}: Voice carries the channel selector: {now}")
    check_selector(now, ALPHA, CHANNEL_OPTIONS, f"{label} voice")
    browser_waits.choose_mode(page, "docs", touch=touch)
    wait_cards(page, BETA_CARDS, f"{label} voice to documents")
    now = check_documents_geometry(page, regime, channel_box, f"{label} documents after voice")
    check_selector(now, BETA, DOCS_OPTIONS, f"{label} documents after voice")


def walk_bar_in_header(page: Page, base: str, requests: list[str]) -> None:
    """The phone CSS with the bar at the top: Fetch still ends the filter row."""
    label = "phone bar in header"
    channel_box = open_channel(page, base, "phone", f"{label} channel")
    mark = len(requests)
    browser_waits.choose_mode(page, "docs", touch=True)
    wait_cards(page, ALL_CARDS, f"{label} first visit")
    check_list_request(requests, mark, None, f"{label} first visit")
    now = check_documents_geometry(page, "phone", channel_box, f"{label} documents all")
    check_selector(now, ALL, DOCS_OPTIONS, f"{label} documents all")
    open_fetch_menu(page, True, "phone", f"{label} fetch menu")
    # The since prompt too, in this placement: fixed over the filter row,
    # whole in the viewport, and covering neither Fetch nor the chips.
    press(page, "#docs-fetch-since", True)
    until(page, "() => document.getElementById('docs-since').checkVisibility()",
          f"{label}: the since prompt didn't open")
    settled(page)
    now = state(page)
    check_whole(now, ("since", "fetch"), f"{label} since prompt")
    check(num(box(now, "since"), "bottom") <= num(box(now, "filter"), "top") + 1
          and now["fetchHit"] == "docs-fetch",
          f"{label}: the since prompt covers the filter row or Fetch: {now}")
    press(page, "#docs-since-cancel", True)
    until(page, "() => document.getElementById('docs-since').hidden",
          f"{label}: Cancel didn't put the since prompt away")


def write_build_stamp(folder: Path, server: Server, binary: Path) -> None:
    """BUILD.txt in the mode-popup walk's format, from the shell this binary served."""
    with urllib.request.urlopen(f"{server.base}/",
                                timeout=browser_waits.HANG_BACKSTOP_MS / 1000) as answer:
        shell = answer.read().decode("utf-8", "replace")
    assets = sorted(set(re.findall(r"/assets/voice\.[0-9a-f]+\.(?:js|css)", shell)))
    script = [asset for asset in assets if asset.endswith(".js")]
    check(len(script) == 1 and len(assets) == 2,
          f"the served shell names {assets}, not one voice js and css")

    def git(*argv: str) -> str:
        done = subprocess.run(["git", "-C", str(ROOT.parent), *argv],
                              capture_output=True, text=True, check=False)
        # An empty answer from a git that failed isn't an empty status: the
        # stamp would call the screenshots clean on no evidence at all.
        return done.stdout.strip() if done.returncode == 0 else "unknown"

    dirty = git("status", "--porcelain")
    # The checkout's HEAD stands only for the binary this checkout built;
    # a --binary elsewhere keeps the served page build and says no commit.
    own = binary == ROOT / "target/release/vibe-talk"
    (folder / "BUILD.txt").write_text(
        f"commit {(git('rev-parse', 'HEAD') or 'unknown') if own else 'unknown'}\n"
        f"commit-date {(git('log', '-1', '--format=%cI', 'HEAD') or 'unknown') if own else 'unknown'}\n"
        f"page-build {script[0].split('.')[1]}\n"
        + "".join(f"asset {asset}\n" for asset in assets)
        + f"working-tree {'unknown' if dirty == 'unknown' else 'dirty' if dirty else 'clean'}\n",
        encoding="utf-8")


def new_page(browser: Browser, width: int, height: int, touch: bool,
             scheme: Literal["light", "dark"], *,
             placement: str | None = None) -> tuple[Page, list[str], list[str]]:
    ctx = browser.new_context(viewport={"width": width, "height": height},
                              has_touch=touch, is_mobile=touch, color_scheme=scheme)
    browser_waits.hot_host_timeouts(ctx)
    page = ctx.new_page()
    browser_waits.hot_host_timeouts(page)
    requests: list[str] = []
    errors: list[str] = []

    def record(request: Request) -> None:
        if request.method == "GET":
            requests.append(request.url)

    page.on("request", record)
    page.on("pageerror", lambda error: errors.append(str(error)))
    page.add_init_script(
        f"try {{ localStorage.setItem('vibe-talk.token', {json.dumps(WRITE_TOKEN)}); }} catch (e) {{}}")
    # This walk isn't the first run itself, which has its own walk. A fresh
    # context still matters for the filter, because only one that has never
    # visited Documents can show the first visit landing on All.
    page.add_init_script(
        "try { localStorage.setItem('vibe-talk.welcome.dismissed', '1'); } catch (e) {}")
    if placement is not None:
        page.add_init_script(
            "try { localStorage.setItem('vibe-talk.voice.bar-placement', "
            f"{json.dumps(placement)}); }} catch (e) {{}}")
    return page, requests, errors


def check_clean(page: Page, errors: list[str], label: str) -> None:
    check(bool(page.evaluate("() => document.getElementById('error-wrap').hidden")),
          f"{label}: the error banner stands: {page.text_content('#error-wrap')!r}")
    check(not errors, f"{label}: the page threw: {errors}")


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--screenshots", type=Path,
                        help="directory to write the sixteen stills and BUILD.txt into")
    parser.add_argument("--binary", type=Path, default=ROOT / "target/release/vibe-talk",
                        help="the server binary to run (default: this checkout's release build)")
    args = parser.parse_args()
    args.binary = args.binary.absolute()  # the server runs in its scratch directory
    if not args.binary.exists():
        raise SystemExit(f"no server binary at {args.binary}: cargo build --release first")
    if args.screenshots is not None:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    from playwright.sync_api import sync_playwright

    names: list[str] = []
    with browser_scratch.run_scratch("documents-channel-filter-") as work:
        server = Server(work, args.binary)
        try:
            if args.screenshots is not None:
                write_build_stamp(args.screenshots, server, args.binary)
            combos: list[tuple[str, Literal["light", "dark"], int, int, bool]] = [
                ("phone", "light", 375, 667, True),
                ("phone", "dark", 375, 667, True),
                ("desktop", "light", 1280, 800, False),
                ("desktop", "dark", 1280, 800, False),
            ]
            with sync_playwright() as playwright:
                browser = playwright.chromium.launch()
                for regime, scheme, width, height, touch in combos:
                    page, requests, errors = new_page(browser, width, height, touch, scheme)
                    label = f"{regime}-{scheme}"
                    walk(page, server.base, regime, touch, label,
                         requests, args.screenshots, names, scheme)
                    check_clean(page, errors, label)
                    page.context.close()
                page, requests, errors = new_page(
                    browser, 375, 667, True, "light", placement="top")
                walk_bar_in_header(page, server.base, requests)
                check_clean(page, errors, "phone bar in header")
                page.context.close()
                browser.close()
        finally:
            server.close()
    if args.screenshots is not None:
        check(len(names) == 16, f"{len(names)} stills, not sixteen: {names}")
        print(f"documents channel filter: 16 stills in {args.screenshots}")
        for name in names:
            print(f"  {name}")
    print("documents channel filter: All first in the bar pack, one channel scoped on the "
          "server, the selector's Channel box kept within half a pixel at 375, Fetch at the "
          "filter row's right end with its menu above it, a desk unchanged, Channel to "
          "Documents staying in the channel, and no selector in Voice or the reader, "
          "at 375x667 and 1280x800 in light and dark, plus the bar in the header")
    return 0


if __name__ == "__main__":
    sys.exit(main())
